// SPDX-License-Identifier: MIT
//! Keeps the index current with ReadDirectoryChangesW on each root (recursive).
//!
//! Watching starts before the first walk: what changes meanwhile is kept and applied to the finished index. When
//! Windows reports that changes were lost, the index has to be built again ([`Watch::lost`]).

use crate::index::{DIR, Index, Listed, Shared, list_dir, stat};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ};
use windows::Win32::Storage::FileSystem::*;
use windows::core::PCWSTR;

const ADDED: u32 = 1;
const REMOVED: u32 = 2;
const MODIFIED: u32 = 3;
const OLD_NAME: u32 = 4;
const NEW_NAME: u32 = 5;

/// More changes than this during one walk: walk again instead of keeping them.
const MAX_KEPT: usize = 500_000;

type Event = (u32, PathBuf);

/// Shared by the watching threads and the window.
#[derive(Default)]
pub struct Watch {
    /// Counts batches of changes: the current search is repeated.
    pub changes: AtomicU64,
    /// Counts losses: the index is no longer complete.
    pub lost: AtomicU64,
    /// Changes that wait for the index being built. `None`: apply at once.
    kept: Mutex<Option<Vec<Event>>>,
}

impl Watch {
    /// From now on changes are kept for the next index.
    pub fn hold(&self) {
        *self.kept.lock().unwrap_or_else(|e| e.into_inner()) = Some(Vec::new());
    }

    /// Puts the finished index in place, with everything that happened while it was built.
    pub fn release(&self, index: &Shared, mut new: Index) {
        // Applied in rounds without holding anything up; only the last, short one happens under the lock.
        for _ in 0..5 {
            let round = match self.kept.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                Some(k) if k.len() > 100 => std::mem::take(k),
                _ => break,
            };
            apply(&mut |f| f(&mut new), round);
        }
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        apply(&mut |f| f(&mut new), kept.take().unwrap_or_default());
        if let Ok(mut cur) = index.write() {
            new.epoch = cur.epoch + 1;
            *cur = new;
        }
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    fn take(&self, events: Vec<Event>, index: &Shared) {
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = kept.as_mut() {
            if k.len() + events.len() > MAX_KEPT {
                k.clear();
                self.lost.fetch_add(1, Ordering::Relaxed);
            } else {
                k.extend(events);
            }
            return;
        }
        drop(kept);
        apply(
            &mut |f| {
                if let Ok(mut ix) = index.write() {
                    f(&mut ix)
                }
            },
            events,
        );
        self.changes.fetch_add(1, Ordering::Relaxed);
    }
}

/// Runs a short change on the index (which others may search in between).
type With<'a> = &'a mut dyn FnMut(&mut dyn FnMut(&mut Index));

/// Adds `path` below its (known) parent. Returns true for a new folder whose contents have to be added as well.
fn add(ix: &mut Index, path: &Path, (attrs, size, mtime): (u32, u64, u64)) -> bool {
    let (Some(parent), Some(name)) = (path.parent().and_then(|p| ix.lookup(p)), path.file_name()) else { return false };
    let name = name.to_string_lossy();
    if let Some(i) = ix.child(parent, &name) {
        // Known already: replaced by a new file of the same name.
        let e = &mut ix.entries[i as usize];
        if e.flags & DIR == 0 {
            e.size = size;
        }
        e.mtime = mtime;
        return false;
    }
    if ix.excluded(path) {
        return false;
    }
    let dir = attrs & 0x10 != 0;
    ix.push(parent, &name, if dir { DIR } else { 0 }, if dir { 0 } else { size }, mtime);
    // Junctions and links are listed but not followed.
    dir && attrs & 0x400 == 0
}

/// Adds everything below a new folder. The disk is read without holding up searches.
fn add_contents(with: With, dir: PathBuf) {
    let mut stack = vec![dir];
    while let Some(dir) = stack.pop() {
        let list: Vec<Listed> = list_dir(&dir).unwrap_or_default();
        with(&mut |ix| {
            for (name, attrs, size, mtime) in &list {
                let p = dir.join(name);
                if add(ix, &p, (*attrs, *size, *mtime)) {
                    stack.push(p);
                }
            }
        });
    }
}

