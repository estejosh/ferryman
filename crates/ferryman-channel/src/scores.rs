//! Quality scores: one file per reviewed revision, saying which tool did the job, what kind
//! of job it was, how it went, and what it cost in time and units.
//!
//! The learnings log ([`crate::learning`]) records accept or send-back, with no kind of work
//! and no reason. This file adds both, so the router and the idle-time GPU scheduler can ask
//! "how well does this tool do this kind of job, and how long does a unit take" without
//! guessing from engine names.
//!
//! ```text
//! <channel>/scores/<order>-r<revision>.json
//! ```
//!
//! Rules:
//! - Accepted: 1. Sent back for `quality`, `incomplete` or `wrong-task`: 0.
//! - Sent back for `process` (a harness failure, not the model's work): 0.5 for the model
//!   and 0 for the worker wrapper, so a harness bug does not drive a good model away.
//! - Refused automatically by the evidence check (no commit, not an answer): 0, with no
//!   reviewer.
//! - A later review of the same revision replaces the score. A grade
//!   ([`crate::grades`]) replaces it with grade/10, and survives a later review.
//!
//! The file is derived data: it is rebuilt from reviews, not a trust boundary, so it is
//! not signed separately. Every field traces to the signed review and result it came from.

use std::{collections::BTreeMap, fs, path::PathBuf};

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{ProjectRoute, Review, Task, TaskResult, evidence, is_safe_component, learning, work};

/// Why a revision was sent back. Accepted work has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewReason {
    /// The work is there but not good enough.
    Quality,
    /// Part of what was asked is missing.
    Incomplete,
    /// It answers a different task.
    WrongTask,
    /// The harness failed (no commit, not handed in, not pushed), not the model.
    Process,
}

impl ReviewReason {
    /// The reasons a reviewer may pick from, in the order a menu shows them.
    pub const ALL: [Self; 4] = [
        Self::Quality,
        Self::Incomplete,
        Self::WrongTask,
        Self::Process,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quality => "quality",
            Self::Incomplete => "incomplete",
            Self::WrongTask => "wrong-task",
            Self::Process => "process",
        }
    }

    /// Read a reason a person or a tool typed. `None` for anything not on the list.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|reason| reason.as_str() == text.trim().to_ascii_lowercase().replace('_', "-"))
    }

    /// The reason a send-back note implies, for a review that gave none. Process words come
    /// first: a note that says "no commit" is about the harness whatever else it says.
    #[must_use]
    pub fn from_note(note: &str) -> Self {
        let text = note.to_ascii_lowercase();
        let says = |words: &[&str]| words.iter().any(|word| text.contains(word));
        if says(&[
            "no commit",
            "not committed",
            "never committed",
            "uncommitted",
            "nothing committed",
            "nothing changed",
            "changed_commits",
            "not handed in",
            "handed in",
            "hand in",
            "hand-in",
            "not pushed",
            "never pushed",
            "nothing pushed",
            "push failed",
            "never opened",
            "no evidence",
        ]) {
            Self::Process
        } else if says(&[
            "wrong task",
            "wrong order",
            "different task",
            "not what was asked",
            "off-task",
            "off task",
            "off-topic",
            "off topic",
            "unrelated",
        ]) {
            Self::WrongTask
        } else if says(&[
            "incomplete",
            "unfinished",
            "not finished",
            "partial",
            "missing",
            "left out",
            "did not finish",
        ]) {
            Self::Incomplete
        } else {
            Self::Quality
        }
    }
}

/// `(model score, worker score)` for a verdict. `reason` is `None` for an accept and for an
/// automatic refusal; the refusal is 0 for both, with no reviewer.
#[must_use]
pub fn values(accepted: bool, reason: Option<ReviewReason>) -> (f64, f64) {
    match (accepted, reason) {
        (true, _) => (1.0, 1.0),
        (false, Some(ReviewReason::Process)) => (0.5, 0.0),
        (false, _) => (0.0, 0.0),
    }
}

