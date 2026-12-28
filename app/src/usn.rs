// SPDX-License-Identifier: MIT
//! Reading an NTFS volume's whole file list through the USN interface (`FSCTL_ENUM_USN_DATA`) — about a second for a
//! million files, instead of walking every folder. Needs administrator rights, so it runs in the indexing service.

use crate::index::{DIR, Index, ROOT};
use std::collections::HashMap;
use std::path::PathBuf;
use windows::Win32::Foundation::{CloseHandle, ERROR_HANDLE_EOF, GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, MFT_ENUM_DATA_V0, USN_JOURNAL_DATA_V0};
use windows::core::PCWSTR;

/// One file record: its reference number, its parent's, attributes and name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rec {
    pub frn: u64,
    pub parent: u64,
    pub attrs: u32,
    pub name: String,
}

pub struct Volume {
    /// "C:" — the same label a directory walk uses for its root.
    pub label: String,
    pub root_frn: u64,
    pub recs: Vec<Rec>,
}

/// Parses a buffer of `USN_RECORD_V2`/`V3` records (the output of `FSCTL_ENUM_USN_DATA` after its first 8 bytes).
pub fn parse_records(mut b: &[u8]) -> Vec<Rec> {
    let u16_ = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let u32_ = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default());
    let u64_ = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default());
    let mut out = Vec::new();
    while b.len() >= 8 {
        let len = u32_(b, 0) as usize;
        if len < 8 || len > b.len() {
            break;
        }
        let r = &b[..len];
        let rec = match u16_(r, 4) {
            // V2: 64-bit references; attributes at 52, name length/offset at 56/58.
            2 if len >= 60 => Some((u64_(r, 8), u64_(r, 16), u32_(r, 52), u16_(r, 56) as usize, u16_(r, 58) as usize)),
            // V3: 128-bit references (NTFS uses the low 64 bits); attributes at 68, name length/offset at 72/74.
            3 if len >= 76 => Some((u64_(r, 8), u64_(r, 24), u32_(r, 68), u16_(r, 72) as usize, u16_(r, 74) as usize)),
            _ => None,
        };
        if let Some((frn, parent, attrs, nlen, noff)) = rec
            && noff + nlen <= len
        {
            let units: Vec<u16> = r[noff..noff + nlen].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            out.push(Rec { frn, parent, attrs, name: String::from_utf16_lossy(&units) });
        }
        b = &b[len..];
    }
    out
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: our handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Fixed drives formatted with NTFS (the only ones the USN interface covers).
pub fn ntfs_fixed_drives() -> Vec<char> {
    crate::index::fixed_drives()
        .into_iter()
        .filter(|root| {
            let w = lbf_win::wide::wide_path(root);
            let mut fs = [0u16; 32];
            // SAFETY: valid root path and output buffer.
            unsafe { GetVolumeInformationW(PCWSTR(w.as_ptr()), None, None, None, None, Some(&mut fs)).is_ok() && lbf_win::from_wide(&fs) == "NTFS" }
        })
        .filter_map(|r| r.to_string_lossy().chars().next())
        .collect()
}

