// SPDX-License-Identifier: MIT
//! The file index: a flat, append-only arena of entries with parent links, original and
//! search-folded names, size, modification time and flags. Built by a parallel directory
//! walk, updated by change notifications, snapshotted to disk for instant restarts.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use windows::Win32::Storage::FileSystem::*;
use windows::core::PCWSTR;

pub const DIR: u32 = 1;
pub const DELETED: u32 = 2;
/// The folded name equals the original (stored once, in `names`).
pub const SAME: u32 = 4;
pub const ROOT: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct Entry {
    pub parent: u32,
    pub name_off: u32,
    pub fold_off: u32,
    pub name_len: u16,
    pub fold_len: u16,
    pub flags: u32,
    pub size: u64,
    /// FILETIME ticks (100 ns since 1601).
    pub mtime: u64,
}

#[derive(Default)]
pub struct Index {
    pub entries: Vec<Entry>,
    pub names: String,
    pub folded: String,
    /// Directory → children (built after loading/walking; used to apply change notifications).
    pub children: HashMap<u32, Vec<u32>>,
    pub roots: Vec<(PathBuf, u32)>,
    pub live: usize,
    /// Path prefixes that are left out, in lower case.
    pub exclude: Vec<String>,
    /// Which index this is: row numbers of an earlier one mean other files.
    pub epoch: u64,
    /// Grow buffers in small steps (set once an index is built or loaded).
    pub tight: bool,
}

/// Search folding: lowercase, diacritics and Arabic/Persian letter variants unified (lbf-text).
pub fn fold(s: &str) -> String {
    if s.is_ascii() { s.to_ascii_lowercase() } else { lbf_text::fold(s) }
}

impl Index {
    pub fn name(&self, i: u32) -> &str {
        let e = &self.entries[i as usize];
        &self.names[e.name_off as usize..e.name_off as usize + e.name_len as usize]
    }

    pub fn folded_name(&self, i: u32) -> &str {
        let e = &self.entries[i as usize];
        if e.flags & SAME != 0 {
            return &self.names[e.fold_off as usize..e.fold_off as usize + e.fold_len as usize];
        }
        &self.folded[e.fold_off as usize..e.fold_off as usize + e.fold_len as usize]
    }

    pub fn push(&mut self, parent: u32, name: &str, flags: u32, size: u64, mtime: u64) -> u32 {
        let f = fold(name);
        let e = self.make_entry(parent, name, &f, flags, size, mtime);
        self.entries.push(e);
        self.live += 1;
        let i = (self.entries.len() - 1) as u32;
        if parent != ROOT {
            self.children.entry(parent).or_default().push(i);
        }
        i
    }

    /// Grows big buffers by ~3% instead of doubling: a 60 MB arena must not become 120 MB
    /// because one file was added.
    fn room(&mut self, name: usize, folded: usize) {
        if !self.tight {
            return; // initial build: normal doubling, shrunk at the end
        }
        fn grow<T>(v: &mut Vec<T>, extra: usize) {
            if v.capacity() - v.len() < extra {
                v.reserve_exact(extra.max(v.len() / 32).max(1024));
            }
        }
        fn grow_s(s: &mut String, extra: usize) {
            if s.capacity() - s.len() < extra {
                s.reserve_exact(extra.max(s.len() / 32).max(16 * 1024));
            }
        }
        grow(&mut self.entries, 1);
        grow_s(&mut self.names, name);
        grow_s(&mut self.folded, folded);
    }

    /// Appends the names and returns the entry (shares storage when folding changes nothing).
    pub fn make_entry(&mut self, parent: u32, name: &str, f: &str, flags: u32, size: u64, mtime: u64) -> Entry {
        self.room(name.len(), f.len());
        let name_off = self.names.len() as u32;
        let name_len = name.len().min(u16::MAX as usize) as u16;
        self.names.push_str(name);
        if f == name {
            Entry { parent, name_off, fold_off: name_off, name_len, fold_len: name_len, flags: flags | SAME, size, mtime }
        } else {
            let fold_off = self.folded.len() as u32;
            self.folded.push_str(f);
            Entry { parent, name_off, fold_off, name_len, fold_len: f.len().min(u16::MAX as usize) as u16, flags, size, mtime }
        }
    }

