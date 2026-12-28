// SPDX-License-Identifier: MIT
//! LBF Find's query service for other tools (protocol: `lbf_ipc::find`): search under a folder, folder sizes.

use crate::index::{DELETED, DIR, Index, ROOT, Shared};
use crate::query::{Query, now_filetime};
use lbf_ipc::find::{Hit, Reply, Request, VERSION};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Is entry `i` inside the subtree of `root`?
fn inside(idx: &Index, mut i: u32, root: u32) -> bool {
    for _ in 0..4096 {
        if i == root {
            return true;
        }
        if i == ROOT {
            return false;
        }
        i = idx.entries[i as usize].parent;
    }
    false
}

/// Total size of everything below folder `i`.
fn subtree_size(idx: &Index, i: u32) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![i];
    while let Some(d) = stack.pop() {
        for &c in idx.children.get(&d).map(Vec::as_slice).unwrap_or(&[]) {
            let e = &idx.entries[c as usize];
            if e.flags & DELETED != 0 {
                continue;
            }
            if e.flags & DIR != 0 {
                stack.push(c);
            } else {
                total += e.size;
            }
        }
    }
    total
}

pub fn answer(idx: &Index, building: bool, line: &str) -> Reply {
    let mut r = Reply { v: VERSION, ok: true, building, ..Default::default() };
    match serde_json::from_str::<Request>(line) {
        Ok(Request::Search { query, scope, limit, .. }) => {
            let q = Query::parse(&query, now_filetime());
            if q.is_empty() {
                return r;
            }
            let root = scope.as_deref().map(|s| idx.lookup(Path::new(s)));
            if matches!(root, Some(None)) {
                return r; // the folder is not indexed
            }
            let hits: Vec<u32> = q.run(idx).into_iter().filter(|&i| root.flatten().is_none_or(|rt| i != rt && inside(idx, i, rt))).collect();
            r.total = hits.len();
            r.hits = hits
                .into_iter()
                .take(limit.min(100_000))
                .map(|i| {
                    let e = &idx.entries[i as usize];
                    Hit { p: idx.path(i).display().to_string(), d: e.flags & DIR != 0, s: e.size, m: e.mtime }
                })
                .collect();
        }
        Ok(Request::Sizes { folders, .. }) => {
            r.sizes =
                folders.iter().map(|f| idx.lookup(Path::new(f)).filter(|&i| idx.entries[i as usize].flags & DIR != 0).map(|i| subtree_size(idx, i))).collect();
        }
        Err(e) => {
            r.ok = false;
            r.error = format!("bad request: {e}");
        }
    }
    r
}

/// Serves the query API on a background thread while LBF Find runs.
pub fn start(index: Shared, ready: Arc<AtomicBool>) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = Arc::clone(&stop);
    std::thread::spawn(move || {
        let pipe = lbf_ipc::pipe_name(lbf_ipc::find::SERVICE);
        let _ = lbf_ipc::serve(&pipe, &s2, &|line| {
            let reply = match index.read() {
                Ok(idx) => answer(&idx, !ready.load(Ordering::Relaxed), line),
                Err(_) => Reply { v: VERSION, ok: false, error: "index unavailable".into(), ..Default::default() },
            };
            serde_json::to_string(&reply).unwrap_or_default()
        });
    });
    stop
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_in_scope_and_sizes() {
        let (root, idx) = crate::index::tests::sample();
        let docs = root.join("Docs").display().to_string();
        let req = |r: &Request| answer(&idx, false, &serde_json::to_string(r).unwrap());
        // Everything matching "re" under Docs only (not Pictures, not Docs itself).
        let r = req(&Request::Search { v: 1, query: "r".into(), scope: Some(docs.clone()), limit: 50 });
        assert!(r.ok && r.total >= 2, "{r:?}");
        assert!(r.hits.iter().all(|h| lbf_ipc::find::under(&h.p, &docs) && h.p != docs));
        assert!(r.hits.iter().any(|h| h.p.ends_with("q4-report.pdf") && h.s == 2_000_000 && !h.d));
        // Folder sizes: Docs = 5,000 + 2,000,000 bytes; Pictures = 300,010; not indexed → None.
        let s = req(&Request::Sizes { v: 1, folders: vec![docs, root.join("Pictures").display().to_string(), r"Q:\nowhere".into()] });
        assert_eq!(s.sizes, vec![Some(2_005_000), Some(300_010), None]);
        assert!(!answer(&idx, false, "garbage").ok);
    }
}
