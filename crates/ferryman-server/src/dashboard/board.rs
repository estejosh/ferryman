//! The Board page: every project's roadmap milestones as cards, in Josh's order.
//!
//! The nightly roadmap scorer writes `<ferry root>/logs/board.json` (cards, each with an AI
//! column and an AI suggested rank). Josh's own order, made by dragging on the PC or the
//! phone, is kept in `<ferry root>/state/board-order.json` so every screen shows the same
//! board. His order is the priority signal: `/api/board/priorities` turns it into one rank
//! per project (also written to `state/board-priorities.json` for tools without a session).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use axum::{Json, extract::State, http::HeaderMap, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{DashboardError, DashboardState, session_identity};

/// Columns, left to right (Josh, 14 Dec).
pub(super) const COLS: [&str; 5] = ["Waiting on you", "Doing", "Next", "Ideas", "Done"];
/// The columns whose order says what matters now.
const ACTIVE: [&str; 3] = ["Waiting on you", "Doing", "Next"];
const MAX_CARDS: usize = 5000;
const MAX_ID: usize = 300;

type Order = BTreeMap<String, Vec<String>>;

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    columns: Order,
    #[serde(default)]
    saved_at: Option<String>,
    #[serde(default)]
    saved_by: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct OrderBody {
    columns: Order,
}

fn root() -> Result<PathBuf, DashboardError> {
    ferryman_channel::ferry::find_root().map(|r| r.path).ok_or((
        StatusCode::NOT_FOUND,
        "No ferry folder on this machine.".into(),
    ))
}

fn read_json<T: for<'a> Deserialize<'a> + Default>(path: &Path) -> T {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

// ponytail: last write wins with no lock; one person drags, so two saves racing is rare
// and the loser is one drag. Add a version check if several people ever rank one board.
fn write_json(path: &Path, value: &impl Serialize) -> Result<(), DashboardError> {
    let fail = |e: std::io::Error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not save {}: {e}", path.display()),
        )
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(fail)
}

fn str_of<'a>(card: &'a Value, key: &str) -> &'a str {
    card.get(key).and_then(Value::as_str).unwrap_or("")
}

fn ai_rank(card: &Value) -> u64 {
    card.get("suggested_rank")
        .and_then(Value::as_u64)
        .unwrap_or(u64::MAX)
}

/// Josh's saved order laid over tonight's cards.
///
/// - A card he placed stays in his column and position.
/// - A card whose milestone is now finished moves to the top of Done, wherever he had it.
/// - A new card enters its AI column at its AI rank.
/// - A saved id with no card any more is dropped.
pub(super) fn merge(cards: &[Value], saved: &Order) -> Order {
    let by_id: HashMap<&str, &Value> = cards.iter().map(|c| (str_of(c, "id"), c)).collect();
    let mut out: Order = COLS.iter().map(|c| (c.to_string(), Vec::new())).collect();
    let mut placed = HashSet::new();
    let mut finished = Vec::new();
    for col in COLS {
        for id in saved.get(col).into_iter().flatten() {
            let Some(card) = by_id.get(id.as_str()) else {
                continue;
            };
            if !placed.insert(id.clone()) {
                continue;
            }
            if str_of(card, "column") == "Done" && col != "Done" {
                finished.push(id.clone());
            } else {
                out.get_mut(col).unwrap().push(id.clone());
            }
        }
    }
    out.get_mut("Done").unwrap().splice(0..0, finished);
    let mut new: Vec<&Value> = cards
        .iter()
        .filter(|c| !placed.contains(str_of(c, "id")))
        .collect();
    new.sort_by_key(|c| ai_rank(c));
    for card in new {
        let col = str_of(card, "column");
        let Some(list) = out.get_mut(if COLS.contains(&col) { col } else { "Ideas" }) else {
            continue;
        };
        let at = usize::try_from(ai_rank(card).saturating_sub(1)).unwrap_or(usize::MAX);
        list.insert(at.min(list.len()), str_of(card, "id").to_string());
    }
    out
}