    /// Is `path` below (or equal to) an excluded folder?
    pub fn excluded(&self, path: &Path) -> bool {
        !self.exclude.is_empty() && is_excluded(&self.exclude, path)
    }

    pub fn path(&self, mut i: u32) -> PathBuf {
        let mut parts = Vec::new();
        // (The limit only matters for a damaged index with a loop in it.)
        while i != ROOT && parts.len() < 4096 {
            parts.push(self.name(i));
            i = self.entries[i as usize].parent;
        }
        let mut p = PathBuf::new();
        for (n, s) in parts.iter().rev().enumerate() {
            if n == 0 { p.push(format!("{s}\\")) } else { p.push(s) }
        }
        p
    }

    pub fn folder_of(&self, i: u32) -> PathBuf {
        let parent = self.entries[i as usize].parent;
        if parent == ROOT { PathBuf::new() } else { self.path(parent) }
    }

    pub fn rebuild_children(&mut self) {
        self.children.clear();
        for (i, e) in self.entries.iter().enumerate() {
            if e.parent != ROOT && e.flags & DELETED == 0 {
                self.children.entry(e.parent).or_default().push(i as u32);
            }
        }
        self.live = self.entries.iter().filter(|e| e.flags & DELETED == 0).count();
    }

    /// Finds an entry by full path (case-insensitive).
    pub fn lookup(&self, path: &Path) -> Option<u32> {
        let lower = path.display().to_string().to_ascii_lowercase();
        let (root, mut cur) = self
            .roots
            .iter()
            .filter(|(r, _)| {
                let r = r.display().to_string().to_ascii_lowercase();
                let r = r.trim_end_matches('\\');
                lower == r || lower.starts_with(&format!("{r}\\"))
            })
            .max_by_key(|(r, _)| r.as_os_str().len())
            .map(|(r, i)| (r.clone(), *i))?;
        let rest = path.display().to_string();
        let rest = rest.get(root.display().to_string().trim_end_matches('\\').len()..).unwrap_or("");
        for c in Path::new(rest.trim_start_matches('\\')).components() {
            let name = c.as_os_str().to_string_lossy();
            if name == "\\" {
                continue;
            }
            cur = self.child(cur, &name)?;
        }
        Some(cur)
    }

    /// The entry called `name` in folder `parent`. Only capital and small letters are treated alike, as Windows does:
    /// "resume" and "résumé" are found by the same search, but are two files.
    pub fn child(&self, parent: u32, name: &str) -> Option<u32> {
        let kids = self.children.get(&parent)?;
        let live = |k: &&u32| self.entries[**k as usize].flags & DELETED == 0;
        if let Some(k) = kids.iter().filter(live).find(|k| self.name(**k) == name) {
            return Some(*k);
        }
        let lower = name.to_lowercase();
        let f = fold(name);
        kids.iter().filter(live).find(|k| self.folded_name(**k) == f && self.name(**k).to_lowercase() == lower).copied()
    }

    pub fn remove(&mut self, i: u32) {
        // Mark the entry and everything below it deleted.
        let mut stack = vec![i];
        while let Some(x) = stack.pop() {
            let e = &mut self.entries[x as usize];
            if e.flags & DELETED == 0 {
                e.flags |= DELETED;
                self.live -= 1;
            }
            if let Some(kids) = self.children.remove(&x) {
                stack.extend(kids);
            }
        }
        let p = self.entries[i as usize].parent;
        if let Some(k) = self.children.get_mut(&p) {
            k.retain(|c| *c != i);
        }
    }

    pub fn rename(&mut self, i: u32, new_name: &str) {
        let f = fold(new_name);
        let old = self.entries[i as usize];
        let e = self.make_entry(old.parent, new_name, &f, old.flags & !SAME, old.size, old.mtime);
        self.entries[i as usize] = e;
    }

