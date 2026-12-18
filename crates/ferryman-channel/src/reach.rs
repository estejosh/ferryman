//! Which machine has a project's files.
//!
//! On 16 Dec four orders nobody was assigned to ("read the chats in X:\ferry\creative\podcast")
//! were claimed on grouchly, whose disk does not have those projects, and came back empty.
//! Charon checks the capability map before it sends a job somewhere; an unassigned order never
//! passes Charon, so the worker asks the same map before it claims one.

use std::path::Path;

use serde_json::Value;

use crate::Order;

/// The shelves under the ferry root that hold projects (as in `scripts/capabilities.py`).
const SHELVES: [&str; 4] = ["creative", "products", "studio", "markets"];

/// The project folders `text` names by path, as (shelf, lowercased name): `X:\ferry\creative\tyca`
/// and `/mnt/nvme-storage/repos/ferry/creative/tyca` both name tyca.
fn folders(text: &str) -> Vec<(String, String)> {
    let parts: Vec<&str> = text.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    let mut out = Vec::new();
    for three in parts.windows(3) {
        let shelf = three[1].to_ascii_lowercase();
        if !three[0].to_ascii_lowercase().ends_with("ferry") || !SHELVES.contains(&shelf.as_str()) {
            continue;
        }
        let name: String = three[2]
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .collect();
        let name = name.trim_end_matches('.').to_lowercase();
        if !name.is_empty() && !out.contains(&(shelf.clone(), name.clone())) {
            out.push((shelf, name));
        }
    }
    out
}

/// Why this machine should leave `order` for another: it names a project's folder that is not
/// here, and another machine reports having every folder it names. An order assigned to this
/// machine waits too: run here it could only come back empty, and the hold says where to send it.
/// A folder no machine reports holds nothing: it may be new, or the map may be late.
#[must_use]
pub fn hold_reason(order: &Order) -> Option<String> {
    let needed = needed(order);
    if needed.is_empty() {
        return None;
    }
    let root = crate::ferry::find_root()?;
    let maps = root.comms_home("ferryman").join("head");
    elsewhere(
        &needed,
        &root.path,
        &maps,
        &crate::receipts::machine_label(),
    )
}

fn needed(order: &Order) -> Vec<(String, String)> {
    let task = order.payload.get("task").and_then(Value::as_str);
    folders(task.unwrap_or_default())
}

fn elsewhere(
    needed: &[(String, String)],
    root: &Path,
    maps: &Path,
    machine: &str,
) -> Option<String> {
    let missing: Vec<&str> = needed
        .iter()
        .filter(|(shelf, name)| !on_disk(&root.join(shelf), name))
        .map(|(_, name)| name.as_str())
        .collect();
    if missing.is_empty() {
        return None;
    }
    let other = std::fs::read_dir(maps)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().to_string_lossy().into_owned();
            let name = file.strip_prefix("capabilities-")?.strip_suffix(".json")?;
            let map: Value =
                serde_json::from_str(&std::fs::read_to_string(entry.path()).ok()?).ok()?;
            let has_all = needed
                .iter()
                .all(|(_, folder)| map["can"][format!("folder:{folder}")]["ok"] == true);
            (has_all && name != machine && !name.contains("sync-conflict"))
                .then(|| name.to_string())
        })
        .min()?;
    Some(format!(
        "the files for {} are on {other}, not on {machine}; {other}'s worker takes it",
        missing.join(", ")
    ))
}

/// Whether `shelf` holds a folder of this name, whatever its case, with more in it than the
/// synced `_project` notes: those alone are not the project's files.
fn on_disk(shelf: &Path, name: &str) -> bool {
    std::fs::read_dir(shelf).is_ok_and(|entries| {
        entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().to_lowercase() == name)
            .filter_map(|e| std::fs::read_dir(e.path()).ok())
            .any(|mut inside| inside.any(|e| e.is_ok_and(|e| e.file_name() != "_project")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_waits_for_the_machine_that_has_the_projects_files() {
        let dir = tempfile::tempdir().unwrap();
        let (root, maps) = (dir.path(), dir.path().join("head"));
        std::fs::create_dir_all(&maps).unwrap();
        std::fs::create_dir_all(root.join("products/Twerp/repo")).unwrap();
        std::fs::create_dir_all(root.join("creative/tyca/_project")).unwrap();
        std::fs::write(
            maps.join("capabilities-beastly.json"),
            r#"{"can":{"folder:tyca":{"ok":true},"folder:podcast":{"ok":true},"folder:twerp":{"ok":true},"folder:gone":{"ok":false}}}"#,
        )
        .unwrap();
        std::fs::write(maps.join("capabilities-grouchly.json"), r#"{"can":{}}"#).unwrap();
        let ask = |text: &str| elsewhere(&folders(text), root, &maps, "grouchly");

        let held = ask(r"read X:\ferry\creative\tyca\_project\ROADMAP.md.").expect("held");
        assert!(held.contains("tyca") && held.contains("beastly"), "{held}");
        assert!(ask("read /mnt/nvme-storage/repos/ferry/creative/podcast.").is_some());
        assert_eq!(ask(r"fix X:\ferry\products\twerp\repo"), None, "here too");
        assert_eq!(ask(r"fix X:\ferry\products\gone"), None, "nobody has it");
        assert_eq!(ask(r"read X:\ferry\markets\brand-new"), None, "unknown");
        assert_eq!(ask("tidy the docs"), None);
        assert_eq!(
            elsewhere(&folders(r"X:\ferry\creative\tyca"), root, &maps, "beastly"),
            None,
            "the machine the map names never waits for itself"
        );
    }
}
