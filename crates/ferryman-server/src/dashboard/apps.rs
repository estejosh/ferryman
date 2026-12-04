//! The Apps page: every project's web pages in one place (docs/APP_PROTOCOL.md).
//!
//! A project declares its apps in `ferryman-app.json` at its repo root, and an app with a
//! web server serves the same file at `/.well-known/ferryman-app.json`. Nothing is added
//! silently: found manifests are offered, and the person's one click adds them to
//! `<ferry root>/apps.json`, which is per user and holds nothing specific to any fleet.

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::{Json, extract::State, http::HeaderMap, http::StatusCode};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{DashboardError, DashboardState, session_identity};

pub(super) const MANIFEST: &str = "ferryman-app.json";
const WELL_KNOWN: &str = "/.well-known/ferryman-app.json";
const STATUS_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct App {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default)]
    pub embed: bool,
    #[serde(default)]
    pub walled: bool,
}

#[derive(Deserialize)]
struct Manifest {
    ferryman_app: u32,
    #[serde(default)]
    apps: Vec<App>,
}

#[derive(Default, Serialize, Deserialize)]
struct Added {
    #[serde(default)]
    apps: Vec<App>,
}

/// Parse a manifest and make every address absolute against `base` (the address it was
/// fetched from), dropping apps that are not well formed. A version this build does not
/// know yields nothing rather than a guess.
pub(super) fn parse_manifest(text: &str, base: Option<&Url>) -> Result<Vec<App>, String> {
    let manifest: Manifest =
        serde_json::from_str(text).map_err(|e| format!("not a Ferryman app file: {e}"))?;
    if manifest.ferryman_app != 1 {
        return Err(format!(
            "app file version {} is newer than this Ferryman understands",
            manifest.ferryman_app
        ));
    }
    let mut out = Vec::new();
    for mut app in manifest.apps {
        if !valid_id(&app.id) || app.name.trim().is_empty() {
            continue;
        }
        let Some(url) = absolute(&app.url, base) else {
            continue;
        };
        app.status = match &app.status {
            Some(s) => Some(
                absolute(s, Some(&url))
                    .ok_or("bad status address")?
                    .to_string(),
            ),
            None => None,
        };
        app.url = url.to_string();
        if app.walled {
            app.embed = false;
        }
        out.push(app);
    }
    Ok(out)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// An http(s) address, read against `base` when it is a path.
fn absolute(raw: &str, base: Option<&Url>) -> Option<Url> {
    let url = match Url::parse(raw) {
        Ok(url) => url,
        Err(_) => base?.join(raw).ok()?,
    };
    matches!(url.scheme(), "http" | "https").then_some(url)
}

fn added_path(root: &Path) -> PathBuf {
    root.join("apps.json")
}

fn read_added(root: &Path) -> Added {
    std::fs::read_to_string(added_path(root))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

// ponytail: read-modify-write without a lock; two people clicking Add in the same second
// can lose one. Fine for a per-user file; add fs2 locking if it ever matters.
fn write_added(root: &Path, added: &Added) -> Result<(), DashboardError> {
    let path = added_path(root);
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(added).map_err(|e| internal_text(e.to_string()))?;
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| internal_text(format!("could not save {}: {e}", path.display())))
}

fn internal_text(text: String) -> DashboardError {
    (StatusCode::INTERNAL_SERVER_ERROR, text)
}

fn ferry_root() -> Result<PathBuf, DashboardError> {
    ferryman_channel::ferry::find_root()
        .map(|root| root.path)
        .ok_or((
            StatusCode::NOT_FOUND,
            "No ferry folder on this machine.".to_string(),
        ))
}

/// Apps declared in the repos of every project on this machine.
fn found_in_repos() -> Vec<App> {
    let Some(root) = ferryman_channel::ferry::find_root() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for place in ferryman_channel::fleethome::resolve_all(&root, "") {
        if place.source != "manifest" {
            continue;
        }
        let Some(code) = place.path(ferryman_channel::fleethome::Kind::Code) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(Path::new(code).join(MANIFEST)) else {
            continue;
        };
        if let Ok(apps) = parse_manifest(&text, None) {
            out.extend(apps.into_iter().map(|mut app| {
                app.project.get_or_insert_with(|| place.project.clone());
                app
            }));
        }
    }
    out
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(STATUS_WAIT)
        .build()
        .unwrap_or_default()
}

/// The live line for one app: its status endpoint, or whether its page answers at all.
async fn live(client: &reqwest::Client, app: &App) -> Value {
    let Some(status) = &app.status else {
        return match client.get(&app.url).send().await {
            Ok(_) => json!({ "state": "ok", "summary": "Up." }),
            Err(_) => json!({ "state": "down", "summary": "Not answering." }),
        };
    };
    let reply = match client.get(status).send().await {
        Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
        _ => None,
    };
    let Some(v) = reply else {
        return json!({ "state": "down", "summary": "Not answering." });
    };
    let state = v["state"]
        .as_str()
        .filter(|s| matches!(*s, "ok" | "warn" | "down"))
        .unwrap_or("warn");
    let summary: String = v["summary"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(200)
        .collect();
    json!({ "state": state, "summary": summary, "needs_you": v["needs_you"].as_u64().unwrap_or(0) })
}

/// GET /api/apps — the apps this person added, each with its live line, and the apps
/// found in project repos that are not added yet.
pub(super) async fn apps_get() -> Result<Json<Value>, DashboardError> {
    let root = ferry_root()?;
    let added = read_added(&root).apps;
    let client = client();
    let lines = futures_util::future::join_all(added.iter().map(|app| live(&client, app))).await;
    let rows: Vec<Value> = added
        .iter()
        .zip(lines)
        .map(|(app, line)| json!({ "app": app, "live": line }))
        .collect();
    let found: Vec<App> = found_in_repos()
        .into_iter()
        .filter(|f| !added.iter().any(|a| a.id == f.id))
        .collect();
    Ok(Json(json!({
        "added": rows,
        "found": found,
        "file": added_path(&root).display().to_string(),
    })))
}

#[derive(Deserialize)]
pub(super) struct AddBody {
    /// Add a found app by id.
    #[serde(default)]
    id: Option<String>,
    /// Or an address: its well-known file is read; without one it becomes a plain link.
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

/// POST /api/apps/add — one click: a found app by id, or an address.
pub(super) async fn apps_add(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    Json(body): Json<AddBody>,
) -> Result<Json<Value>, DashboardError> {
    session_identity(&state, &headers)?;
    let root = ferry_root()?;
    let new: Vec<App> = if let Some(id) = body.id {
        let app = found_in_repos().into_iter().find(|a| a.id == id).ok_or((
            StatusCode::NOT_FOUND,
            format!("no project declares an app named {id}"),
        ))?;
        vec![app]
    } else if let Some(address) = body.address {
        let bad = || {
            (
                StatusCode::BAD_REQUEST,
                "give an http:// or https:// address".to_string(),
            )
        };
        let base = absolute(address.trim(), None).ok_or_else(bad)?;
        from_address(&base, body.name.as_deref()).await?
    } else {
        return Err((
            StatusCode::BAD_REQUEST,
            "pick an app or give an address".to_string(),
        ));
    };
    let mut added = read_added(&root);
    for app in &new {
        added.apps.retain(|a| a.id != app.id);
        added.apps.push(app.clone());
    }
    write_added(&root, &added)?;
    Ok(Json(json!({ "added": new })))
}

async fn from_address(base: &Url, name: Option<&str>) -> Result<Vec<App>, DashboardError> {
    let well_known = base
        .join(WELL_KNOWN)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    if let Ok(r) = client().get(well_known).send().await
        && r.status().is_success()
    {
        let text = r.text().await.unwrap_or_default();
        let apps = parse_manifest(&text, Some(base)).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        if apps.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                "its app file lists no usable apps".into(),
            ));
        }
        return Ok(apps);
    }
    let name = name.map(str::trim).filter(|n| !n.is_empty()).ok_or((
        StatusCode::BAD_REQUEST,
        "That address has no Ferryman app file. Give it a name to add it as a plain link."
            .to_string(),
    ))?;
    Ok(vec![App {
        id: slug(name),
        name: name.to_string(),
        url: base.to_string(),
        project: None,
        description: None,
        status: None,
        embed: false,
        walled: false,
    }])
}

