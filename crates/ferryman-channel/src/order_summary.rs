//! Folding old finished orders into a short per-project summary.
//!
//! A project that has been running a long time accumulates thousands of finished
//! orders. A listing that shows every one in full never gets shorter. This splits a
//! project's tasks into the ones a listing should still show in full - every open one,
//! plus any finished one recent enough to matter - and the rest, which collapse to one
//! compact entry per order (title, outcome, reference) instead of a full row.
//!
//! Nothing here touches a file: the order and its claims, results and reviews stay on
//! disk exactly as written. This only changes what a listing shows for ones old enough
//! to fold.

use chrono::{DateTime, Duration, Utc};

use crate::{ProjectRoute, Task, TaskState};

/// Days after which a finished order is folded, when the master set none.
pub const DEFAULT_FOLD_AFTER_DAYS: u32 = 14;

/// The cutoff this project uses: the master's signed policy, or the default.
#[must_use]
pub fn cutoff_days(route: &ProjectRoute) -> u32 {
    let (policy, _) = crate::policy::effective(&route.communications, &route.project_id);
    policy
        .files
        .fold_orders_after_days
        .unwrap_or(DEFAULT_FOLD_AFTER_DAYS)
}

/// When a task reached a terminal state, for folding - not when it was created, and not
/// when anyone last touched it, so an old task cannot look fresh just because something
/// unrelated about the order was signed recently.
#[must_use]
pub fn finished_at(task: &Task) -> Option<DateTime<Utc>> {
    match task.state() {
        TaskState::Killed { at, .. } => Some(at),
        TaskState::Accepted | TaskState::Done => {
            let revision = task.latest_revision();
            task.reviews
                .iter()
                .find(|r| Some(r.revision) == revision)
                .map(|r| r.reviewed_at)
                .or_else(|| {
                    task.results
                        .iter()
                        .filter(|r| Some(r.revision) == revision)
                        .map(|r| r.submitted_at)
                        .max()
                })
        }
        _ => None,
    }
}

/// Splits `tasks` into the ones a listing still shows in full and the ones old enough
/// to fold. An open, claimed, stale, awaiting-review or changes-requested task is never
/// in the second list, whatever `cutoff_days` is: only a terminal state has a
/// `finished_at` for this to compare against.
#[must_use]
pub fn fold(tasks: &[Task], now: DateTime<Utc>, cutoff_days: u32) -> (Vec<&Task>, Vec<&Task>) {
    let cutoff = now - Duration::days(i64::from(cutoff_days));
    let mut kept = Vec::new();
    let mut folded = Vec::new();
    for task in tasks {
        match finished_at(task) {
            Some(at) if at < cutoff => folded.push(task),
            _ => kept.push(task),
        }
    }
    (kept, folded)
}

/// The short label for a folded order's outcome. Only ever called on a task that
/// `fold()` put in its second list, so a terminal state is expected; anything else
/// says so rather than guessing.
#[must_use]
pub fn outcome(task: &Task) -> &'static str {
    match task.state() {
        TaskState::Accepted => "accepted",
        TaskState::Done => "done",
        TaskState::Killed { .. } => "killed",
        _ => "unresolved",
    }
}

/// The commit sha or hand-in id behind a folded order's outcome, from the result at its
/// latest revision - `None` for a killed order, which never has one.
#[must_use]
pub fn reference(task: &Task) -> Option<String> {
    let revision = task.latest_revision();
    task.results
        .iter()
        .filter(|r| Some(r.revision) == revision)
        .find_map(|r| r.payload.get("ref").and_then(serde_json::Value::as_str))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Order, Review, TaskResult};
    use serde_json::json;

    fn order(id: &str) -> Order {
        Order {
            id: id.into(),
            project_id: "demo".into(),
            issued_by: "wisp".into(),
            assigned_to: Some("ichabod".into()),
            created_at: Utc::now(),
            payload: json!({"task": "write the report"}),
            requires_review: true,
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
        }
    }

    fn bare(order: Order) -> Task {
        Task {
            order,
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

    fn accepted(id: &str, reviewed_at: DateTime<Utc>) -> Task {
        let mut task = bare(order(id));
        task.results.push(TaskResult {
            order_id: id.into(),
            agent: "ichabod".into(),
            revision: 1,
            submitted_at: reviewed_at - Duration::hours(1),
            payload: json!({"ref": "deadbeef"}),
            signed_by: None,
            signature: None,
        });
        task.reviews.push(Review {
            order_id: id.into(),
            revision: 1,
            reviewer: "charon".into(),
            reviewed_at,
            accepted: true,
            notes: None,
            signed_by: None,
            signature: None,
        });
        task
    }

    #[test]
    fn an_open_task_is_never_folded_whatever_the_cutoff() {
        let open = bare(order("o-open"));
        let now = Utc::now();
        let (kept, folded) = fold(std::slice::from_ref(&open), now, 0);
        assert_eq!(kept.len(), 1);
        assert!(folded.is_empty());
    }

    #[test]
    fn a_finished_task_folds_only_once_it_is_older_than_the_cutoff() {
        let now = Utc::now();
        let recent = accepted("o-recent", now - Duration::days(5));
        let old = accepted("o-old", now - Duration::days(20));
        let tasks = vec![recent, old];
        let (kept, folded) = fold(&tasks, now, 14);
        assert_eq!(
            kept.iter().map(|t| t.order.id.as_str()).collect::<Vec<_>>(),
            vec!["o-recent"]
        );
        assert_eq!(
            folded
                .iter()
                .map(|t| t.order.id.as_str())
                .collect::<Vec<_>>(),
            vec!["o-old"]
        );
    }

    #[test]
    fn cutoff_is_strict_and_waiting_orders_remain_visible() {
        let now = Utc::now();
        let boundary = accepted("o-boundary", now - Duration::days(14));
        let mut waiting = accepted("o-waiting", now - Duration::days(30));
        waiting.reviews.clear();
        assert!(matches!(waiting.state(), TaskState::AwaitingReview { .. }));
        let tasks = vec![boundary, waiting];
        let (kept, folded) = fold(&tasks, now, 14);
        assert_eq!(kept.len(), 2);
        assert!(folded.is_empty());
    }

    #[test]
    fn refuted_results_are_not_finished() {
        let now = Utc::now();
        let mut task = accepted("o-refuted", now - Duration::days(30));
        task.reviews.clear();
        task.results[0].payload = json!({"output": ""});
        assert!(matches!(task.state(), TaskState::Refuted { .. }));
        assert!(finished_at(&task).is_none());
        assert_eq!(fold(&[task], now, 14).1.len(), 0);
    }

    #[test]
    fn finished_at_reads_the_review_not_the_first_submission() {
        let now = Utc::now();
        let task = accepted("o-1", now);
        assert_eq!(finished_at(&task), Some(now));
    }

    #[test]
    fn outcome_and_reference_describe_an_accepted_order() {
        let task = accepted("o-1", Utc::now());
        assert_eq!(outcome(&task), "accepted");
        assert_eq!(reference(&task), Some("deadbeef".into()));
    }

    #[test]
    fn a_killed_order_has_no_reference() {
        let mut task = bare(order("o-killed"));
        task.kills.push(crate::interrupt::Interrupt {
            order_id: "o-killed".into(),
            action: crate::interrupt::InterruptAction::Kill,
            note: "superseded".into(),
            issued_by: "charon".into(),
            created_at: Utc::now(),
            signed_by: None,
            signature: None,
        });
        assert_eq!(outcome(&task), "killed");
        assert_eq!(reference(&task), None);
    }
}
