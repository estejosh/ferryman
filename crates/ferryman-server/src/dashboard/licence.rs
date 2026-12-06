//! The Licence page: what this machine is licensed for, and the Activate form.
//!
//! A buyer pastes (or picks) the licence file the seller sent. It is checked offline
//! against the licensor key compiled into this build and stored machine-wide; nothing
//! is sent anywhere. See docs/BUYING.md.

use axum::{Json, extract::State, http::HeaderMap, http::StatusCode};
use ferryman_channel::entitlement;
use serde::Deserialize;
use serde_json::Value;

use super::{DashboardError, DashboardState, session_identity, session_token};

/// GET /api/licence: the plan, what it allows, this machine's licence ID, and the counts.
pub(super) async fn licence_get(
    State(state): State<DashboardState>,
    headers: HeaderMap,
) -> Result<Json<Value>, DashboardError> {
    state
        .sessions
        .resolve(session_token(&headers))
        .ok_or((StatusCode::UNAUTHORIZED, "sign in first".to_string()))?;
    let standing = entitlement::standing();
    let mut out = entitlement::summary(&standing, chrono::Utc::now());
    out["licence_id"] = entitlement::machine_subject().into();
    out["warning"] = standing
        .entitlement()
        .and_then(entitlement::issued_elsewhere)
        .into();
    out["may_activate"] = (!state.read_only).into();
    let route = state.route_for(None);
    if let Ok(devices) = ferryman_channel::licensing::read_devices(&route) {
        let counted = ferryman_channel::licensing::count(&devices);
        out["counted"] = serde_json::json!({
            "seats": counted.seats,
            "computers": counted.computers,
            "mobile_devices": counted.mobile_devices,
            "over": counted.exceeded_under(&standing),
        });
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
pub(super) struct ActivateBody {
    licence: String,
}

/// POST /api/licence/activate: check the pasted licence and install it on this machine.
pub(super) async fn licence_activate(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    Json(body): Json<ActivateBody>,
) -> Result<Json<Value>, DashboardError> {
    session_identity(&state, &headers)?;
    let installed = entitlement::install_text(&body.licence)
        .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    Ok(Json(serde_json::json!({
        "describe": entitlement::standing().describe(),
        "warning": entitlement::issued_elsewhere(&installed),
    })))
}
