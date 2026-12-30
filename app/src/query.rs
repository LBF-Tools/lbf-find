// SPDX-License-Identifier: MIT
//! Query language: words (all must match, diacritic/case/Persian-variant insensitive),
//! wildcards `*` `?`, alternatives `a|b`, negation `!x`, and filters:
//! `ext:pdf;docx`, `type:image|video|audio|doc|archive|code`, `size:>10mb`, `dm:today|week|month|year`,
//! `path:x`, `file:`, `folder:`.

use crate::index::{DELETED, DIR, Index, fold};

#[derive(Debug, Clone, PartialEq)]
enum Term {
    Text(Vec<String>),
    Glob(String),
    Ext(Vec<String>),
    SizeGt(u64),
    SizeLt(u64),
    Newer(u64),
    Path(String),
    FilesOnly,
    FoldersOnly,
}

#[derive(Debug, Clone, PartialEq)]
struct Cond {
    not: bool,
    term: Term,
}

#[derive(Debug, Clone, Default)]
pub struct Query {
    conds: Vec<Cond>,
}

fn type_exts(t: &str) -> Vec<String> {
    let list: &[&str] = match t {
        "image" | "pic" => &["jpg", "jpeg", "png", "gif", "bmp", "webp", "heic", "tif", "tiff", "svg", "ico", "raw", "dng", "avif"],
        "video" => &["mp4", "mkv", "mov", "avi", "wmv", "webm", "m4v", "mpg", "mpeg"],
        "audio" => &["mp3", "flac", "wav", "m4a", "ogg", "aac", "wma", "opus"],
        "doc" => &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "txt", "md", "rtf", "epub"],
        "archive" | "zip" => &["zip", "7z", "rar", "tar", "gz", "xz", "zst", "iso", "cab"],
        "code" => &["rs", "c", "h", "cpp", "cs", "java", "py", "js", "ts", "go", "html", "css", "json", "toml", "yaml", "yml", "xml", "sql", "ps1", "sh"],
        "exe" | "program" => &["exe", "msi", "bat", "cmd", "ps1", "lnk"],
        _ => &[],
    };
    list.iter().map(|s| s.to_string()).collect()
}

fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let (num, mult) = if let Some(n) = s.strip_suffix("gb") {
        (n, 1u64 << 30)
    } else if let Some(n) = s.strip_suffix("mb") {
        (n, 1 << 20)
    } else if let Some(n) = s.strip_suffix("kb") {
        (n, 1 << 10)
    } else {
        (s.as_str(), 1)
    };
    num.trim().parse::<f64>().ok().map(|v| (v * mult as f64) as u64)
}

/// FILETIME ticks for "now minus `days`".
fn days_ago(now: u64, days: u64) -> u64 {
    now.saturating_sub(days * 86_400 * 10_000_000)
}