/// One rank per project: the best place any of its cards holds in Waiting on you, then
/// Doing, then Next, read as one list (1 = most important). Projects with nothing there
/// are left out.
pub(super) fn priorities(order: &Order, cards: &[Value]) -> Vec<(String, usize)> {
    let project: HashMap<&str, &str> = cards
        .iter()
        .map(|c| (str_of(c, "id"), str_of(c, "project")))
        .collect();
    let mut best: Vec<(String, usize)> = Vec::new();
    let ids = ACTIVE
        .iter()
        .flat_map(|c| order.get(*c).into_iter().flatten());
    for (i, id) in ids.enumerate() {
        let Some(p) = project.get(id.as_str()).filter(|p| !p.is_empty()) else {
            continue;
        };
        if !best.iter().any(|(q, _)| q == p) {
            best.push((p.to_string(), i + 1));
        }
    }
    best
}

/// A law (walled) card carries its title and place only: never client material.
fn shown(card: &Value) -> Value {
    if card.get("walled").and_then(Value::as_bool) != Some(true) {
        return card.clone();
    }
    let keep = [
        "id",
        "project",
        "project_short",
        "color",
        "kind",
        "topic",
        "title",
        "walled",
        "suggested_rank",
        "column",
    ];
    Value::Object(
        keep.iter()
            .filter_map(|k| card.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    )
}

fn load(root: &Path) -> (Value, Vec<Value>, Saved) {
    let board: Value =
        read_json::<Option<Value>>(&root.join("logs").join("board.json")).unwrap_or(Value::Null);
    let cards = board
        .get("cards")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let saved: Saved = read_json(&root.join("state").join("board-order.json"));
    (board, cards, saved)
}

fn view(board: &Value, cards: &[Value], saved: &Saved) -> Value {
    let order = merge(cards, &saved.columns);
    let by_id: HashMap<&str, &Value> = cards.iter().map(|c| (str_of(c, "id"), c)).collect();
    let mut out = Vec::new();
    for col in COLS {
        for (i, id) in order[col].iter().enumerate() {
            let mut card = shown(by_id[id.as_str()]);
            card["ai_column"] = card["column"].clone();
            card["column"] = json!(col);
            card["rank"] = json!(i + 1);
            out.push(card);
        }
    }
    json!({
        "generated": board.get("generated"),
        "columns": COLS,
        "cards": out,
        "saved_at": saved.saved_at,
        "missing": if cards.is_empty() { Some("The nightly roadmap check has not written the board yet.") } else { None },
    })
}

/// GET /api/board
pub(super) async fn board_get() -> Result<Json<Value>, DashboardError> {
    let root = root()?;
    let (board, cards, saved) = load(&root);
    Ok(Json(view(&board, &cards, &saved)))
}

/// PUT /api/board/order: Josh's whole order, column by column.
pub(super) async fn board_order_put(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    Json(body): Json<OrderBody>,
) -> Result<Json<Value>, DashboardError> {
    let who = session_identity(&state, &headers)?;
    let bad = |m: &str| (StatusCode::BAD_REQUEST, m.to_string());
    let mut total = 0;
    for (col, ids) in &body.columns {
        if !COLS.contains(&col.as_str()) {
            return Err(bad(&format!("there is no column called {col}")));
        }
        total += ids.len();
        if ids.iter().any(|id| id.is_empty() || id.len() > MAX_ID) {
            return Err(bad("a card id is empty or too long"));
        }
    }
    if total > MAX_CARDS {
        return Err(bad("too many cards"));
    }
    let root = root()?;
    let saved = Saved {
        columns: body.columns,
        saved_at: Some(chrono::Utc::now().to_rfc3339()),
        saved_by: Some(who.name().to_string()),
    };
    write_json(&root.join("state").join("board-order.json"), &saved)?;
    let (board, cards, saved) = load(&root);
    let prio = priorities(&merge(&cards, &saved.columns), &cards);
    write_json(
        &root.join("state").join("board-priorities.json"),
        &priorities_json(&prio, &saved),
    )?;
    Ok(Json(view(&board, &cards, &saved)))
}

fn priorities_json(prio: &[(String, usize)], saved: &Saved) -> Value {
    json!({
        "saved_at": saved.saved_at,
        "about": "Josh's board order: rank 1 matters most. Best place of each project's cards in Waiting on you, Doing, Next.",
        "projects": prio.iter().map(|(p, r)| json!({ "project": p, "rank": r })).collect::<Vec<_>>(),
    })
}

/// GET /api/board/priorities: one rank per project, from Josh's order.
pub(super) async fn board_priorities() -> Result<Json<Value>, DashboardError> {
    let root = root()?;
    let (_, cards, saved) = load(&root);
    let prio = priorities(&merge(&cards, &saved.columns), &cards);
    Ok(Json(priorities_json(&prio, &saved)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: &str, project: &str, column: &str, rank: u64) -> Value {
        json!({ "id": id, "project": project, "column": column, "suggested_rank": rank, "title": id })
    }

    fn order(pairs: &[(&str, &[&str])]) -> Order {
        pairs
            .iter()
            .map(|(c, ids)| (c.to_string(), ids.iter().map(|s| s.to_string()).collect()))
            .collect()
    }

    #[test]
    fn nothing_saved_is_the_ai_order() {
        let cards = vec![
            card("b", "B", "Doing", 2),
            card("a", "A", "Doing", 1),
            card("i", "A", "Ideas", 1),
        ];
        let o = merge(&cards, &Order::new());
        assert_eq!(o["Doing"], ["a", "b"]);
        assert_eq!(o["Ideas"], ["i"]);
        assert!(o["Waiting on you"].is_empty());
    }

    #[test]
    fn josh_keeps_his_order_new_cards_enter_by_ai_rank_finished_go_to_done() {
        let cards = vec![
            card("a", "A", "Doing", 1),
            card("b", "B", "Doing", 2),
            card("c", "C", "Doing", 3),
            card("new", "N", "Doing", 1),
            card("fin", "F", "Done", 1),
            card("old", "O", "Done", 2),
        ];
        let saved = order(&[
            ("Next", &["c"]),
            ("Doing", &["b", "a", "gone", "fin"]),
            ("Done", &["old"]),
        ]);
        let o = merge(&cards, &saved);
        // c stays where Josh dragged it; his b-before-a holds; the new card enters at AI #1.
        assert_eq!(o["Next"], ["c"]);
        assert_eq!(o["Doing"], ["new", "b", "a"]);
        // A finished milestone leaves Doing for the top of Done; an unknown id is dropped.
        assert_eq!(o["Done"], ["fin", "old"]);
    }

    #[test]
    fn a_card_listed_twice_is_placed_once() {
        let cards = vec![card("a", "A", "Doing", 1)];
        let o = merge(
            &cards,
            &order(&[("Waiting on you", &["a"]), ("Doing", &["a"])]),
        );
        assert_eq!(o["Waiting on you"], ["a"]);
        assert!(o["Doing"].is_empty());
    }

    #[test]
    fn project_rank_is_its_best_card_across_waiting_doing_next() {
        let cards = vec![
            card("w", "W", "Waiting on you", 1),
            card("d1", "D", "Doing", 1),
            card("d2", "W", "Doing", 2),
            card("n", "N", "Next", 1),
            card("i", "I", "Ideas", 1),
        ];
        let o = merge(&cards, &Order::new());
        assert_eq!(
            priorities(&o, &cards),
            vec![
                ("W".to_string(), 1),
                ("D".to_string(), 2),
                ("N".to_string(), 4)
            ]
        );
    }

    #[test]
    fn a_law_card_shows_its_title_only() {
        let c = json!({ "id": "x|wall", "project": "law-x", "title": "law-x", "walled": true,
            "column": "Doing", "suggested_rank": 1, "steps": [{"t": "client"}], "goal": "secret" });
        let s = shown(&c);
        assert!(s.get("steps").is_none() && s.get("goal").is_none());
        assert_eq!(s["title"], "law-x");
    }

    #[test]
    fn the_view_reports_josh_column_and_rank() {
        let cards = vec![card("a", "A", "Doing", 1), card("b", "B", "Doing", 2)];
        let saved = Saved {
            columns: order(&[("Next", &["b"])]),
            ..Default::default()
        };
        let v = view(&json!({ "generated": "g" }), &cards, &saved);
        let b = v["cards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "b")
            .unwrap();
        assert_eq!(
            (
                b["column"].as_str(),
                b["ai_column"].as_str(),
                b["rank"].as_u64()
            ),
            (Some("Next"), Some("Doing"), Some(1))
        );
    }
}
