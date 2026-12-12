//! One pass over a project's open orders, sorted into what can close and what is left
//! for a person (Josh, 12 Dec 2026: 271 open orders and 75 hand-ins waiting on him).
//!
//! Reading changes nothing. Closing is a separate step, run only with the list the
//! master has seen: `ferry channel triage --close <file>` kills exactly the ids in the
//! file, and only those still in a closing bucket when it runs.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::{Task, TaskState};

/// Orders older than this with nothing finished are old enough to close.
pub const OLD_AFTER_DAYS: i64 = 14;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    /// An older copy of a request routed again (`x` when `x-r` is open), or the same
    /// title as a newer open order in the project.
    Superseded,
    /// Self-improvement work the engine filed for itself, past its fortnight.
    StaleImprovement,
    /// Filed over [`OLD_AFTER_DAYS`] ago and still not finished.
    Old,
    /// A hand-in waiting on review.
    Review,
    /// Live work: leave it.
    Live,
}

impl Bucket {
    /// Whether the master's yes on the list may close orders in this bucket.
    #[must_use]
    pub fn closes(self) -> bool {
        matches!(self, Self::Superseded | Self::StaleImprovement | Self::Old)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub state: String,
    pub holder: Option<String>,
    pub title: String,
    pub age_days: i64,
    pub bucket: Bucket,
    pub reason: String,
}

fn finished(state: &TaskState) -> bool {
    matches!(
        state,
        TaskState::Accepted | TaskState::Done | TaskState::Killed { .. }
    )
}

fn state_name(state: &TaskState) -> (&'static str, Option<String>) {
    match state {
        TaskState::Open => ("open", None),
        TaskState::Offered { to } => ("offered", Some(to.clone())),
        TaskState::Claimed { by } => ("claimed", Some(by.clone())),
        TaskState::Stale { by, .. } => ("stale", Some(by.clone())),
        TaskState::AwaitingReview { by, .. } => ("awaiting_review", Some(by.clone())),
        TaskState::ChangesRequested { .. } => ("changes_requested", None),
        TaskState::Refuted { by, .. } => ("refuted", Some(by.clone())),
        TaskState::Accepted => ("accepted", None),
        TaskState::Done => ("done", None),
        TaskState::Killed { by, .. } => ("killed", Some(by.clone())),
    }
}

fn key(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Sort every unfinished order in `tasks` into a [`Bucket`], oldest first.
#[must_use]
pub fn triage(tasks: &[Task], now: DateTime<Utc>) -> Vec<Item> {
    let open: Vec<(&Task, TaskState)> = tasks
        .iter()
        .map(|task| (task, task.state_at(now)))
        .filter(|(_, state)| !finished(state))
        .collect();
    let ids: std::collections::HashSet<&str> = open
        .iter()
        .map(|(task, _)| task.order.id.as_str())
        .collect();
    // The newest open order for each title: an older one with the same aim is a copy.
    let mut newest: std::collections::HashMap<String, (&Task, DateTime<Utc>)> =
        std::collections::HashMap::new();
    for (task, _) in &open {
        let title = key(&crate::gate::title(task));
        if title.len() < 12 {
            continue; // "ask: something" is too short to call two orders the same
        }
        let entry = newest.entry(title).or_insert((task, task.order.created_at));
        if task.order.created_at > entry.1 {
            *entry = (task, task.order.created_at);
        }
    }
    let old = now - Duration::days(OLD_AFTER_DAYS);
    let mut items: Vec<Item> = open
        .iter()
        .map(|(task, state)| {
            let order = &task.order;
            let title = crate::gate::title(task);
            let (name, holder) = state_name(state);
            let routed = format!("{}-r", order.id);
            let same = newest.get(&key(&title)).map(|(t, _)| t.order.id.as_str());
            let (bucket, reason) = if ids.contains(routed.as_str()) {
                (Bucket::Superseded, format!("routed again as {routed}"))
            } else if let Some(newer) = same.filter(|id| *id != order.id) {
                (Bucket::Superseded, format!("same aim as the newer {newer}"))
            } else if (crate::policy::is_improvement_order(order)
                || order
                    .payload
                    .get("improvement")
                    .is_some_and(|v| !v.is_null()))
                && order.created_at < old
            {
                (
                    Bucket::StaleImprovement,
                    "self-improvement work over two weeks old".to_string(),
                )
            } else if matches!(state, TaskState::AwaitingReview { .. }) {
                if order.created_at < old {
                    (
                        Bucket::Old,
                        "hand-in waiting on review for over two weeks".to_string(),
                    )
                } else {
                    (Bucket::Review, "waiting on review".to_string())
                }
            } else if order.created_at < old {
                (
                    Bucket::Old,
                    format!("{name} for over two weeks with nothing finished"),
                )
            } else {
                (Bucket::Live, "live".to_string())
            };
            Item {
                id: order.id.clone(),
                state: name.to_string(),
                holder,
                title,
                age_days: (now - order.created_at).num_days(),
                bucket,
                reason,
            }
        })
        .collect();
    items.sort_by(|a, b| b.age_days.cmp(&a.age_days).then(a.id.cmp(&b.id)));
    items
}

/// The ids in `approved` that may close now: listed by the master and still in a closing
/// bucket. An order that moved on since the list was made (claimed again, finished,
/// handed in) is left alone.
#[must_use]
pub fn closable<'a>(items: &'a [Item], approved: &[String]) -> Vec<&'a Item> {
    items
        .iter()
        .filter(|item| item.bucket.closes() && approved.contains(&item.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, bucket: Bucket) -> Item {
        Item {
            id: id.to_string(),
            state: "open".to_string(),
            holder: None,
            title: String::new(),
            age_days: 0,
            bucket,
            reason: String::new(),
        }
    }

    #[test]
    fn only_listed_ids_still_in_a_closing_bucket_close() {
        let items = vec![
            item("a", Bucket::Old),
            item("b", Bucket::Review),
            item("c", Bucket::Superseded),
            item("d", Bucket::Live),
        ];
        let approved = ["a", "b", "d", "zz"].map(String::from);
        let ids: Vec<&str> = closable(&items, &approved)
            .iter()
            .map(|i| i.id.as_str())
            .collect();
        assert_eq!(
            ids,
            ["a"],
            "b and d moved out of a closing bucket; c was not listed"
        );
    }

    fn task(id: &str, text: &str, days_old: i64, tags: &[&str]) -> Task {
        Task {
            order: crate::Order {
                id: id.into(),
                project_id: "demo".into(),
                issued_by: "boss".into(),
                assigned_to: None,
                created_at: Utc::now() - Duration::days(days_old),
                payload: serde_json::json!({ "task": text, "tags": tags }),
                requires_review: false,
                requires_approval: false,
                depends_on: Vec::new(),
                signed_by: None,
                signature: None,
                result_contract: None,
                interface: None,
                touches: Vec::new(),
                needs: None,
                allow_overlap: false,
                priority: None,
            },
            claims: Vec::new(),
            results: Vec::new(),
            reviews: Vec::new(),
            recommendations: Vec::new(),
            heartbeats: Vec::new(),
            releases: Vec::new(),
            kills: Vec::new(),
            offers: Vec::new(),
        }
    }

    #[test]
    fn copies_old_work_and_old_self_improvement_close_and_live_work_stays() {
        let tasks = vec![
            task("ask-1", "pick the move date for the studio", 1, &[]),
            task(
                "ask-1-r",
                "pick the move date for the studio, again",
                0,
                &[],
            ),
            task("dup-a", "# Order: fix the stuck notices", 3, &[]),
            task("dup-b", "order fix the stuck notices", 1, &[]),
            task("w46", "Improvement 1 of 4", 20, &["improvement"]),
            task("w50", "Improvement 2 of 4", 2, &["improvement"]),
            task("ancient", "build the dashboard picker again", 30, &[]),
            task("fresh", "build the new relay pairing screen", 1, &[]),
        ];
        let items = triage(&tasks, Utc::now());
        let bucket = |id: &str| items.iter().find(|i| i.id == id).unwrap().bucket;
        assert_eq!(bucket("ask-1"), Bucket::Superseded);
        assert_eq!(bucket("ask-1-r"), Bucket::Live);
        assert_eq!(bucket("dup-a"), Bucket::Superseded);
        assert_eq!(bucket("dup-b"), Bucket::Live);
        assert_eq!(bucket("w46"), Bucket::StaleImprovement);
        assert_eq!(bucket("w50"), Bucket::Live);
        assert_eq!(bucket("ancient"), Bucket::Old);
        assert_eq!(bucket("fresh"), Bucket::Live);
        assert_eq!(items[0].id, "ancient", "oldest first");
    }

    #[test]
    fn titles_match_on_words_not_punctuation() {
        assert_eq!(key("# Order: Fix  the CI!"), key("order fix the ci"));
    }
}