pub fn now_filetime() -> u64 {
    // SAFETY: plain query.
    let ft = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

fn split(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in q.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

impl Query {
    pub fn parse(q: &str, now: u64) -> Query {
        let mut conds = Vec::new();
        for tok in split(q) {
            let (not, tok) = match tok.strip_prefix('!') {
                Some(t) if !t.is_empty() => (true, t.to_string()),
                _ => (false, tok),
            };
            let lower = tok.to_ascii_lowercase();
            let term = if let Some(v) = lower.strip_prefix("ext:") {
                Term::Ext(v.split([';', ',', '|']).map(|e| e.trim_start_matches('.').to_string()).filter(|e| !e.is_empty()).collect())
            } else if let Some(v) = lower.strip_prefix("type:") {
                Term::Ext(v.split('|').flat_map(type_exts).collect())
            } else if let Some(v) = lower.strip_prefix("size:") {
                if let Some(n) = v.strip_prefix('>').and_then(parse_size) {
                    Term::SizeGt(n)
                } else if let Some(n) = v.strip_prefix('<').and_then(parse_size) {
                    Term::SizeLt(n)
                } else {
                    continue;
                }
            } else if let Some(v) = lower.strip_prefix("dm:") {
                let days = match v {
                    "today" => 1,
                    "yesterday" => 2,
                    "week" | "thisweek" => 7,
                    "month" | "thismonth" => 31,
                    "year" | "thisyear" => 366,
                    _ => continue,
                };
                Term::Newer(days_ago(now, days))
            } else if let Some(v) = tok.strip_prefix("path:") {
                Term::Path(fold(v))
            } else if lower == "file:" {
                Term::FilesOnly
            } else if lower == "folder:" {
                Term::FoldersOnly
            } else if tok.contains('\\') && !tok.contains(['*', '?']) {
                // No name has a backslash: "docs\report" means the path.
                Term::Path(fold(&tok))
            } else if tok.contains(['*', '?']) {
                Term::Glob(fold(&tok))
            } else {
                Term::Text(tok.split('|').filter(|a| !a.is_empty()).map(fold).collect())
            };
            conds.push(Cond { not, term });
        }
        Query { conds }
    }

    pub fn is_empty(&self) -> bool {
        self.conds.is_empty()
    }

    fn matches(&self, idx: &Index, i: u32) -> bool {
        let e = &idx.entries[i as usize];
        if e.flags & DELETED != 0 || e.parent == crate::index::ROOT {
            return false;
        }
        let name = idx.folded_name(i);
        let is_dir = e.flags & DIR != 0;
        // Cheap conditions first; `path:` (needs the full path) last.
        let mut path_conds = Vec::new();
        for c in &self.conds {
            let ok = match &c.term {
                Term::Text(alts) => alts.iter().any(|a| name.contains(a.as_str())),
                Term::Glob(g) => glob(g.as_bytes(), name.as_bytes()),
                Term::Ext(exts) => !is_dir && name.rsplit_once('.').is_some_and(|(_, x)| exts.iter().any(|e| e == x)),
                Term::SizeGt(n) => !is_dir && e.size > *n,
                Term::SizeLt(n) => !is_dir && e.size < *n,
                Term::Newer(t) => e.mtime >= *t,
                Term::FilesOnly => !is_dir,
                Term::FoldersOnly => is_dir,
                Term::Path(_) => {
                    path_conds.push(c);
                    continue;
                }
            };
            if ok == c.not {
                return false;
            }
        }
        if !path_conds.is_empty() {
            let p = fold(&idx.path(i).display().to_string());
            for c in path_conds {
                if let Term::Path(x) = &c.term
                    && p.contains(x.as_str()) == c.not
                {
                    return false;
                }
            }
        }
        true
    }

    /// Matching entries, using all cores; sorted by name when the result is small enough.
    pub fn run(&self, idx: &Index) -> Vec<u32> {
        let n = idx.entries.len();
        let threads = std::thread::available_parallelism().map(|t| t.get()).unwrap_or(4).clamp(1, 16);
        let chunk = n.div_ceil(threads).max(1);
        let mut out: Vec<u32> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..n)
                .step_by(chunk)
                .map(|start| s.spawn(move || (start..(start + chunk).min(n)).map(|i| i as u32).filter(|i| self.matches(idx, *i)).collect::<Vec<u32>>()))
                .collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        });
        if out.len() <= 200_000 {
            out.sort_unstable_by(|a, b| idx.folded_name(*a).cmp(idx.folded_name(*b)));
        }
        out
    }
}

/// `*` and `?` wildcard match on folded bytes (whole name).
fn glob(p: &[u8], s: &[u8]) -> bool {
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::sample;

    fn names(idx: &Index, q: &str) -> Vec<String> {
        Query::parse(q, now_filetime()).run(idx).into_iter().map(|i| idx.name(i).to_string()).collect()
    }

    #[test]
    fn queries() {
        let (root, idx) = sample();
        assert_eq!(names(&idx, "resume"), vec!["Résumé.docx"]); // diacritics folded
        assert_eq!(names(&idx, "REPORT"), vec!["q4-report.pdf", "Reports"]);
        assert_eq!(names(&idx, "report file:"), vec!["q4-report.pdf"]);
        assert_eq!(names(&idx, "type:image"), vec!["holiday.JPG", "کتاب.png"]);
        assert_eq!(names(&idx, "ext:pdf;docx"), vec!["q4-report.pdf", "Résumé.docx"]);
        assert_eq!(names(&idx, "size:>1mb"), vec!["q4-report.pdf"]);
        assert_eq!(names(&idx, "*.jpg"), vec!["holiday.JPG"]);
        assert_eq!(names(&idx, "holiday|notes"), vec!["holiday.JPG", "notes.txt"]);
        assert_eq!(names(&idx, "type:image !holiday"), vec!["کتاب.png"]);
        assert_eq!(names(&idx, "path:reports file:"), vec!["q4-report.pdf"]);
        assert_eq!(names(&idx, "كتاب"), vec!["کتاب.png"]); // Arabic Kaf finds Persian Keheh
        assert_eq!(names(&idx, "dm:today ext:txt"), vec!["notes.txt"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn globbing() {
        assert!(glob(b"*.jpg", b"a.jpg"));
        assert!(glob(b"a?c*", b"abcdef"));
        assert!(!glob(b"*.png", b"a.jpg"));
    }
}
