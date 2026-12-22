//! Which build of the Ferry app each paired phone runs, as the phone itself says.
//!
//! Josh, 15 Dec: a phone stayed on an old build and nobody could tell from the computer. The app
//! sends `x-ferry-app: <device id>/<build>`; only calls that already passed sign-in are noted,
//! in `<ferry root>/state/phones.json`. A fact for people to read, never used to decide access.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Phone {
    build: u32,
    seen_at: String,
    /// When the app's own board screen last read the board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    board_at: Option<String>,
}

static LOCK: Mutex<()> = Mutex::new(());
/// Far more than one person's phones; stops a signed-in caller growing the file.
const MAX: usize = 50;

fn read(root: &Path) -> BTreeMap<String, Phone> {
    std::fs::read_to_string(root.join("state").join("phones.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Note a signed-in call from the app. Anything malformed is ignored.
pub(super) fn seen(root: &Path, headers: &HeaderMap, path: &str) {
    let Some((id, build)) = headers
        .get("x-ferry-app")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once('/'))
    else {
        return;
    };
    let Ok(build) = build.parse::<u32>() else {
        return;
    };
    if id.is_empty() || id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return;
    }
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = read(root);
    if !all.contains_key(id) && all.len() >= MAX {
        return;
    }
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let phone = all.entry(id.to_string()).or_default();
    phone.build = build;
    phone.seen_at.clone_from(&now);
    if path == "/api/board" {
        phone.board_at = Some(now);
    }
    let file = root.join("state").join("phones.json");
    let fresh = file.with_extension("json.tmp");
    if let Ok(text) = serde_json::to_string_pretty(&all) {
        let _ = std::fs::create_dir_all(root.join("state"));
        if std::fs::write(&fresh, text).is_ok() {
            let _ = std::fs::rename(&fresh, &file);
        }
    }
}

/// Add `build`, `seen_at` and `board_at` to each device that has reported.
pub(super) fn describe(root: &Path, devices: &mut Value) {
    let all = read(root);
    for device in devices.as_array_mut().into_iter().flatten() {
        let phone = device["id"].as_str().and_then(|id| all.get(id)).cloned();
        if let Some(phone) = phone {
            device["build"] = phone.build.into();
            device["seen_at"] = phone.seen_at.into();
            device["board_at"] = phone.board_at.into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn headers(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-ferry-app", value.parse().unwrap());
        h
    }

    #[test]
    fn a_phone_reports_its_build_and_its_board() {
        let dir = tempfile::tempdir().unwrap();
        seen(dir.path(), &headers("abc123/71"), "/api/board");
        seen(dir.path(), &headers("abc123/72"), "/api/approvals");
        for bad in ["abc123", "../x/9", "/9", "abc/x", "a-b/3"] {
            seen(dir.path(), &headers(bad), "/api/board");
        }
        seen(dir.path(), &HeaderMap::new(), "/api/board");
        assert_eq!(read(dir.path()).len(), 1);
        let mut devices = json!([{ "id": "abc123" }, { "id": "other" }]);
        describe(dir.path(), &mut devices);
        assert_eq!(devices[0]["build"], 72);
        assert!(
            devices[0]["board_at"].is_string(),
            "kept from the earlier call"
        );
        assert!(devices[1].get("build").is_none());
    }
}