/// One reviewed revision, scored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Score {
    pub order_id: String,
    pub revision: u32,
    pub project_id: String,
    /// `engine/model`, or the engine alone when the model did not say, e.g. `claude-cli/sonnet`.
    pub tool: String,
    /// The engine command that ran the work (the wrapper, for CLI engines).
    pub engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The machine the work ran on, when the worker reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The agent identity that signed the work.
    pub agent: String,
    /// `kind@project`, e.g. `code-change@ferryman`.
    pub job: String,
    /// 0 to 1, for the model (or for the tool when no model is known).
    pub score: f64,
    /// 0 to 1, for the worker wrapper. Differs from `score` only for a process failure.
    pub worker_score: f64,
    /// `quality`, `incomplete`, `wrong-task`, `process` or `evidence`. Absent when accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `review`, `evidence` (automatic refusal), `backfill` (from an old learning) or `grade`.
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    pub reviewed_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Wall-clock seconds the engine ran: the worker's measure, else claim to hand-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_secs: Option<u64>,
    /// Seconds spent loading the model or tool before any unit ran, when the worker reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_secs: Option<u64>,
    /// Units (images, tokens, ...) the job planned, and how many it finished. A job that
    /// yielded early is not slow: compare seconds per unit done, not seconds per job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units_planned: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units_done: Option<u64>,
    /// The grade out of ten, once a grader has graded the revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<u8>,
}

fn dir(route: &ProjectRoute) -> PathBuf {
    route.communications.join("scores")
}

fn path(route: &ProjectRoute, order_id: &str, revision: u32) -> PathBuf {
    dir(route).join(format!("{order_id}-r{revision}.json"))
}

/// The score on file for a revision, if any.
#[must_use]
pub fn read(route: &ProjectRoute, order_id: &str, revision: u32) -> Option<Score> {
    serde_json::from_str(&fs::read_to_string(path(route, order_id, revision)).ok()?).ok()
}

/// Every score on file in one channel (`communications`). Unreadable or malformed files are
/// skipped: the scores are derived data, and one bad file must not hide the rest.
#[must_use]
pub fn read_dir(communications: &std::path::Path) -> Vec<Score> {
    let Ok(entries) = fs::read_dir(communications.join("scores")) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| serde_json::from_str(&fs::read_to_string(entry.path()).ok()?).ok())
        .collect()
}

/// Who a verdict is about: the tool that did the work, as the result or a learning names it.
struct Tool {
    engine: String,
    model: Option<String>,
}

/// What a verdict says, apart from who did the work.
struct Verdict<'a> {
    accepted: bool,
    reason: Option<ReviewReason>,
    /// The reason word for an automatic refusal, which is not one of the reviewer's reasons.
    auto_reason: Option<&'a str>,
    reviewer: Option<&'a str>,
    reviewed_at: DateTime<Utc>,
    note: Option<&'a str>,
    source: &'static str,
}

fn tool_of(result: &TaskResult) -> Tool {
    Tool {
        engine: learning::produced_by(result),
        model: learning::model_of(result),
    }
}

fn num(payload: &serde_json::Value, key: &str) -> Option<u64> {
    payload.get(key).and_then(serde_json::Value::as_u64)
}

fn build(
    route: &ProjectRoute,
    task: &Task,
    result: &TaskResult,
    tool: Tool,
    verdict: &Verdict,
) -> Score {
    let (model_score, worker_score) = values(verdict.accepted, verdict.reason);
    let has_model = tool.model.is_some();
    let payload = &result.payload;
    let wall_secs = evidence::of(&task.order.payload, result)
        .and_then(|found| found.duration_secs)
        .or_else(|| {
            task.claims
                .iter()
                .find(|claim| claim.agent == result.agent)
                .map(|claim| {
                    (result.submitted_at - claim.claimed_at)
                        .num_seconds()
                        .max(0) as u64
                })
        });
    let job = format!(
        "{}@{}",
        work::classify(&task.order, route).needs.kind.as_str(),
        route.project_id
    );
    let reason = match (verdict.accepted, verdict.reason, verdict.auto_reason) {
        (true, _, _) => None,
        (false, Some(reason), _) => Some(reason.as_str().to_string()),
        (false, None, Some(auto)) => Some(auto.to_string()),
        (false, None, None) => Some("evidence".to_string()),
    };
    Score {
        order_id: task.order.id.clone(),
        revision: result.revision,
        project_id: route.project_id.clone(),
        tool: match &tool.model {
            Some(model) => format!("{}/{model}", tool.engine),
            None => tool.engine.clone(),
        },
        engine: tool.engine,
        model: tool.model,
        machine: payload
            .get("machine")
            .and_then(serde_json::Value::as_str)
            .filter(|m| !m.is_empty())
            .map(str::to_string),
        agent: result.agent.clone(),
        job,
        score: if has_model { model_score } else { worker_score },
        worker_score,
        reason,
        source: verdict.source.to_string(),
        reviewer: verdict.reviewer.map(str::to_string),
        reviewed_at: verdict.reviewed_at,
        note: verdict
            .note
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty()),
        wall_secs,
        load_secs: num(payload, "load_seconds"),
        units_planned: num(payload, "units_planned"),
        units_done: num(payload, "units_done"),
        grade: None,
    }
}

