//! Charon's switch and limits, as plain files in the ferry root so any surface (the
//! Telegram bridge, the dashboard, a shell) drives them the same way:
//!
//! - `fleet/charon/stop` exists: Charon makes no wakes. Remove it to start again.
//! - `fleet/charon/limits.json` overrides the limits in `fleet/names.toml`.
//! - `GET http://127.0.0.1:9471/status` on grouchly reports spend; [`Status`] reads it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

/// Where Charon's status is served (on its own machine only).
pub const STATUS_URL: &str = "http://127.0.0.1:9471/status";
/// The two limits a button can raise, and by how much.
pub const RAISE_DAY_USD: f64 = 1.0;
pub const RAISE_MONTH_USD: f64 = 10.0;

fn dir(root: &Path) -> PathBuf {
    root.join("fleet").join("charon")
}

#[must_use]
pub fn is_stopped(root: &Path) -> bool {
    dir(root).join("stop").exists()
}

/// Stop or start Charon. Returns whether anything changed.
///
/// # Errors
/// The folder or flag could not be written or removed.
pub fn set_stopped(root: &Path, stop: bool) -> Result<bool> {
    let flag = dir(root).join("stop");
    if stop == flag.exists() {
        return Ok(false);
    }
    if stop {
        std::fs::create_dir_all(dir(root))?;
        std::fs::write(&flag, "stopped from a button\n")?;
    } else {
        std::fs::remove_file(&flag)?;
    }
    Ok(true)
}

/// A limit in force: the override if there is one, else `names.toml`'s.
#[must_use]
pub fn limit(root: &Path, key: &str) -> Option<f64> {
    let overridden = std::fs::read(dir(root).join("limits.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|v| v[key].as_f64());
    overridden.or_else(|| {
        let text = std::fs::read_to_string(root.join("fleet").join("names.toml")).ok()?;
        let table: toml::Table = text.parse().ok()?;
        table
            .get("agent")?
            .as_array()?
            .iter()
            .find(|a| a.get("alias").and_then(toml::Value::as_str) == Some("Charon"))?
            .get("limits")?
            .get(key)?
            .as_float()
    })
}

/// Raise one limit (`per_day_usd` or `per_month_usd`) by `by` dollars, keeping the rest
/// of `limits.json`. Returns the new value.
///
/// # Errors
/// There is no limit to raise, or the file could not be written.
pub fn raise(root: &Path, key: &str, by: f64) -> Result<f64> {
    let now = limit(root, key).with_context(|| format!("Charon has no {key} to raise"))?;
    let path = dir(root).join("limits.json");
    let mut file: Map<String, Value> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let new = ((now + by) * 100.0).round() / 100.0;
    file.insert(key.to_string(), json!(new));
    std::fs::create_dir_all(dir(root))?;
    std::fs::write(&path, serde_json::to_vec_pretty(&file)?)?;
    Ok(new)
}

fn money(v: Option<f64>) -> String {
    v.map_or_else(|| "?".to_string(), |v| format!("${v:.2}"))
}

/// The card both surfaces show: the numbers (from `status`, if Charon answered) against
/// the limits in force, the switch, and the last wake.
#[must_use]
pub fn summary(root: &Path, status: Option<&Value>) -> Vec<String> {
    // ponytail: field names follow the /status the order describes; unknown ones show "?".
    let n = |path: &[&str]| {
        let mut v = status?;
        for key in path {
            v = v.get(key)?;
        }
        v.as_f64()
    };
    let today = n(&["today_usd"]).or_else(|| n(&["today", "usd"]));
    let month = n(&["month_usd"]).or_else(|| n(&["month", "usd"]));
    let mut lines = vec![
        format!(
            "Charon is {}.",
            if is_stopped(root) {
                "STOPPED"
            } else {
                "running"
            }
        ),
        format!(
            "Today: {} of {}",
            money(today),
            money(limit(root, "per_day_usd"))
        ),
        format!(
            "This month: {} of {}",
            money(month),
            money(limit(root, "per_month_usd"))
        ),
    ];
    match status {
        None => lines.push("No status: Charon answers only on grouchly.".to_string()),
        Some(s) => {
            let last = s["last_wake"]
                .as_str()
                .map_or_else(|| s["last_wake"].to_string(), str::to_string);
            lines.push(format!("Last wake: {last}"));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("fleet")).unwrap();
        std::fs::write(
            dir.path().join("fleet/names.toml"),
            "[[agent]]\nalias = \"Charon\"\n[agent.limits]\nper_day_usd = 2.0\nper_month_usd = 50.0\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn stop_and_start_are_a_file() {
        let r = root();
        assert!(!is_stopped(r.path()));
        assert!(set_stopped(r.path(), true).unwrap());
        assert!(!set_stopped(r.path(), true).unwrap());
        assert!(is_stopped(r.path()));
        assert!(set_stopped(r.path(), false).unwrap());
        assert!(!is_stopped(r.path()));
    }

    #[test]
    fn raising_stacks_on_the_override_and_keeps_other_keys() {
        let r = root();
        assert_eq!(raise(r.path(), "per_day_usd", RAISE_DAY_USD).unwrap(), 3.0);
        assert_eq!(raise(r.path(), "per_day_usd", RAISE_DAY_USD).unwrap(), 4.0);
        assert_eq!(
            raise(r.path(), "per_month_usd", RAISE_MONTH_USD).unwrap(),
            60.0
        );
        assert_eq!(limit(r.path(), "per_day_usd"), Some(4.0));
        assert!(raise(r.path(), "per_year_usd", 1.0).is_err());
    }

    #[test]
    fn summary_shows_numbers_against_limits() {
        let r = root();
        let s = json!({"today_usd": 0.5, "month_usd": 7.25, "last_wake": "10:00"});
        let text = summary(r.path(), Some(&s)).join("\n");
        assert!(text.contains("Today: $0.50 of $2.00"), "{text}");
        assert!(text.contains("This month: $7.25 of $50.00"), "{text}");
        assert!(summary(r.path(), None).join("\n").contains("No status"));
    }
}
