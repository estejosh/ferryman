//! Leftover allowance: how much of each subscription's weekly allowance is unused before
//! it resets, and the button that spends the rest on real work.
//!
//! The reading is `<ferry root>/logs/allowance.json`, written by
//! `<ferry root>/tools/allowance/allowance.py` (`check`, `burn`, `auto`). This module only
//! reads that file and starts the script hidden; it never decides anything itself.

use std::path::{Path, PathBuf};

use axum::{Json, extract::State, http::HeaderMap, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{DashboardError, DashboardState, session_identity};

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct Reading {
    #[serde(default)]
    pub updated: Option<String>,
    #[serde(default)]
    pub allowances: Vec<Allowance>,
    #[serde(default)]
    pub burner: Option<Burner>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct Allowance {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub used_pct: Option<f64>,
    #[serde(default)]
    pub resets_at: Option<String>,
    #[serde(default)]
    pub hours_left: Option<f64>,
    #[serde(default)]
    pub unused_at_reset_pct: Option<f64>,
    #[serde(default)]
    pub burn_window: Option<Value>,
    /// ok, gap or error.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct Burner {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub pid: Option<u64>,
    #[serde(default)]
    pub started: Option<String>,
    #[serde(default)]
    pub stopped: Option<String>,
    #[serde(default)]
    pub jobs: Vec<Job>,
    #[serde(default)]
    pub report: Option<Value>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct Job {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
}

pub(super) fn parse(text: &str) -> Result<Reading, String> {
    serde_json::from_str(text).map_err(|e| format!("the allowance reading is unreadable: {e}"))
}

fn root() -> Result<PathBuf, DashboardError> {
    ferryman_channel::ferry::find_root()
        .map(|root| root.path)
        .ok_or((
            StatusCode::NOT_FOUND,
            "No ferry folder on this machine.".to_string(),
        ))
}

/// The reading, or `None` when the script has not written one yet.
fn read(root: &Path) -> Result<Option<Reading>, DashboardError> {
    match std::fs::read_to_string(root.join("logs").join("allowance.json")) {
        Ok(text) => parse(&text)
            .map(Some)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

/// Start `allowance.py <action>` hidden; it writes the reading when done.
fn spawn(root: &Path, action: &str) -> Result<std::process::Child, DashboardError> {
    let script = root.join("tools").join("allowance").join("allowance.py");
    if !script.is_file() {
        return Err((
            StatusCode::NOT_FOUND,
            "The allowance tool is not installed on this machine yet.".to_string(),
        ));
    }
    let python = if cfg!(windows) { "pythonw" } else { "python3" };
    ferryman_channel::proc::command(python)
        .arg(&script)
        .arg(action)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not start the allowance tool: {e}"),
            )
        })
}

/// Start it and do not wait; reap it when it ends, so a long burn leaves no zombie.
fn run(root: &Path, action: &str) -> Result<Json<Value>, DashboardError> {
    let mut child = spawn(root, action)?;
    std::thread::spawn(move || child.wait());
    Ok(Json(json!({ "started": true, "action": action })))
}

/// GET /api/allowance - the latest reading, or `null` when there is none yet.
pub(super) async fn allowance_get(
    State(_state): State<DashboardState>,
) -> Result<Json<Option<Reading>>, DashboardError> {
    Ok(Json(read(&root()?)?))
}

/// POST /api/allowance/check - take a fresh reading.
pub(super) async fn allowance_check(
    State(state): State<DashboardState>,
    headers: HeaderMap,
) -> Result<Json<Value>, DashboardError> {
    session_identity(&state, &headers)?;
    run(&root()?, "check")
}

/// POST /api/allowance/burn - "Use the rest now".
pub(super) async fn allowance_burn(
    State(state): State<DashboardState>,
    headers: HeaderMap,
) -> Result<Json<Value>, DashboardError> {
    session_identity(&state, &headers)?;
    run(&root()?, "burn")
}

/// How long `auto` may take before we answer anyway (n8n waits 120 s).
const AUTO_WAIT: std::time::Duration = std::time::Duration::from_secs(100);

/// POST /api/allowance/auto - n8n's hourly call (an ssh forced command curling loopback);
/// the script decides whether to burn. Public in the session layer, because `auto` only
/// burns when its rule says so. A browser always sends `Origin` on a cross-site POST and
/// curl does not, so a request with an `Origin` still needs a session: no web page can
/// fire it.
pub(super) async fn allowance_auto(
    State(state): State<DashboardState>,
    headers: HeaderMap,
) -> Result<Json<Value>, DashboardError> {
    if headers.contains_key(axum::http::header::ORIGIN) {
        session_identity(&state, &headers)?;
    }
    let root = root()?;
    let running = |root: &Path| {
        read(root)
            .ok()
            .flatten()
            .and_then(|r| r.burner)
            .is_some_and(|b| b.running)
    };
    let before = running(&root);
    let mut child = spawn(&root, "auto")?;
    let finished = tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + AUTO_WAIT;
        while std::time::Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        std::thread::spawn(move || child.wait());
        false
    })
    .await
    .unwrap_or(false);
    let after = read(&root).ok().flatten();
    Ok(Json(auto_answer(before, finished, after.as_ref())))
}

