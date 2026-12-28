// SPDX-License-Identifier: MIT
//! Keeps the index current with ReadDirectoryChangesW on each root (recursive).

use crate::index::{DIR, Shared, stat};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ};
use windows::Win32::Storage::FileSystem::*;
use windows::core::PCWSTR;

/// Adds `path` (and, for folders, everything below it) under its parent.
fn add(idx: &mut crate::index::Index, path: &Path) {
    if idx.lookup(path).is_some() {
        return;
    }
    let (Some(parent), Some(name)) = (path.parent().and_then(|p| idx.lookup(p)), path.file_name()) else { return };
    let Some((flags, size, mtime)) = stat(path) else { return };
    let i = idx.push(parent, &name.to_string_lossy(), flags, if flags & DIR != 0 { 0 } else { size }, mtime);
    if flags & DIR != 0 {
        let mut stack = vec![(i, path.to_path_buf())];
        while let Some((pi, dir)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let Ok(md) = e.metadata() else { continue };
                let mtime = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as u64 / 100 + 116_444_736_000_000_000)
                    .unwrap_or(0);
                let is_dir = md.is_dir();
                let ci = idx.push(pi, &e.file_name().to_string_lossy(), if is_dir { DIR } else { 0 }, if is_dir { 0 } else { md.len() }, mtime);
                if is_dir && !md.file_type().is_symlink() {
                    stack.push((ci, e.path()));
                }
            }
        }
    }
}

/// Watches `root` forever (call on its own thread). `changes` is bumped after every batch.
pub fn watch(root: PathBuf, index: Shared, changes: Arc<AtomicU64>, overflow: Arc<AtomicU64>) {
    let w = lbf_win::wide::wide_path(&root);
    // SAFETY: directory handle opened for change notification and closed on exit.
    let Ok(h) = (unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_LIST_DIRECTORY.0 | GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }) else {
        return;
    };
    let mut buf = vec![0u32; 16 * 1024]; // 64 KB, DWORD-aligned
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
    loop {
        let mut got = 0u32;
        // SAFETY: synchronous call into our aligned buffer.
        let ok = unsafe { ReadDirectoryChangesW(h, buf.as_mut_ptr() as *mut _, (buf.len() * 4) as u32, true, filter, Some(&mut got), None, None) };
        if ok.is_err() {
            break;
        }
        if got == 0 {
            overflow.fetch_add(1, Ordering::Relaxed); // too many changes at once: a rescan is needed
            continue;
        }
        let mut events: Vec<(u32, PathBuf)> = Vec::new();
        let base = buf.as_ptr() as *const u8;
        let mut off = 0usize;
        loop {
            // SAFETY: the system wrote a chain of FILE_NOTIFY_INFORMATION records into `buf`.
            let (next, action, name) = unsafe {
                let info = &*(base.add(off) as *const FILE_NOTIFY_INFORMATION);
                let len = info.FileNameLength as usize / 2;
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(info.FileName.as_ptr(), len));
                (info.NextEntryOffset as usize, info.Action.0, name)
            };
            events.push((action, root.join(name)));
            if next == 0 {
                break;
            }
            off += next;
        }
        if let Ok(mut idx) = index.write() {
            let mut old: Option<u32> = None;
            for (action, path) in events {
                match action {
                    1 => add(&mut idx, &path),
                    2 => {
                        if let Some(i) = idx.lookup(&path) {
                            idx.remove(i);
                        }
                    }
                    3 => {
                        if let (Some(i), Some((_, size, mtime))) = (idx.lookup(&path), stat(&path)) {
                            let e = &mut idx.entries[i as usize];
                            if e.flags & DIR == 0 {
                                e.size = size;
                            }
                            e.mtime = mtime;
                        }
                    }
                    4 => old = idx.lookup(&path),
                    5 => match old.take() {
                        Some(i) if path.parent().and_then(|p| idx.lookup(p)) == Some(idx.entries[i as usize].parent) => {
                            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            idx.rename(i, &name);
                        }
                        Some(i) => {
                            idx.remove(i);
                            add(&mut idx, &path);
                        }
                        None => add(&mut idx, &path),
                    },
                    _ => {}
                }
            }
        }
        changes.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: our handle.
    unsafe {
        let _ = CloseHandle(h);
    }
}
