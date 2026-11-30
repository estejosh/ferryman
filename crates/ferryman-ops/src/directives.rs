//! "What changed since version N" for the operator's directives file, in one call.
//!
//! The file is the operator's: Ferryman only reads it, from the path `[directives]` names in
//! `ferry.toml` (nothing is assumed when it does not). It has a `Version: N (...)` line and
//! a `### Version N (date)` heading per change, newest first. The optional knowledge file
//! has lines carrying an ISO date (`2026-11-25`); the ones dated on or after version N's
//! date are its additions since then.

use std::fs;

use ferryman_channel::ferry::Root;
use serde::Serialize;

use crate::rootconfig::RootConfig;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub version: u32,
    pub date: String,
    /// The first bold phrase of the entry: what it is about.
    pub title: String,
    /// The whole entry, heading included.
    pub body: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Since {
    pub current: Option<u32>,
    pub entries: Vec<Entry>,
    pub knowledge: Vec<String>,
}

fn version_heading(line: &str) -> Option<(u32, String)> {
    let rest = line.strip_prefix("### Version ")?;
    let (n, rest) = rest.split_once(' ')?;
    Some((
        n.parse().ok()?,
        rest.trim_matches(['(', ')', ' ']).to_string(),
    ))
}

/// The `Version: N` line.
#[must_use]
pub fn current(text: &str) -> Option<u32> {
    let rest = text.lines().find_map(|l| l.strip_prefix("Version:"))?;
    rest.split_whitespace().next()?.parse().ok()
}

fn title_of(body: &str) -> String {
    let bold = body.split("**").nth(1).unwrap_or("").trim();
    bold.to_string()
}

/// Entries newer than `n`, oldest first, and the knowledge lines dated on or after the
/// date of version `n` (all dated lines when that heading is not in the file).
#[must_use]
pub fn since(text: &str, knowledge: Option<&str>, n: u32) -> Since {
    let mut entries: Vec<Entry> = Vec::new();
    let mut open: Option<Entry> = None;
    for line in text.lines() {
        if line.starts_with("## ") || line.starts_with("### ") {
            entries.extend(open.take());
            if let Some((version, date)) = version_heading(line) {
                open = Some(Entry {
                    version,
                    date,
                    title: String::new(),
                    body: String::new(),
                });
            }
        }
        if let Some(entry) = open.as_mut() {
            entry.body.push_str(line);
            entry.body.push('\n');
        }
    }
    entries.extend(open);
    let floor = entries
        .iter()
        .find(|e| e.version == n)
        .map(|e| e.date.get(..10).unwrap_or("").to_string());
    entries.retain(|e| e.version > n);
    entries.sort_by_key(|e| e.version);
    for e in &mut entries {
        e.title = title_of(&e.body);
        e.body = e.body.trim_end().to_string();
    }
    let knowledge = knowledge
        .map(|k| {
            k.lines()
                .filter(|l| {
                    latest_date(l).is_some_and(|d| floor.as_deref().is_none_or(|f| d.as_str() >= f))
                })
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Since {
        current: current(text),
        entries,
        knowledge,
    }
}

/// The newest `YYYY-MM-DD` in a line.
fn latest_date(line: &str) -> Option<String> {
    let b = line.as_bytes();
    let digit = |i: usize, k: usize| b.get(i + k).is_some_and(u8::is_ascii_digit);
    (0..b.len().saturating_sub(9))
        .filter(|&i| {
            (0..4).all(|k| digit(i, k))
                && b[i + 4] == b'-'
                && (5..7).all(|k| digit(i, k))
                && b[i + 7] == b'-'
                && (8..10).all(|k| digit(i, k))
                && !(i > 0 && b[i - 1].is_ascii_digit())
        })
        .map(|i| line[i..i + 10].to_string())
        .max()
}

/// Read the configured files and answer for `n`. `None` when `[directives] file` is not
/// set or cannot be read: there is nothing to say, and nothing is guessed.
#[must_use]
pub fn since_for(root: &Root, n: u32) -> Option<Since> {
    let config = RootConfig::load(root);
    let text = fs::read_to_string(config.directives_file.as_ref()?).ok()?;
    let knowledge = config
        .knowledge_file
        .and_then(|p| fs::read_to_string(p).ok());
    Some(since(&text, knowledge.as_deref(), n))
}

/// One line per entry, for a screen that has little room.
#[must_use]
pub fn short(s: &Since) -> Vec<String> {
    s.entries
        .iter()
        .map(|e| format!("v{} ({}): {}", e.version, e.date, e.title))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# D\n\nVersion: 19 (2026-11-23)\n\n## What changed (newest first)\n\n\
### Version 19 (2026-11-23)\n- **Nineteen.**\n  - Do: x\n\n\
### Version 18 (2026-11-22)\n- **Eighteen.**\n\n\
### Version 15 (2026-11-20)\n- **Fifteen.**\n\n\
### Version 14 (2026-11-19)\n- **Fourteen.**\n\n## Later section\nVersion 99 is not here\n";

    #[test]
    fn since_14_returns_15_to_19_and_nothing_older() {
        let know =
            "- old fact (2026-11-10)\n- on the day (2026-11-19)\n- new fact 2026-11-24\nundated\n";
        let s = since(FILE, Some(know), 14);
        assert_eq!(s.current, Some(19));
        let got: Vec<u32> = s.entries.iter().map(|e| e.version).collect();
        assert_eq!(got, [15, 18, 19]);
        assert_eq!(s.entries[0].title, "Fifteen.");
        assert!(!s.entries.last().unwrap().body.contains("Eighteen"));
        assert_eq!(s.knowledge.len(), 2);
        assert!(since(FILE, None, 19).entries.is_empty());
    }
}