/// What n8n gets back: `started` is true only when this call set the burner going, and
/// `message` is one plain line for Josh.
fn auto_answer(was_running: bool, finished: bool, after: Option<&Reading>) -> Value {
    let burner = after.and_then(|r| r.burner.as_ref());
    let now_running = burner.is_some_and(|b| b.running);
    let started = !was_running && now_running;
    let message = if started {
        let jobs = burner.map_or(0, |b| b.jobs.len());
        format!("Started using the leftover AI allowance before it resets ({jobs} jobs).")
    } else if was_running {
        "Already using the leftover AI allowance.".to_string()
    } else if !finished {
        "Still checking the allowance; nothing started yet.".to_string()
    } else {
        "Nothing to use right now.".to_string()
    };
    json!({ "started": started, "message": message })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_contract_and_tolerates_gaps() {
        let reading = parse(
            r#"{"updated":"2026-12-06T18:00:00Z","allowances":[
                {"id":"claude-max","name":"Claude Max","used_pct":61.5,"resets_at":"2026-12-07T10:59:00Z",
                 "hours_left":17,"unused_at_reset_pct":20,"burn_window":true,"status":"ok","note":""},
                {"id":"codex","name":"Codex","used_pct":null,"status":"gap","note":"no reading from Codex"}],
              "burner":{"running":true,"pid":42,"started":"2026-12-06T18:01:00Z","stopped":null,
                "jobs":[{"name":"card","engine":"claude","state":"running","branch":"burn1206-x"}],"report":null},
              "extra":"ignored"}"#,
        )
        .unwrap();
        assert_eq!(reading.allowances.len(), 2);
        assert_eq!(reading.allowances[0].used_pct, Some(61.5));
        assert_eq!(reading.allowances[0].hours_left, Some(17.0));
        assert_eq!(reading.allowances[1].status.as_deref(), Some("gap"));
        assert_eq!(reading.allowances[1].used_pct, None);
        let burner = reading.burner.as_ref().unwrap();
        assert!(burner.running);
        assert_eq!(burner.jobs[0].branch.as_deref(), Some("burn1206-x"));
        // Round-trips into what the page and the phone read.
        let out = serde_json::to_value(&reading).unwrap();
        assert_eq!(out["allowances"][0]["name"], "Claude Max");
        assert!(parse("not json").is_err());
        assert_eq!(parse("{}").unwrap(), Reading::default());
    }

    #[test]
    fn missing_file_is_no_reading() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()).unwrap(), None);
        std::fs::create_dir(dir.path().join("logs")).unwrap();
        std::fs::write(
            dir.path().join("logs/allowance.json"),
            r#"{"allowances":[]}"#,
        )
        .unwrap();
        assert_eq!(read(dir.path()).unwrap(), Some(Reading::default()));
    }

    #[test]
    fn auto_answer_says_started_only_when_this_call_started_it() {
        let on =
            parse(r#"{"burner":{"running":true,"jobs":[{"name":"a"},{"name":"b"}]}}"#).unwrap();
        let off = parse(r#"{"burner":{"running":false}}"#).unwrap();
        let a = auto_answer(false, true, Some(&on));
        assert_eq!(a["started"], true);
        assert!(a["message"].as_str().unwrap().contains("2 jobs"));
        assert_eq!(auto_answer(true, true, Some(&on))["started"], false);
        assert_eq!(auto_answer(false, true, Some(&off))["started"], false);
        assert_eq!(auto_answer(false, false, None)["started"], false);
    }

    #[test]
    fn page_has_the_card() {
        let page = include_str!("../dashboard.html");
        assert!(page.contains("Leftover allowance"));
        assert!(page.contains("data-allowance=\"burn\""));
        assert!(page.contains("No reading yet"));
    }
}