/// Write a score, replacing any earlier one for the revision. A grade already on file for
/// the revision is kept and still decides the score.
fn write(route: &ProjectRoute, mut score: Score) -> Result<PathBuf> {
    if !is_safe_component(&score.order_id) {
        bail!("order id must be a path-safe identifier");
    }
    if let Some(earlier) = read(route, &score.order_id, score.revision)
        && let Some(grade) = earlier.grade
    {
        score.grade = Some(grade);
        score.score = f64::from(grade) / 10.0;
        score.worker_score = score.score;
    }
    let path = path(route, &score.order_id, score.revision);
    crate::atomic_json(&path, &score)?;
    Ok(path)
}

/// A send-back that says nothing about the work's quality: it was overtaken (superseded,
/// a duplicate, already in main, stale) or filed in the wrong place. Scoring it 0 would
/// punish a tool for the queue's age, so it gets no score.
#[must_use]
pub fn not_judged(note: &str) -> bool {
    let text = note.to_ascii_lowercase();
    [
        "superseded",
        "duplicate",
        "already in main",
        "already merged",
        "stale",
        "wrong repo",
    ]
    .iter()
    .any(|word| text.contains(word))
}

/// The score for a review that was just recorded. `reason` is what the reviewer picked, or
/// the one [`ReviewReason::from_note`] reads from the note when they picked none.
///
/// # Errors
/// The score could not be written. Returns `Ok(None)` when the result the review judged is
/// not in the task.
pub fn record_review(
    route: &ProjectRoute,
    task: &Task,
    review: &Review,
    reason: ReviewReason,
) -> Result<Option<PathBuf>> {
    let Some(result) = task.results.iter().find(|r| r.revision == review.revision) else {
        return Ok(None);
    };
    if !review.accepted && not_judged(review.notes.as_deref().unwrap_or_default()) {
        return Ok(None);
    }
    let reason = (!review.accepted).then_some(reason);
    let note = review.notes.clone().unwrap_or_default();
    let verdict = Verdict {
        accepted: review.accepted,
        reason,
        auto_reason: None,
        reviewer: Some(review.reviewer.as_str()),
        reviewed_at: review.reviewed_at,
        note: Some(note.as_str()),
        source: "review",
    };
    write(route, build(route, task, result, tool_of(result), &verdict)).map(Some)
}

/// The score for a result the evidence check refused on its own: 0, no reviewer.
///
/// # Errors
/// The score could not be written.
pub fn record_evidence_failure(
    route: &ProjectRoute,
    task: &Task,
    result: &TaskResult,
    why: &str,
) -> Result<PathBuf> {
    let verdict = Verdict {
        accepted: false,
        reason: None,
        auto_reason: Some("evidence"),
        reviewer: None,
        reviewed_at: Utc::now(),
        note: Some(why),
        source: "evidence",
    };
    write(route, build(route, task, result, tool_of(result), &verdict))
}

/// Set a grade on the revision's score: grade/10 replaces the score. False when the
/// revision has no score on file yet (nothing to replace).
///
/// # Errors
/// The score could not be written.
pub fn apply_grade(route: &ProjectRoute, order_id: &str, revision: u32, grade: u8) -> Result<bool> {
    let Some(mut score) = read(route, order_id, revision) else {
        return Ok(false);
    };
    score.grade = Some(grade);
    score.score = f64::from(grade) / 10.0;
    score.worker_score = score.score;
    write(route, score)?;
    Ok(true)
}

/// What a backfill did, by class: `accepted`, `quality`, `incomplete`, `wrong-task`,
/// `process`, plus `written`, `kept-live`, `unmatched` (no review found on disk) and
/// `eval-skipped` (benchmark runs carry no task or reviewer).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Backfill {
    pub counts: BTreeMap<String, usize>,
}

impl Backfill {
    fn bump(&mut self, key: &str) {
        *self.counts.entry(key.to_string()).or_insert(0) += 1;
    }

    #[must_use]
    pub fn count(&self, key: &str) -> usize {
        self.counts.get(key).copied().unwrap_or(0)
    }
}

