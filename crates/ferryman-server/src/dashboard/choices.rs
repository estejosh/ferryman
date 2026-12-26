//! The Choices page: everything the fleet wants judged, answered with buttons.
//!
//! An agent hands over a set with `ferry choices add` (see [`ferryman_channel::choices`]);
//! the person hears or sees each item and presses a button, with a written note only when
//! they want one. Each press is saved at once, so leaving half-way loses nothing.

use axum::{Json, extract::Path, extract::State, http::HeaderMap, http::StatusCode};
use ferryman_channel::ProjectRoute;
use ferryman_channel::choices::{self, Answers, Pressed, Set};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{DashboardError, DashboardState, find_project_route, session_identity};

/// The named project and no other: a press must never land in a different project.
fn route_of(state: &DashboardState, project: &str) -> Result<ProjectRoute, DashboardError> {
    if project == state.route.project_id {
        return Ok((*state.route).clone());
    }
    find_project_route(&state.route, project)
        .ok_or((StatusCode::NOT_FOUND, "no such project here".to_string()))
}

fn gone() -> DashboardError {
    (
        StatusCode::NOT_FOUND,
        "that set of choices is not here any more".to_string(),
    )
}

fn refused(error: anyhow::Error) -> DashboardError {
    (StatusCode::BAD_REQUEST, format!("{error:#}"))
}

fn row(project: &str, id: &str, set: &Set, answers: &Answers) -> Value {
    json!({
        "project": project,
        "id": id,
        "title": set.title,
        "question": set.question,
        "asked_by": set.asked_by,
        "asked_at": set.asked_at,
        "total": if set.pick_one { 1 } else { set.items.len() },
        "answered": set.answered(answers),
        "done": set.done(answers),
    })
}

fn whole(project: &str, id: &str, set: &Set, answers: &Answers) -> Value {
    let mut out = row(project, id, set, answers);
    out["pick_one"] = json!(set.pick_one);
    out["reasons"] = json!(set.reasons);
    out["answers"] = json!(answers.answers);
    out["finished_at"] = json!(answers.finished_at);
    out["items"] = set
        .items
        .iter()
        .map(|item| {
            json!({
                "id": item.id,
                "title": item.title,
                "detail": item.detail,
                "buttons": set.buttons_of(item),
                "files": item.files.iter().enumerate().map(|(n, name)| json!({
                    "name": name,
                    "type": choices::media_type(name),
                    "caption": item.captions.get(n),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    out
}

/// GET /api/choices - every set in every project here, unfinished first, newest first.
pub(super) async fn choices_get(State(state): State<DashboardState>) -> Json<Value> {
    let mut routes: Vec<ProjectRoute> = ferryman_channel::ferry::find_root()
        .map(|root| {
            root.projects()
                .iter()
                .filter_map(|entry| entry.route(&root).ok().map(|(route, _)| route))
                .collect()
        })
        .unwrap_or_default();
    if !routes
        .iter()
        .any(|route| route.project_id == state.route.project_id)
    {
        routes.push((*state.route).clone());
    }
    let mut sets: Vec<_> = routes
        .iter()
        .flat_map(|route| {
            choices::list(route)
                .into_iter()
                .map(|(id, set, answers)| (route.project_id.clone(), id, set, answers))
        })
        .collect();
    sets.sort_by_key(|(_, _, set, answers)| (set.done(answers), std::cmp::Reverse(set.asked_at)));
    let waiting = sets.iter().filter(|(_, _, s, a)| !s.done(a)).count();
    Json(json!({
        "waiting": waiting,
        "sets": sets.iter().map(|(p, id, s, a)| row(p, id, s, a)).collect::<Vec<_>>(),
    }))
}

/// GET /api/choices/{project}/{id}
pub(super) async fn choice_get(
    State(state): State<DashboardState>,
    Path((project, id)): Path<(String, String)>,
) -> Result<Json<Value>, DashboardError> {
    let route = route_of(&state, &project)?;
    let (set, answers) = choices::read(&route, &id).ok_or_else(gone)?;
    Ok(Json(whole(&project, &id, &set, &answers)))
}

/// GET /api/choices/{project}/{id}/file/{name} - one clip or picture the set lists.
pub(super) async fn choice_file(
    State(state): State<DashboardState>,
    Path((project, id, name)): Path<(String, String, String)>,
) -> Result<axum::response::Response, DashboardError> {
    use axum::http::header;
    use axum::response::IntoResponse;
    let route = route_of(&state, &project)?;
    let (path, kind) = choices::file(&route, &id, &name).ok_or_else(gone)?;
    let bytes = tokio::fs::read(path).await.map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            "that file has not arrived on this computer yet".to_string(),
        )
    })?;
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            // An SVG opened on its own could run script here; inside <img> it cannot.
            (header::CONTENT_SECURITY_POLICY, "sandbox"),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize)]
pub(super) struct PressBody {
    item: String,
    #[serde(default)]
    answer: String,
    #[serde(default)]
    reasons: Vec<String>,
    #[serde(default)]
    note: String,
}

/// POST /api/choices/{project}/{id}/press - one item's button, reasons and note.
pub(super) async fn choice_press(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    Path((project, id)): Path<(String, String)>,
    Json(body): Json<PressBody>,
) -> Result<Json<Value>, DashboardError> {
    let who = session_identity(&state, &headers)?;
    let route = route_of(&state, &project)?;
    let pressed = Pressed {
        answer: body.answer,
        reasons: body.reasons,
        note: body.note,
        by: who.name().to_string(),
        at: Some(chrono::Utc::now()),
    };
    choices::press(&route, &id, &body.item, pressed).map_err(refused)?;
    let (set, answers) = choices::read(&route, &id).ok_or_else(gone)?;
    Ok(Json(whole(&project, &id, &set, &answers)))
}

#[derive(Deserialize)]
pub(super) struct FinishBody {
    finished: bool,
}

/// POST /api/choices/{project}/{id}/finish - "I'm done" with items left, or open it again.
pub(super) async fn choice_finish(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    Path((project, id)): Path<(String, String)>,
    Json(body): Json<FinishBody>,
) -> Result<Json<Value>, DashboardError> {
    session_identity(&state, &headers)?;
    let route = route_of(&state, &project)?;
    choices::finish(&route, &id, body.finished).map_err(refused)?;
    let (set, answers) = choices::read(&route, &id).ok_or_else(gone)?;
    Ok(Json(whole(&project, &id, &set, &answers)))
}