fn slug(name: &str) -> String {
    let s: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let s = s
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if s.is_empty() {
        "app".into()
    } else {
        s.chars().take(64).collect()
    }
}

#[derive(Deserialize)]
pub(super) struct RemoveBody {
    id: String,
}

/// POST /api/apps/remove — take an app off the page (its project is untouched).
pub(super) async fn apps_remove(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    Json(body): Json<RemoveBody>,
) -> Result<Json<Value>, DashboardError> {
    session_identity(&state, &headers)?;
    let root = ferry_root()?;
    let mut added = read_added(&root);
    added.apps.retain(|a| a.id != body.id);
    write_added(&root, &added)?;
    Ok(Json(json!({ "removed": body.id })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_resolves_paths_and_drops_bad_apps() {
        let base = Url::parse("http://grouchly:8795/").unwrap();
        let text = r#"{"ferryman_app":1,"apps":[
            {"id":"bird","name":"Birderlands","url":"/admin","status":"/ferryman/status","embed":true,"walled":true},
            {"id":"Bad Id","name":"x","url":"http://a/"},
            {"id":"ftp","name":"x","url":"ftp://a/"}]}"#;
        let apps = parse_manifest(text, Some(&base)).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].url, "http://grouchly:8795/admin");
        assert_eq!(
            apps[0].status.as_deref(),
            Some("http://grouchly:8795/ferryman/status")
        );
        assert!(!apps[0].embed, "walled apps are never embedded");
        // A path with no base (a repo file) is not an address.
        assert!(parse_manifest(text, None).unwrap().is_empty());
        assert!(parse_manifest(r#"{"ferryman_app":2,"apps":[]}"#, None).is_err());
    }

    #[test]
    fn slug_is_a_valid_id() {
        assert_eq!(slug("  My n8n (grouchly) "), "my-n8n-grouchly");
        assert!(valid_id(&slug("!!!")));
    }
}
