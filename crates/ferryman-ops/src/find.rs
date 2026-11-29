//! `ferry find`: search the ferry root for text or a file name, quickly.
//!
//! Recursive searches that walk build output (`target/`, `node_modules/`) are what made a
//! machine answer in minutes instead of milliseconds. So this walk never enters those
//! folders, never follows a symlink, reads only small files for their text, and stops at a
//! deadline. It reports when it stopped early instead of quietly returning a partial answer.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Folders that hold build output or caches, never the fleet's own files.
// ponytail: a fixed list, no index. Add a fleet-file index only if this stops answering in
// budget on a real root.
pub const SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".git",
    ".cache",
    "__pycache__",
    ".venv",
    ".gradle",
];

/// Files larger than this are matched by name only, never read for their text.
const MAX_CONTENT_BYTES: u64 = 256 * 1024;

/// The default time allowed for one search: under the 2 s a remote caller will wait for.
pub const DEFAULT_BUDGET: Duration = Duration::from_millis(1500);

/// One match: a file whose name matches (`line` is `None`) or a line inside a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: PathBuf,
    pub line: Option<usize>,
    pub text: String,
}

/// What a search found, and whether it had to stop before finishing.
#[derive(Debug, Default)]
pub struct Outcome {
    pub hits: Vec<Hit>,
    /// Build and cache folders that were not entered.
    pub pruned: usize,
    /// True when the limit or the time budget ended the search before it covered the root.
    pub stopped_early: bool,
}

/// Search `root` for `needle`, case-insensitively, in file names and in the text of small
/// files. Stops after `limit` hits or once `budget` has passed.
#[must_use]
pub fn search(root: &Path, needle: &str, limit: usize, budget: Duration) -> Outcome {
    let mut out = Outcome::default();
    let needle = needle.to_lowercase();
    if needle.is_empty() {
        return out;
    }
    let started = Instant::now();
    let mut folders = VecDeque::from([root.to_path_buf()]);
    'walk: while let Some(folder) = folders.pop_front() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if out.hits.len() >= limit || started.elapsed() >= budget {
                out.stopped_early = true;
                break 'walk;
            }
            // `file_type` does not follow symlinks, so a link cannot send the walk in a loop.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                let name = entry.file_name();
                if SKIP_DIRS.contains(&name.to_string_lossy().as_ref()) {
                    out.pruned += 1;
                } else {
                    folders.push_back(path);
                }
            } else if kind.is_file() {
                scan_file(&path, &needle, limit, &mut out);
            }
        }
    }
    out
}

fn scan_file(path: &Path, needle: &str, limit: usize, out: &mut Outcome) {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if name.contains(needle) {
        out.hits.push(Hit {
            path: path.to_path_buf(),
            line: None,
            text: String::new(),
        });
        return;
    }
    if !fs::metadata(path).is_ok_and(|meta| meta.len() <= MAX_CONTENT_BYTES) {
        return;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    for (index, line) in text.lines().enumerate() {
        if out.hits.len() >= limit {
            return;
        }
        if line.to_lowercase().contains(needle) {
            out.hits.push(Hit {
                path: path.to_path_buf(),
                line: Some(index + 1),
                text: line.trim().chars().take(200).collect(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_descends_into_build_output_and_answers_fast() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let root = dir.path();
        fs::write(root.join("RULES.md"), "fleet rule: ferry find works\n").expect("write");
        // A build folder full of matches. If the walk entered it, the 50-hit limit would
        // fill with these and the real file would be missed.
        let target = root.join("repo").join("target").join("debug");
        fs::create_dir_all(&target).expect("mkdir");
        for index in 0..2000 {
            fs::write(target.join(format!("artifact-{index}.o")), "ferry find").expect("write");
        }

        let started = Instant::now();
        let out = search(root, "ferry find", 50, DEFAULT_BUDGET);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
        assert_eq!(out.hits.len(), 1, "{:?}", out.hits);
        assert!(out.hits[0].path.ends_with("RULES.md"));
        assert_eq!(out.hits[0].line, Some(1));
        assert_eq!(out.pruned, 1);
        assert!(!out.stopped_early);
    }

    #[test]
    fn says_when_the_budget_ends_the_search() {
        let dir = tempfile::tempdir().expect("a temp dir");
        fs::write(dir.path().join("a.txt"), "x").expect("write");
        let out = search(dir.path(), "x", 10, Duration::ZERO);
        assert!(out.stopped_early);
    }
}