fn apply(with: With, events: Vec<Event>) {
    let mut old: Option<PathBuf> = None;
    for (action, path) in events {
        match action {
            ADDED | MODIFIED => {
                // Gone again already: its removal follows.
                let Some(s) = stat(&path) else { continue };
                let mut inside = false;
                with(&mut |ix| match ix.lookup(&path) {
                    Some(i) if action == MODIFIED => {
                        let e = &mut ix.entries[i as usize];
                        if e.flags & DIR == 0 {
                            e.size = s.1;
                        }
                        e.mtime = s.2;
                    }
                    _ => inside = add(ix, &path, s),
                });
                if inside {
                    add_contents(&mut *with, path);
                }
            }
            REMOVED => with(&mut |ix| {
                if let Some(i) = ix.lookup(&path) {
                    ix.remove(i);
                }
            }),
            OLD_NAME => old = Some(path),
            NEW_NAME => {
                let (from, mut done) = (old.take(), false);
                with(&mut |ix| {
                    let Some(i) = from.as_deref().and_then(|f| ix.lookup(f)) else { return };
                    // A file of the new name that was there before has been replaced.
                    if let Some(j) = ix.lookup(&path).filter(|j| *j != i) {
                        ix.remove(j);
                    }
                    let same_folder = path.parent().and_then(|p| ix.lookup(p)) == Some(ix.entries[i as usize].parent);
                    match path.file_name() {
                        Some(n) if same_folder && !ix.excluded(&path) => {
                            ix.rename(i, &n.to_string_lossy());
                            done = true;
                        }
                        _ => ix.remove(i),
                    }
                });
                if !done && let Some(s) = stat(&path) {
                    let mut inside = false;
                    with(&mut |ix| inside = add(ix, &path, s));
                    if inside {
                        add_contents(&mut *with, path);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Watches `root` forever (call on its own thread). `ready` is told once changes are being recorded.
pub fn watch(root: PathBuf, index: Shared, w: Arc<Watch>, ready: std::sync::mpsc::Sender<()>) {
    let name = lbf_win::wide::wide_path(&root);
    // SAFETY: directory handle opened for change notification and closed on exit.
    let Ok(h) = (unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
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
    // The system keeps a buffer of this size between calls: large enough for thousands of changes at once.
    let mut buf = vec![0u32; 256 * 1024]; // 1 MB, DWORD-aligned
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
    let mut got = 0u32;
    // Changes count from the first call on; an empty wait here would hold up the start, so tell right before it.
    let _ = ready.send(());
    loop {
        // SAFETY: synchronous call into our aligned buffer.
        let ok = unsafe { ReadDirectoryChangesW(h, buf.as_mut_ptr() as *mut _, (buf.len() * 4) as u32, true, filter, Some(&mut got), None, None) };
        if ok.is_err() {
            break;
        }
        if got == 0 {
            w.lost.fetch_add(1, Ordering::Relaxed); // too many changes at once
            continue;
        }
        let mut events: Vec<Event> = Vec::new();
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
            // Writing to a file reports it many times in a row.
            let e = (action, root.join(name));
            if events.last() != Some(&e) {
                events.push(e);
            }
            if next == 0 {
                break;
            }
            off += next;
        }
        w.take(events, &index);
    }
    // SAFETY: our handle.
    unsafe {
        let _ = CloseHandle(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{BuildProgress, build};
    use std::sync::RwLock;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    /// Paths in the index and on the disk.
    fn both(index: &Shared, root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let ix = index.read().unwrap();
        let live = |i: &u32| ix.entries[*i as usize].flags & crate::index::DELETED == 0 && ix.entries[*i as usize].parent != crate::index::ROOT;
        let mut a: Vec<PathBuf> = (0..ix.entries.len() as u32).filter(live).map(|i| ix.path(i)).collect();
        let (mut b, mut stack) = (vec![], vec![root.to_path_buf()]);
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                if e.path().is_dir() {
                    stack.push(e.path());
                }
                b.push(e.path());
            }
        }
        a.sort();
        b.sort();
        (a, b)
    }

    #[test]
    fn follows_everything_also_while_the_index_is_built() {
        let root = std::env::temp_dir().join(format!("lbffind-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/deep")).unwrap();
        for i in 0..200 {
            std::fs::write(root.join(format!("a/{i}.txt")), "x").unwrap();
        }
        let index: Shared = Arc::new(RwLock::new(Index::default()));
        let w = Arc::new(Watch::default());
        w.hold();
        let (tx, rx) = std::sync::mpsc::channel();
        let (r2, i2, w2) = (root.clone(), Arc::clone(&index), Arc::clone(&w));
        std::thread::spawn(move || watch(r2, i2, w2, tx));
        rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let p = BuildProgress { items: AtomicU64::new(0), cancel: AtomicBool::new(false) };
        let new = build(std::slice::from_ref(&root), &[], 4, &p, (0, 0, 0));
        // Between the walk and the moment the index is in place:
        std::fs::remove_file(root.join("a/7.txt")).unwrap();
        std::fs::rename(root.join("a/8.txt"), root.join("a/deep/eight.txt")).unwrap();
        std::fs::create_dir_all(root.join("b/new")).unwrap();
        std::fs::write(root.join("b/new/late.txt"), "late").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        w.release(&index, new);
        let same = |what: &str| {
            let t = Instant::now();
            loop {
                let (a, b) = both(&index, &root);
                if a == b {
                    return;
                }
                assert!(t.elapsed() < Duration::from_secs(10), "{what}: only in the index {:?}, only on the disk {:?}", diff(&a, &b), diff(&b, &a));
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        fn diff<'a>(a: &'a [PathBuf], b: &[PathBuf]) -> Vec<&'a PathBuf> {
            a.iter().filter(|x| !b.contains(x)).take(5).collect()
        }
        same("while building");
        // Afterwards: a folder that arrives whole, names that only look alike, replacing, moving away.
        std::fs::rename(root.join("a"), root.join("b/moved")).unwrap();
        std::fs::write(root.join("resume.txt"), "1").unwrap();
        std::fs::write(root.join("résumé.txt"), "2").unwrap();
        same("moved folder and twins");
        std::fs::remove_file(root.join("resume.txt")).unwrap();
        std::fs::write(root.join("new version.tmp"), "12345").unwrap();
        std::fs::rename(root.join("new version.tmp"), root.join("résumé.txt")).unwrap();
        same("replaced");
        let t = Instant::now();
        let size = || index.read().unwrap().lookup(&root.join("résumé.txt")).map(|i| index.read().unwrap().entries[i as usize].size);
        while size() != Some(5) {
            assert!(t.elapsed() < Duration::from_secs(5), "{:?}", size());
            std::thread::sleep(Duration::from_millis(20));
        }
        // Thousands at once.
        std::fs::create_dir_all(root.join("many")).unwrap();
        for i in 0..5000 {
            std::fs::write(root.join(format!("many/{i}")), "").unwrap();
        }
        std::fs::remove_dir_all(root.join("b")).unwrap();
        if w.lost.load(Ordering::Relaxed) == 0 {
            same("5,000 new files");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