    // ---- snapshot ---------------------------------------------------------------

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("tmp");
        let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        self.write_to(&mut f)?;
        f.flush()?;
        drop(f);
        std::fs::rename(tmp, path)
    }

    /// The snapshot format (also what the indexing service sends over its pipe).
    pub fn write_to(&self, f: &mut impl Write) -> std::io::Result<()> {
        f.write_all(b"LBFIDX02")?;
        f.write_all(&(self.roots.len() as u32).to_le_bytes())?;
        for (p, i) in &self.roots {
            let s = p.display().to_string();
            f.write_all(&(s.len() as u32).to_le_bytes())?;
            f.write_all(s.as_bytes())?;
            f.write_all(&i.to_le_bytes())?;
        }
        f.write_all(&(self.entries.len() as u64).to_le_bytes())?;
        // SAFETY: Entry is plain #[repr(C)] data.
        let bytes = unsafe { std::slice::from_raw_parts(self.entries.as_ptr() as *const u8, self.entries.len() * std::mem::size_of::<Entry>()) };
        f.write_all(bytes)?;
        for s in [&self.names, &self.folded] {
            f.write_all(&(s.len() as u64).to_le_bytes())?;
            f.write_all(s.as_bytes())?;
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Option<Index> {
        let mut data = Vec::new();
        std::fs::File::open(path).ok()?.read_to_end(&mut data).ok()?;
        Index::from_bytes(&data)
    }

    pub fn from_bytes(data: &[u8]) -> Option<Index> {
        let mut r = data;
        let mut take = |n: usize| -> Option<&[u8]> {
            if r.len() < n {
                return None;
            }
            let (a, b) = r.split_at(n);
            r = b;
            Some(a)
        };
        if take(8)? != b"LBFIDX02" {
            return None;
        }
        let u32_ = |b: &[u8]| u32::from_le_bytes(b.try_into().unwrap_or([0; 4]));
        let u64_ = |b: &[u8]| u64::from_le_bytes(b.try_into().unwrap_or([0; 8]));
        let nroots = u32_(take(4)?);
        let mut roots = Vec::new();
        for _ in 0..nroots {
            let l = u32_(take(4)?) as usize;
            let s = String::from_utf8(take(l)?.to_vec()).ok()?;
            roots.push((PathBuf::from(s), u32_(take(4)?)));
        }
        let n = u64_(take(8)?) as usize;
        let raw = take(n.checked_mul(std::mem::size_of::<Entry>())?)?;
        let mut entries = vec![Entry::default(); n];
        // SAFETY: copying exactly n * size_of::<Entry>() bytes into a properly sized Vec<Entry>.
        unsafe { std::ptr::copy_nonoverlapping(raw.as_ptr(), entries.as_mut_ptr() as *mut u8, raw.len()) };
        let nl = u64_(take(8)?) as usize;
        let names = String::from_utf8(take(nl)?.to_vec()).ok()?;
        let fl = u64_(take(8)?) as usize;
        let folded = String::from_utf8(take(fl)?.to_vec()).ok()?;
        // A damaged file (power failure) must not bring the program down at every start.
        let slice = |s: &str, off: u32, len: u16| s.get(off as usize..off as usize + len as usize).is_some();
        let sound = |e: &Entry| {
            slice(&names, e.name_off, e.name_len)
                && slice(if e.flags & SAME != 0 { &names } else { &folded }, e.fold_off, e.fold_len)
                && (e.parent == ROOT || (e.parent as usize) < n)
        };
        if !entries.iter().all(sound) || roots.iter().any(|(_, i)| *i as usize >= n) {
            return None;
        }
        let mut idx = Index { entries, names, folded, children: HashMap::new(), roots, live: 0, tight: true, ..Default::default() };
        idx.rebuild_children();
        Some(idx)
    }
}

// ---- building -----------------------------------------------------------------

pub struct BuildProgress {
    pub items: AtomicU64,
    pub cancel: AtomicBool,
}

/// Attributes, size and time.
pub fn stat(p: &Path) -> Option<(u32, u64, u64)> {
    let w = lbf_win::wide::wide_path(p);
    let mut d = WIN32_FILE_ATTRIBUTE_DATA::default();
    // SAFETY: valid path and output struct.
    unsafe { GetFileAttributesExW(PCWSTR(w.as_ptr()), GetFileExInfoStandard, &mut d as *mut _ as *mut _).ok()? };
    let size = ((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64;
    let mtime = ((d.ftLastWriteTime.dwHighDateTime as u64) << 32) | d.ftLastWriteTime.dwLowDateTime as u64;
    Some((d.dwFileAttributes, size, mtime))
}

/// Name, attributes, size and time of an entry.
pub type Listed = (String, u32, u64, u64);

/// Is `path` below (or equal to) one of `prefixes` (lower case)?
fn is_excluded(prefixes: &[String], path: &Path) -> bool {
    let p = path.to_string_lossy().to_lowercase();
    prefixes.iter().any(|x| p.strip_prefix(x.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\')))
}

pub fn list_dir(dir: &Path) -> Option<Vec<Listed>> {
    let pattern = lbf_win::wide::wide_path(&dir.join("*"));
    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: FindFirstFileExW with a NUL-terminated pattern; the handle is closed below.
    unsafe {
        let h =
            FindFirstFileExW(PCWSTR(pattern.as_ptr()), FindExInfoBasic, &mut data as *mut _ as *mut _, FindExSearchNameMatch, None, FIND_FIRST_EX_LARGE_FETCH)
                .ok()?;
        let mut out = Vec::new();
        loop {
            let name = lbf_win::from_wide(&data.cFileName);
            if name != "." && name != ".." {
                let size = ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64;
                let mtime = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32) | data.ftLastWriteTime.dwLowDateTime as u64;
                out.push((name, data.dwFileAttributes, size, mtime));
            }
            if FindNextFileW(h, &mut data).is_err() {
                break;
            }
        }
        let _ = FindClose(h);
        Some(out)
    }
}

/// Walks `roots` with `threads` workers. Junctions/symlinks are recorded but not followed.
/// `hint` = (entries, names bytes, folded bytes) of a previous index, to size buffers once.
pub fn build(roots: &[PathBuf], exclude: &[String], threads: usize, progress: &BuildProgress, hint: (usize, usize, usize)) -> Index {
    let mut start = Index::default();
    start.entries.reserve(hint.0 + hint.0 / 16);
    start.names.reserve(hint.1 + hint.1 / 16);
    start.folded.reserve(hint.2 + hint.2 / 16);
    let idx = Mutex::new(start);
    let queue: Mutex<(Vec<(u32, PathBuf)>, usize)> = Mutex::new((Vec::new(), 0));
    {
        let mut ix = idx.lock().unwrap_or_else(|e| e.into_inner());
        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
        for r in roots {
            let label = r.display().to_string().trim_end_matches('\\').to_string();
            let i = ix.push(ROOT, &label, DIR, 0, 0);
            ix.roots.push((PathBuf::from(&label), i));
            q.0.push((i, r.clone()));
        }
    }
    let excluded = lower_prefixes(exclude);
    let wake = Condvar::new();
    std::thread::scope(|s| {
        for _ in 0..threads.max(1) {
            s.spawn(|| {
                loop {
                    let job = {
                        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if progress.cancel.load(Ordering::Relaxed) {
                                q.0.clear();
                            }
                            if let Some(j) = q.0.pop() {
                                q.1 += 1;
                                break Some(j);
                            }
                            if q.1 == 0 {
                                break None;
                            }
                            q = wake.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some((parent, dir)) = job else {
                        wake.notify_all();
                        return;
                    };
                    let mut subdirs = Vec::new();
                    if let Some(list) = list_dir(&dir) {
                        // Fold outside the lock, then append the whole directory at once.
                        let prepared: Vec<_> = list.into_iter().map(|(n, a, sz, mt)| (fold(&n), n, a, sz, mt)).collect();
                        let mut ix = idx.lock().unwrap_or_else(|e| e.into_inner());
                        for (f, n, attr, size, mtime) in prepared {
                            let is_dir = attr & 0x10 != 0;
                            let i = ix.entries.len() as u32;
                            let e = ix.make_entry(parent, &n, &f, if is_dir { DIR } else { 0 }, if is_dir { 0 } else { size }, mtime);
                            ix.entries.push(e);
                            if is_dir && attr & 0x400 == 0 {
                                let p = dir.join(&n);
                                if excluded.is_empty() || !is_excluded(&excluded, &p) {
                                    subdirs.push((i, p));
                                }
                            }
                        }
                        progress.items.store(ix.entries.len() as u64, Ordering::Relaxed);
                    }
                    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                    q.0.extend(subdirs);
                    q.1 -= 1;
                    drop(q);
                    wake.notify_all();
                }
            });
        }
    });
    let mut ix = idx.into_inner().unwrap_or_else(|e| e.into_inner());
    ix.entries.shrink_to_fit();
    ix.names.shrink_to_fit();
    ix.folded.shrink_to_fit();
    ix.tight = true;
    ix.exclude = excluded;
    ix.rebuild_children();
    ix
}

pub fn lower_prefixes(exclude: &[String]) -> Vec<String> {
    exclude.iter().map(|e| e.trim_end_matches('\\').to_lowercase()).filter(|e| !e.is_empty()).collect()
}

/// All fixed drives (C:\, D:\, …).
pub fn fixed_drives() -> Vec<PathBuf> {
    // SAFETY: plain queries.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| PathBuf::from(format!("{}:\\", (b'A' + i) as char)))
        .filter(|p| {
            let w = lbf_win::wide::wide_path(p);
            // SAFETY: valid root path.
            unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) == 3 } // DRIVE_FIXED
        })
        .collect()
}

pub type Shared = Arc<std::sync::RwLock<Index>>;

/// Returns freed heap memory to the system (after big index swaps).
pub fn release_free_memory() {
    // SAFETY: compacting our own process heap.
    unsafe {
        if let Ok(h) = windows::Win32::System::Memory::GetProcessHeap() {
            let _ = windows::Win32::System::Memory::HeapCompact(h, windows::Win32::System::Memory::HEAP_FLAGS(0));
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn sample() -> (PathBuf, Index) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("lbffind-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Docs/Reports")).unwrap();
        std::fs::create_dir_all(root.join("Pictures")).unwrap();
        std::fs::write(root.join("Docs/Résumé.docx"), vec![0u8; 5000]).unwrap();
        std::fs::write(root.join("Docs/Reports/q4-report.pdf"), vec![0u8; 2_000_000]).unwrap();
        std::fs::write(root.join("Pictures/holiday.JPG"), vec![0u8; 300_000]).unwrap();
        std::fs::write(root.join("Pictures/کتاب.png"), vec![0u8; 10]).unwrap();
        std::fs::write(root.join("notes.txt"), b"hi").unwrap();
        let p = BuildProgress { items: AtomicU64::new(0), cancel: AtomicBool::new(false) };
        let idx = build(std::slice::from_ref(&root), &[], 4, &p, (0, 0, 0));
        (root, idx)
    }

    #[test]
    fn builds_looks_up_and_snapshots() {
        let (root, mut idx) = sample();
        assert_eq!(idx.live, 1 + 3 + 5); // root + 3 folders + 5 files
        let r = idx.lookup(&root.join("Docs/Reports/q4-report.pdf")).expect("found");
        assert_eq!(idx.entries[r as usize].size, 2_000_000);
        assert_eq!(idx.path(r), root.join("Docs/Reports/q4-report.pdf"));
        let snap = root.join("index.bin");
        idx.save(&snap).unwrap();
        let loaded = Index::load(&snap).unwrap();
        assert_eq!(loaded.live, idx.live);
        assert_eq!(loaded.lookup(&root.join("Pictures/holiday.JPG")).map(|i| loaded.name(i).to_string()), Some("holiday.JPG".into()));
        let d = idx.lookup(&root.join("Docs")).unwrap();
        idx.remove(d);
        assert_eq!(idx.live, 9 - 4);
        assert!(idx.lookup(&root.join("Docs/Résumé.docx")).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Fills in size and modification time for an index that only has names (from the indexing service), one directory
/// listing per folder, without blocking searches for long. Returns the number of folders listed.
pub fn fill_details(index: &Shared, threads: usize, progress: &BuildProgress) -> usize {
    // (directory entry, its path) for every live folder, taken under one short read lock.
    let dirs: Vec<(u32, PathBuf)> = match index.read() {
        Ok(ix) => (0..ix.entries.len() as u32).filter(|&i| ix.entries[i as usize].flags & (DIR | DELETED) == DIR).map(|i| (i, ix.path(i))).collect(),
        Err(_) => return 0,
    };
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..threads.max(1) {
            s.spawn(|| {
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    if k >= dirs.len() || progress.cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let (d, path) = &dirs[k];
                    let Some(list) = list_dir(path) else { continue };
                    let Ok(mut ix) = index.write() else { return };
                    let kids = ix.children.get(d).cloned().unwrap_or_default();
                    for (name, attr, size, mtime) in list {
                        if let Some(&c) = kids.iter().find(|&&c| ix.name(c) == name) {
                            let e = &mut ix.entries[c as usize];
                            e.size = if attr & 0x10 != 0 { 0 } else { size };
                            e.mtime = mtime;
                        }
                    }
                    drop(ix);
                    progress.items.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });
    dirs.len()
}

#[cfg(test)]
mod fill_tests {
    use super::*;

    #[test]
    fn fills_sizes_and_dates_for_a_names_only_index() {
        let (_root, mut idx) = tests::sample();
        // Folder dates can move on after the sample was built; files must match exactly, folders must be filled.
        let key = |e: &Entry| (e.size, if e.flags & DIR != 0 { u64::from(e.mtime != 0) } else { e.mtime });
        let want: Vec<(u64, u64)> = idx.entries.iter().map(key).collect();
        for e in idx.entries.iter_mut() {
            e.size = 0;
            e.mtime = 0;
        }
        let shared: Shared = Arc::new(std::sync::RwLock::new(idx));
        let p = BuildProgress { items: AtomicU64::new(0), cancel: AtomicBool::new(false) };
        let dirs = fill_details(&shared, 4, &p);
        assert!(dirs >= 3);
        let got: Vec<(u64, u64)> = shared.read().unwrap().entries.iter().map(key).collect();
        // Every file and folder below the root has its details back (the root itself has none).
        assert_eq!(&got[1..], &want[1..]);
    }
}

#[cfg(test)]
mod twin_tests {
    use super::*;

    #[test]
    fn names_that_only_fold_alike_are_different_files() {
        let mut ix = Index::default();
        let r = ix.push(ROOT, "C:", DIR, 0, 0);
        ix.roots.push((PathBuf::from("C:"), r));
        let a = ix.push(r, "Résumé.docx", 0, 1, 1);
        let b = ix.push(r, "resume.docx", 0, 2, 2);
        let k = ix.push(r, "كتاب.txt", 0, 3, 3); // Arabic kaf
        assert_eq!(ix.lookup(Path::new(r"C:\RESUME.DOCX")), Some(b));
        assert_eq!(ix.lookup(Path::new(r"c:\RÉSUMÉ.docx")), Some(a));
        assert_eq!(ix.lookup(Path::new(r"C:\کتاب.txt")), None, "Persian keheh: another file");
        assert_eq!(ix.lookup(Path::new(r"C:\كتاب.txt")), Some(k));
    }

    #[test]
    fn a_damaged_snapshot_is_refused_or_harmless() {
        let (root, idx) = tests::sample();
        let mut good = Vec::new();
        idx.write_to(&mut good).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as usize
        };
        for _ in 0..20_000 {
            let mut d = good.clone();
            for _ in 0..1 + rnd() % 3 {
                let at = rnd() % d.len();
                d[at] = rnd() as u8;
            }
            if let Some(ix) = Index::from_bytes(&d) {
                for i in 0..ix.entries.len() as u32 {
                    let _ = (ix.name(i).len(), ix.folded_name(i).len(), ix.path(i));
                }
            }
        }
    }

    #[test]
    fn excluding_a_folder_leaves_its_neighbours() {
        let root = std::env::temp_dir().join(format!("lbffind-excl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["temp", "template"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
            std::fs::write(root.join(d).join("x.txt"), "x").unwrap();
        }
        let p = BuildProgress { items: AtomicU64::new(0), cancel: AtomicBool::new(false) };
        let ix = build(std::slice::from_ref(&root), &[root.join("Temp").display().to_string()], 2, &p, (0, 0, 0));
        assert!(ix.lookup(&root.join("template/x.txt")).is_some() && ix.lookup(&root.join("temp/x.txt")).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