/// Every file record of drive `letter`. Needs administrator rights (opening the volume).
pub fn read_volume(letter: char) -> Result<Volume, String> {
    let e = |x: windows::core::Error| x.message();
    // SAFETY: handles are wrapped and closed; DeviceIoControl buffers are local and sized.
    unsafe {
        let root = lbf_win::wide(&format!("{letter}:\\"));
        let rh = Handle(
            CreateFileW(
                PCWSTR(root.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )
            .map_err(e)?,
        );
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        GetFileInformationByHandle(rh.0, &mut info).map_err(e)?;
        let root_frn = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
        let vol = lbf_win::wide(&format!(r"\\.\{letter}:"));
        let vh = Handle(
            CreateFileW(
                PCWSTR(vol.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
            .map_err(e)?,
        );
        let mut jd = USN_JOURNAL_DATA_V0::default();
        let mut got = 0u32;
        DeviceIoControl(vh.0, FSCTL_QUERY_USN_JOURNAL, None, 0, Some(&mut jd as *mut _ as *mut _), std::mem::size_of_val(&jd) as u32, Some(&mut got), None)
            .map_err(e)?;
        let mut med = MFT_ENUM_DATA_V0 { StartFileReferenceNumber: 0, LowUsn: 0, HighUsn: jd.NextUsn };
        let mut buf = vec![0u8; 1 << 20];
        let mut recs = Vec::new();
        loop {
            let r = DeviceIoControl(
                vh.0,
                FSCTL_ENUM_USN_DATA,
                Some(&med as *const _ as *const _),
                std::mem::size_of_val(&med) as u32,
                Some(buf.as_mut_ptr() as *mut _),
                buf.len() as u32,
                Some(&mut got),
                None,
            );
            match r {
                Ok(()) if got > 8 => {
                    med.StartFileReferenceNumber = u64::from_le_bytes(buf[..8].try_into().unwrap_or_default());
                    recs.extend(parse_records(&buf[8..got as usize]));
                }
                Ok(()) => break,
                Err(x) if x.code() == ERROR_HANDLE_EOF.to_hresult() => break,
                Err(x) => return Err(x.message()),
            }
        }
        Ok(Volume { label: format!("{letter}:"), root_frn, recs })
    }
}

/// Folders under `X:\Users` that may be shown to the requesting user (besides their own profile).
const SHARED_PROFILES: [&str; 4] = ["public", "default", "default user", "all users"];
/// Root-level system folders that are never listed.
const HIDDEN_AT_ROOT: [&str; 3] = ["$extend", "$recycle.bin", "system volume information"];

/// Builds a search index from volume listings. `own_profile` is the requesting user's profile folder name: other
/// users' profile folders are left out, so the service shows no more than that user could list themselves.
pub fn to_index(vols: Vec<Volume>, own_profile: Option<&str>) -> Index {
    const AT_ROOT: usize = usize::MAX - 1;
    const NONE: usize = usize::MAX;
    let own = own_profile.map(str::to_lowercase);
    let mut ix = Index::default();
    for v in vols {
        let r = ix.push(ROOT, &v.label, DIR, 0, 0);
        ix.roots.push((PathBuf::from(&v.label), r));
        let recs = v.recs;
        let n = recs.len();
        let pos: HashMap<u64, usize> = recs.iter().enumerate().map(|(i, x)| (x.frn, i)).collect();
        let par: Vec<usize> = recs.iter().map(|x| if x.parent == v.root_frn { AT_ROOT } else { pos.get(&x.parent).copied().unwrap_or(NONE) }).collect();
        // 0 undecided, 1 keep, 2 leave out.
        let mut state = vec![0u8; n];
        let is_dir = |i: usize| recs[i].attrs & 0x10 != 0;
        for i in 0..n {
            if par[i] != AT_ROOT {
                continue;
            }
            let lower = recs[i].name.to_lowercase();
            // NTFS metadata files ($MFT, $Bitmap, … — record numbers below 32) and hidden system folders.
            if HIDDEN_AT_ROOT.contains(&lower.as_str()) || (lower.starts_with('$') && recs[i].frn & 0xFFFF_FFFF_FFFF < 32) {
                state[i] = 2;
            }
            if lower == "users" && is_dir(i) {
                for k in 0..n {
                    if par[k] == i && is_dir(k) {
                        let name = recs[k].name.to_lowercase();
                        if !SHARED_PROFILES.contains(&name.as_str()) && own.as_deref() != Some(name.as_str()) {
                            state[k] = 2;
                        }
                    }
                }
            }
        }
        // Everything inherits its ancestors' verdict; chains that never reach the root (orphans, loops) are dropped.
        let mut chain = Vec::new();
        for i in 0..n {
            if state[i] != 0 {
                continue;
            }
            chain.clear();
            let mut j = i;
            let verdict = loop {
                if state[j] != 0 {
                    break state[j];
                }
                chain.push(j);
                if chain.len() > n {
                    break 2;
                }
                match par[j] {
                    AT_ROOT => break 1,
                    NONE => break 2,
                    p => j = p,
                }
            };
            for &c in &chain {
                state[c] = verdict;
            }
        }
        // Push the kept records, then point each at its parent's new position.
        let mut new_pos = vec![u32::MAX; n];
        let base = ix.entries.len();
        for i in (0..n).filter(|&i| state[i] == 1) {
            let f = crate::index::fold(&recs[i].name);
            let e = ix.make_entry(0, &recs[i].name, &f, if is_dir(i) { DIR } else { 0 }, 0, 0);
            new_pos[i] = ix.entries.len() as u32;
            ix.entries.push(e);
        }
        for i in (0..n).filter(|&i| state[i] == 1) {
            ix.entries[new_pos[i] as usize].parent = if par[i] == AT_ROOT { r } else { new_pos[par[i]] };
        }
        debug_assert!(ix.entries[base..].iter().all(|e| e.parent != u32::MAX));
    }
    ix.entries.shrink_to_fit();
    ix.names.shrink_to_fit();
    ix.folded.shrink_to_fit();
    ix.tight = true;
    ix.rebuild_children();
    ix
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v2(frn: u64, parent: u64, attrs: u32, name: &str) -> Vec<u8> {
        let n: Vec<u8> = name.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let len = (60 + n.len()).next_multiple_of(8);
        let mut r = vec![0u8; len];
        r[0..4].copy_from_slice(&(len as u32).to_le_bytes());
        r[4..6].copy_from_slice(&2u16.to_le_bytes());
        r[8..16].copy_from_slice(&frn.to_le_bytes());
        r[16..24].copy_from_slice(&parent.to_le_bytes());
        r[52..56].copy_from_slice(&attrs.to_le_bytes());
        r[56..58].copy_from_slice(&(n.len() as u16).to_le_bytes());
        r[58..60].copy_from_slice(&60u16.to_le_bytes());
        r[60..60 + n.len()].copy_from_slice(&n);
        r
    }

    fn v3(frn: u64, parent: u64, attrs: u32, name: &str) -> Vec<u8> {
        let n: Vec<u8> = name.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let len = (76 + n.len()).next_multiple_of(8);
        let mut r = vec![0u8; len];
        r[0..4].copy_from_slice(&(len as u32).to_le_bytes());
        r[4..6].copy_from_slice(&3u16.to_le_bytes());
        r[8..16].copy_from_slice(&frn.to_le_bytes());
        r[24..32].copy_from_slice(&parent.to_le_bytes());
        r[68..72].copy_from_slice(&attrs.to_le_bytes());
        r[72..74].copy_from_slice(&(n.len() as u16).to_le_bytes());
        r[74..76].copy_from_slice(&76u16.to_le_bytes());
        r[76..76 + n.len()].copy_from_slice(&n);
        r
    }

    #[test]
    fn parses_v2_and_v3() {
        let mut b = v2(100, 5, 0x10, "Docs");
        b.extend(v3(101, 100, 0x20, "گزارش.pdf"));
        let r = parse_records(&b);
        assert_eq!(
            r,
            vec![Rec { frn: 100, parent: 5, attrs: 0x10, name: "Docs".into() }, Rec { frn: 101, parent: 100, attrs: 0x20, name: "گزارش.pdf".into() }]
        );
        // A truncated record stops parsing instead of reading past the buffer.
        assert_eq!(parse_records(&b[..20]).len(), 0);
    }

    #[test]
    fn builds_paths_and_hides_what_the_user_could_not_list() {
        let rec = |frn: u64, parent: u64, dir: bool, name: &str| Rec { frn, parent, attrs: if dir { 0x10 } else { 0x20 }, name: name.into() };
        let root = 5;
        // Deliberately out of order: children before parents, as an MFT enumeration returns them.
        let recs = vec![
            rec(210, 200, false, "notes.txt"),
            rec(200, 100, true, "alice"),
            rec(300, 100, true, "bob"),
            rec(310, 300, false, "secret.txt"),
            rec(320, 100, true, "Public"),
            rec(321, 320, false, "shared.txt"),
            rec(100, root, true, "Users"),
            rec(6, root, false, "$Bitmap"),
            rec(400, root, true, "$Recycle.Bin"),
            rec(401, 400, false, "$R123.txt"),
            rec(500, root, true, "Projects"),
            rec(501, 500, false, "plan.md"),
            rec(900, 999, false, "orphan.txt"),
        ];
        let ix = to_index(vec![Volume { label: "C:".into(), root_frn: root, recs }], Some("Alice"));
        let mut paths: Vec<String> =
            (0..ix.entries.len() as u32).filter(|&i| ix.entries[i as usize].parent != ROOT).map(|i| ix.path(i).display().to_string()).collect();
        paths.sort();
        assert_eq!(
            paths,
            [
                r"C:\Projects",
                r"C:\Projects\plan.md",
                r"C:\Users",
                r"C:\Users\Public",
                r"C:\Users\Public\shared.txt",
                r"C:\Users\alice",
                r"C:\Users\alice\notes.txt"
            ]
        );
        assert_eq!(ix.live, 8);
        assert!(ix.lookup(std::path::Path::new(r"C:\Users\alice\notes.txt")).is_some());
    }

    #[test]
    fn volume_needs_admin_and_fails_cleanly() {
        if !lbf_win::process::is_elevated() {
            assert!(read_volume('C').is_err());
        }
    }
}