/// Score every live verdict in the channel's `learnings.jsonl` that has no score yet, from
/// the review and result it came from. A score a live review wrote is never replaced here;
/// an earlier backfill is, so re-running it converges on the same answer.
///
/// # Errors
/// The learnings log could not be read.
pub fn backfill(route: &ProjectRoute) -> Result<Backfill> {
    let mut out = Backfill::default();
    let mut learnings = learning::read_learnings(route)?;
    learnings.sort_by_key(|l| l.at);
    for learned in learnings {
        if learned.source != "live" {
            out.bump("eval-skipped");
            continue;
        }
        let Ok(task) = crate::read_task(route, &learned.task_id) else {
            out.bump("unmatched");
            continue;
        };
        // The review this verdict came from: this task's review closest in time, within five
        // minutes (the learning is written just after the review file).
        let review = task
            .reviews
            .iter()
            .min_by_key(|r| (r.reviewed_at - learned.at).num_milliseconds().abs())
            .filter(|r| (r.reviewed_at - learned.at).num_seconds().abs() <= 300);
        let Some(review) = review else {
            out.bump("unmatched");
            continue;
        };
        let Some(result) = task.results.iter().find(|r| r.revision == review.revision) else {
            out.bump("unmatched");
            continue;
        };
        if !review.accepted && not_judged(review.notes.as_deref().unwrap_or_default()) {
            out.bump("not-judged");
            continue;
        }
        if read(route, &review.order_id, review.revision)
            .is_some_and(|earlier| earlier.source != "backfill")
        {
            out.bump("kept-live");
            continue;
        }
        let reason = (!review.accepted)
            .then(|| ReviewReason::from_note(review.notes.as_deref().unwrap_or_default()));
        let note = review.notes.clone().unwrap_or_default();
        // The tool is the one the learning recorded; the result only fills what it left out.
        let fallback = tool_of(result);
        let tool = Tool {
            engine: if learned.engine.is_empty() {
                fallback.engine
            } else {
                learned.engine.clone()
            },
            model: learned.model.clone().or(fallback.model),
        };
        let verdict = Verdict {
            accepted: review.accepted,
            reason,
            auto_reason: None,
            reviewer: Some(review.reviewer.as_str()),
            reviewed_at: review.reviewed_at,
            note: Some(note.as_str()),
            source: "backfill",
        };
        write(route, build(route, &task, result, tool, &verdict))?;
        out.bump(reason.map_or("accepted", ReviewReason::as_str));
        out.bump("written");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(dir: &std::path::Path) -> ProjectRoute {
        let workspace = dir.join("workspace");
        let attachment = workspace.join(".ferryman");
        ProjectRoute {
            project_id: "ferryman".into(),
            workspace,
            attachment: attachment.clone(),
            communications: attachment.join("ferryman"),
            shared_remote: "ferryman-ferryman".into(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        }
    }

    fn score(accepted: bool, reason: Option<ReviewReason>, source: &str) -> Score {
        let (score, worker_score) = values(accepted, reason);
        Score {
            order_id: "fo-1".into(),
            revision: 1,
            project_id: "ferryman".into(),
            tool: "claude-cli/sonnet".into(),
            engine: "claude-cli".into(),
            model: Some("sonnet".into()),
            machine: None,
            agent: "ichabod".into(),
            job: "code-change@ferryman".into(),
            score,
            worker_score,
            reason: reason.map(|r| r.as_str().to_string()),
            source: source.into(),
            reviewer: Some("josh".into()),
            reviewed_at: Utc::now(),
            note: None,
            wall_secs: Some(120),
            load_secs: None,
            units_planned: None,
            units_done: None,
            grade: None,
        }
    }

    /// The reason picked decides the score: accept 1; quality, incomplete and wrong-task 0;
    /// process 0.5 for the model and 0 for the wrapper. An automatic refusal is 0.
    #[test]
    fn a_send_back_for_queue_age_is_not_judged() {
        assert!(not_judged("Superseded: covered by bbab165"));
        assert!(not_judged("Duplicate of x, which is taken"));
        assert!(!not_judged("the tests fail and the change is incomplete"));
    }

    #[test]
    fn reason_decides_the_score() {
        assert_eq!(values(true, None), (1.0, 1.0));
        assert_eq!(values(false, Some(ReviewReason::Quality)), (0.0, 0.0));
        assert_eq!(values(false, Some(ReviewReason::Incomplete)), (0.0, 0.0));
        assert_eq!(values(false, Some(ReviewReason::WrongTask)), (0.0, 0.0));
        assert_eq!(values(false, Some(ReviewReason::Process)), (0.5, 0.0));
        assert_eq!(values(false, None), (0.0, 0.0));
        assert_eq!(
            ReviewReason::parse("wrong_task"),
            Some(ReviewReason::WrongTask)
        );
        assert_eq!(ReviewReason::parse("Process"), Some(ReviewReason::Process));
        assert_eq!(ReviewReason::parse("bad vibes"), None);
    }

    /// A process failure with no model known scores the wrapper, which is 0.
    #[test]
    fn a_process_failure_without_a_model_scores_zero() {
        let (model, worker) = values(false, Some(ReviewReason::Process));
        assert_eq!((model, worker), (0.5, 0.0));
    }

    /// A later review of the same revision replaces the earlier score, and a grade already on
    /// file keeps deciding it.
    #[test]
    fn a_later_review_replaces_the_score_and_a_grade_keeps_its_say() {
        let dir = tempfile::tempdir().unwrap();
        let route = route(dir.path());
        write(&route, score(true, None, "review")).unwrap();
        assert_eq!(read(&route, "fo-1", 1).unwrap().score, 1.0);

        // Reversed: sent back for quality.
        write(&route, score(false, Some(ReviewReason::Quality), "review")).unwrap();
        let reversed = read(&route, "fo-1", 1).unwrap();
        assert_eq!(reversed.score, 0.0);
        assert_eq!(reversed.reason.as_deref(), Some("quality"));

        // A grade lands, then the revision is reversed again: the grade still decides.
        assert!(apply_grade(&route, "fo-1", 1, 7).unwrap());
        write(&route, score(true, None, "review")).unwrap();
        let graded = read(&route, "fo-1", 1).unwrap();
        assert_eq!(graded.grade, Some(7));
        assert!((graded.score - 0.7).abs() < f64::EPSILON);
    }

    /// A send-back with no picked reason is classified from its note. Process words win, so a
    /// note about a missing commit is the harness's, whatever else it says.
    #[test]
    fn notes_classify_into_reasons() {
        assert_eq!(
            ReviewReason::from_note("no commit was made"),
            ReviewReason::Process
        );
        assert_eq!(
            ReviewReason::from_note("not handed in yet, missing diff"),
            ReviewReason::Process
        );
        assert_eq!(
            ReviewReason::from_note("result was not pushed"),
            ReviewReason::Process
        );
        // Words the live log actually used for harness failures.
        for note in [
            "branch was never pushed",
            "changed_commits is false",
            "nothing changed or committed",
        ] {
            assert_eq!(
                ReviewReason::from_note(note),
                ReviewReason::Process,
                "{note}"
            );
        }
        assert_eq!(
            ReviewReason::from_note("this answers a different task"),
            ReviewReason::WrongTask
        );
        assert_eq!(
            ReviewReason::from_note("the tests are missing"),
            ReviewReason::Incomplete
        );
        assert_eq!(
            ReviewReason::from_note("only half done, partial"),
            ReviewReason::Incomplete
        );
        assert_eq!(
            ReviewReason::from_note("the naming is ugly"),
            ReviewReason::Quality
        );
    }

    /// Backfill scores only live verdicts. Benchmark runs are skipped, and a verdict whose
    /// task is not on disk is counted as unmatched rather than guessed at.
    #[test]
    fn backfill_classifies_what_it_can_match() {
        let dir = tempfile::tempdir().unwrap();
        let route = route(dir.path());
        std::fs::create_dir_all(&route.communications).unwrap();
        let line = |source: &str, task: &str, accepted: bool, note: &str| {
            serde_json::to_string(&learning::Learning {
                at: Utc::now(),
                engine: "claude-cli".into(),
                agent: Some("ichabod".into()),
                model: Some("sonnet".into()),
                task_id: task.into(),
                source: source.into(),
                accepted,
                note: note.into(),
                prompt_tokens: None,
                completion_tokens: None,
            })
            .unwrap()
        };
        let body = [
            line("eval", "t-1", true, ""),
            line("live", "t-missing", false, "no commit"),
        ]
        .join("\n");
        std::fs::write(route.communications.join("learnings.jsonl"), body).unwrap();

        let out = backfill(&route).unwrap();
        assert_eq!(out.count("eval-skipped"), 1);
        assert_eq!(out.count("unmatched"), 1);
        assert_eq!(out.count("written"), 0);
        assert!(!dir_has_scores(&route));
    }

    fn dir_has_scores(route: &ProjectRoute) -> bool {
        dir(route).is_dir()
    }
}
