//! The Setup page: what a stranger would otherwise do at a terminal (M12). Which folder a
//! project lives in, and "Connect another computer", which turns the iroh lane on with
//! iroh's public relays (the recommended default, docs/IROH_LANE.md) in this machine's
//! `ferry.toml`.

use std::path::PathBuf;

use axum::{Json, extract::State, http::HeaderMap, http::StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{DashboardError, DashboardState, session_identity};

fn view(state: &DashboardState) -> Value {
    let root = ferryman_channel::ferry::find_root();
    json!({
        "project_folder": state.route.workspace,
        "root": root.as_ref().map(|root| root.path.clone()),
        "lane": root.as_ref().and_then(ferryman_ops::rootconfig::iroh_lane),
    })
}

/// GET /api/setup - this project's folder, the ferry root, and how the iroh lane is set.
pub(super) async fn setup_get(State(state): State<DashboardState>) -> Json<Value> {
    Json(view(&state))
}

/// POST /api/setup/connect - turn the iroh lane on with public relays (a relay already
/// chosen is kept). Makes the ferry root where `ferry enable` would, beside the project,
/// when there is none yet.
pub(super) async fn setup_connect(
    State(state): State<DashboardState>,
    headers: HeaderMap,
) -> Result<Json<Value>, DashboardError> {
    session_identity(&state, &headers)?;
    let root = match ferryman_channel::ferry::find_root() {
        Some(root) => root,
        None => {
            let beside = state.route.workspace.parent().ok_or((
                StatusCode::CONFLICT,
                "this project has no parent folder to put the ferry folder in".to_string(),
            ))?;
            ferryman_channel::ferry::Root::create(&beside.join("ferry")).map_err(super::internal)?
        }
    };
    let changed = ferryman_ops::rootconfig::turn_on_iroh(&root)
        .map_err(|e| (StatusCode::CONFLICT, format!("{e:#}")))?;
    let mut out = view(&state);
    out["changed"] = json!(changed);
    Ok(Json(out))
}

#[derive(Deserialize)]
pub(super) struct FolderBody {
    folder: String,
}

/// POST /api/setup/folder - put another folder on Ferryman: `ferry enable` there, with the
/// address this project already registered. The folder is made if it is not there.
pub(super) async fn setup_folder(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    Json(body): Json<FolderBody>,
) -> Result<Json<Value>, DashboardError> {
    session_identity(&state, &headers)?;
    let folder = PathBuf::from(body.folder.trim().trim_matches('"'));
    if !folder.is_absolute() {
        return Err((
            StatusCode::BAD_REQUEST,
            "give the whole path of the folder, starting from the drive or /".to_string(),
        ));
    }
    std::fs::create_dir_all(&folder).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!("could not make {}: {e}", folder.display()),
        )
    })?;
    let email = ferryman_channel::licensing::read_devices(&state.route)
        .ok()
        .and_then(|devices| {
            ferryman_channel::licensing::registered_emails(&devices)
                .into_iter()
                .next()
        });
    let exe = std::env::current_exe().map_err(|e| super::internal(e.into()))?;
    let mut command = ferryman_channel::proc::command(exe);
    command
        .arg("enable")
        .arg("--workspace")
        .arg(&folder)
        .arg("--json");
    if let Some(email) = email {
        command.arg("--email").arg(email);
    }
    let output = tokio::task::spawn_blocking(move || command.output())
        .await
        .map_err(|e| super::internal(e.into()))?
        .map_err(|e| super::internal(e.into()))?;
    if !output.status.success() {
        return Err((
            StatusCode::CONFLICT,
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(Json(json!({ "folder": folder, "enabled": true })))
}
