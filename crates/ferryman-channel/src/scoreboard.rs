//! The scoreboard: how reviewers judged each tool's work, as evidence for the smart router.
//!
//! Every reviewed revision has a score file ([`crate::scores`]). Here those files count as
//! evidence in the router's success estimate ([`crate::router::estimate_with`]): a score `s`
//! adds `s` to verified and `1 - s` to refuted, fading on the same 14-day half-life and
//! counted with the same [`crate::router::PRIOR_WEIGHT`] as the ledger.
//!
//! - **Keyed by tool.** A tool is `engine/model` ([`tool_key`]) and has no machine in it, so
//!   reviews are pooled across machines and channels. Stalls, crashes and engine faults stay
//!   in each machine's own ledger, as before.
//! - **Job or kind.** A tool's scores on `kind@project` count once there are at least
//!   [`JOB_MIN_SCORES`] of them. Before that, its scores on `kind` across every project do.
//! - **Process failures** score the model 0.5, which is neutral: a harness bug does not drive
//!   a good model away. Their share against the worker wrapper is `worker_score`, which the
//!   router does not read.
//!
//! [`batch`] is the idle-time scheduler's view: for many orders at once, the tools each order
//! may use, best first, with how long each would take and whether it is already loaded.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::{
    policy::{Candidate, Policy},
    router::{self, Routed},
    scores::Score,
    work::Needs,
};

/// How many scores a tool needs on a `kind@project` job before that job is judged on its own.
pub const JOB_MIN_SCORES: usize = 5;

/// The static empty board: what a route uses when nothing has been scored.
pub static EMPTY: ScoreBoard = ScoreBoard {
    observations: Vec::new(),
};

/// The router's name for a tool: `engine/model`, or the engine alone when no model is known.
#[must_use]
pub fn tool_key(engine: &str, model: Option<&str>) -> String {
    match model.filter(|model| !model.is_empty()) {
        Some(model) => format!("{engine}/{model}"),
        None => engine.to_string(),
    }
}

/// The tool a candidate engine is, by the same key a score file uses.
#[must_use]
pub fn tool_of(engine: &Candidate) -> String {
    tool_key(&engine.name, engine.model.as_deref())
}

/// One reviewed revision, reduced to what the router reads.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub tool: String,
    /// The kind of work: the part of `job` before the `@`.
    pub kind: String,
    /// `kind@project`.
    pub job: String,
    /// 0 to 1, for the model.
    pub score: f64,
    /// Sent back for quality, incompleteness or the wrong task. Process failures and
    /// automatic refusals are not counted here.
    pub sent_back_for_quality: bool,
    pub at: DateTime<Utc>,
    pub wall_secs: Option<f64>,
    pub load_secs: Option<f64>,
    pub units_done: Option<u64>,
}

impl Observation {
    fn of(score: &Score) -> Self {
        let kind = score
            .job
            .split('@')
            .next()
            .unwrap_or(&score.job)
            .to_string();
        Self {
            tool: score.tool.clone(),
            kind,
            job: score.job.clone(),
            score: score.score.clamp(0.0, 1.0),
            sent_back_for_quality: score.score < 1.0
                && matches!(
                    score.reason.as_deref(),
                    Some("quality" | "incomplete" | "wrong-task")
                ),
            at: score.reviewed_at,
            wall_secs: score.wall_secs.map(|secs| secs as f64),
            load_secs: score.load_secs.map(|secs| secs as f64),
            units_done: score.units_done,
        }
    }
}

/// The evidence one tool has for one job, as of some time.
#[derive(Debug, Clone, PartialEq)]
pub struct Evidence {
    /// Age-weighted: the sum of scores.
    pub verified: f64,
    /// Age-weighted: the sum of 1 - score.
    pub refuted: f64,
    /// How many reviews are counted.
    pub reviews: usize,
    /// Of those, how many were sent back for quality.
    pub sent_back_for_quality: usize,
    /// What was counted: `kind@project` or, before that job has enough scores, `kind`.
    pub scope: String,
}

/// How long [`ScoreBoard::for_route`] answers from what it read.
const KEPT_FOR: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 0 } else { 300 });

/// Every score the router can see, indexed for the questions it asks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScoreBoard {
    observations: Vec<Observation>,
}

impl ScoreBoard {
    /// The board for some scores. A revision scored twice (two channels holding the same
    /// order) counts once: the later review wins.
    #[must_use]
    pub fn from_scores(scores: Vec<Score>) -> Self {
        let mut latest: BTreeMap<(String, String, u32), Score> = BTreeMap::new();
        for score in scores {
            let key = (
                score.project_id.clone(),
                score.order_id.clone(),
                score.revision,
            );
            match latest.get(&key) {
                Some(seen) if seen.reviewed_at >= score.reviewed_at => {}
                _ => {
                    latest.insert(key, score);
                }
            }
        }
        Self {
            observations: latest.values().map(Observation::of).collect(),
        }
    }

    /// The board for every channel under `comms_root` (`X:\ferry\comms`, one folder per
    /// channel): the fleet's scores, pooled across machines that sync that folder. A walled
    /// project's are its own business, so they are not pooled.
    #[must_use]
    pub fn load(comms_root: &Path) -> Self {
        let Ok(channels) = std::fs::read_dir(comms_root) else {
            return Self::default();
        };
        let scores = channels
            .filter_map(|channel| channel.ok())
            .filter(|channel| {
                channel.path().is_dir() && !crate::wall::walled_channel(&channel.path())
            })
            .flat_map(|channel| crate::scores::read_dir(&channel.path()))
            .collect();
        Self::from_scores(scores)
    }

    /// The board a project's route judges with: every channel under the same comms folder,
    /// or for a walled project its own alone.
    ///
    /// Kept for [`KEPT_FOR`]: it is asked for at every order a pass looks at, and reading
    /// 1,900 files each time took beastly ten minutes before it started a job (16 Dec).
    #[must_use]
    pub fn for_route(route: &crate::ProjectRoute) -> Self {
        type Kept = BTreeMap<std::path::PathBuf, (std::time::Instant, ScoreBoard)>;
        static KEPT: std::sync::Mutex<Kept> = std::sync::Mutex::new(BTreeMap::new());
        let walled = crate::wall::walled(route);
        let Some(from) = (if walled {
            Some(route.communications.as_path())
        } else {
            route.communications.parent()
        }) else {
            return Self::default();
        };
        // Held while it reads, so projects working side by side read it once between them.
        let mut kept = KEPT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, board)) = kept.get(from)
            && at.elapsed() < KEPT_FOR
        {
            return board.clone();
        }
        let board = if walled {
            Self::from_scores(crate::scores::read_dir(from))
        } else {
            Self::load(from)
        };
        kept.insert(
            from.to_path_buf(),
            (std::time::Instant::now(), board.clone()),
        );
        board
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.observations.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.observations.is_empty()
    }

    /// The evidence `tool` has for work of `kind` on `job` (`kind@project`), as of `now`.
    /// The job's own scores when there are [`JOB_MIN_SCORES`] of them, else the tool's
    /// scores on `kind` across every project. `None` when there are none at all.
    #[must_use]
    pub fn evidence(
        &self,
        tool: &str,
        kind: &str,
        job: &str,
        now: DateTime<Utc>,
    ) -> Option<Evidence> {
        let of_tool = || self.observations.iter().filter(|seen| seen.tool == tool);
        let on_job: Vec<&Observation> = of_tool().filter(|seen| seen.job == job).collect();
        let (scope, picked) = if on_job.len() >= JOB_MIN_SCORES {
            (job.to_string(), on_job)
        } else {
            (
                kind.to_string(),
                of_tool().filter(|seen| seen.kind == kind).collect(),
            )
        };
        if picked.is_empty() {
            return None;
        }
        let mut evidence = Evidence {
            verified: 0.0,
            refuted: 0.0,
            reviews: picked.len(),
            sent_back_for_quality: 0,
            scope,
        };
        for seen in picked {
            let weight = router::decay(now.signed_duration_since(seen.at));
            evidence.verified += seen.score * weight;
            evidence.refuted += (1.0 - seen.score) * weight;
            evidence.sent_back_for_quality += usize::from(seen.sent_back_for_quality);
        }
        Some(evidence)
    }

    /// How long `tool` has taken to load a model, on average (0 with no history).
    #[must_use]
    pub fn load_secs(&self, tool: &str) -> f64 {
        mean(
            &self
                .observations
                .iter()
                .filter(|seen| seen.tool == tool)
                .filter_map(|seen| seen.load_secs)
                .collect::<Vec<_>>(),
        )
    }

    /// How long `tool` is expected to take on `units` of `kind` work, from its history: the
    /// seconds per unit it finished, times the units asked for; else its average job time.
    /// 0 with no history. A job that yielded early is compared per unit done, not per job.
    #[must_use]
    pub fn expected_secs(&self, tool: &str, kind: &str, units: Option<u64>) -> f64 {
        let mine: Vec<&Observation> = self
            .observations
            .iter()
            .filter(|seen| seen.tool == tool)
            .collect();
        let of_kind: Vec<&Observation> = {
            let same: Vec<&Observation> = mine
                .iter()
                .copied()
                .filter(|seen| seen.kind == kind)
                .collect();
            if same.is_empty() { mine } else { same }
        };
        if let Some(units) = units {
            let per_unit: Vec<f64> = of_kind
                .iter()
                .filter_map(|seen| match (seen.wall_secs, seen.units_done) {
                    (Some(wall), Some(done)) if done > 0 => Some(wall / done as f64),
                    _ => None,
                })
                .collect();
            if !per_unit.is_empty() {
                return mean(&per_unit) * units as f64;
            }
        }
        mean(
            &of_kind
                .iter()
                .filter_map(|seen| seen.wall_secs)
                .collect::<Vec<_>>(),
        )
    }
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

// --- the batch API -------------------------------------------------------------------------

/// One order the idle-time scheduler wants a tool for.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchJob {
    pub id: String,
    pub needs: Needs,
    /// Units the job plans (images, tokens, ...), when known. Without it the job is timed as
    /// a whole from history.
    pub units: Option<u64>,
}

/// What the scheduler knows right now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Inputs {
    /// Tools with a model already loaded: warm, no load time.
    pub loaded: Vec<String>,
    /// Seconds left in the window the scheduler is filling.
    pub window_secs: f64,
    /// Free VRAM and RAM in MB. `None` when unknown: nothing is then ruled out for memory.
    pub free_vram_mb: Option<u64>,
    pub free_ram_mb: Option<u64>,
    /// What each tool needs in MB, where known. A tool with no footprint here is not ruled
    /// out for memory: the footprint is the scheduler's to supply.
    pub vram_mb: BTreeMap<String, u64>,
    pub ram_mb: BTreeMap<String, u64>,
}

/// One tool that may take an order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Ranked {
    pub tool: String,
    pub machine: String,
    pub p: f64,
    pub expected_secs: f64,
    /// Seconds to load it now; 0 when it is warm.
    pub load_secs: f64,
    pub fits_vram: bool,
    pub fits_ram: bool,
    pub warm: bool,
    /// At or above the job's floor.
    pub sufficient: bool,
    pub basis: String,
}

/// The answer for one order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pick {
    pub id: String,
    pub job: String,
    /// Below this a tool may not take the job, whatever its place in `ranked`.
    pub floor: f64,
    /// Best first: sufficient tools before the rest, a warm sufficient tool before a cold
    /// one, the policy's own order (cheapest first) otherwise. Tools that do not fit the
    /// memory come last.
    pub ranked: Vec<Ranked>,
    /// Tools dropped because their load time (or their run) does not pay off in the window.
    pub dropped: Vec<String>,
}

fn fits(footprint: &BTreeMap<String, u64>, tool: &str, free: Option<u64>) -> bool {
    match (footprint.get(tool), free) {
        (Some(need), Some(free)) => *need <= free,
        _ => true,
    }
}

/// The router's order for `needs`, the same one a live route or a simulation would give.
#[must_use]
pub fn ranked_for(
    policy: &Policy,
    engines: &[Candidate],
    project: &str,
    needs: &Needs,
    now: DateTime<Utc>,
    board: &ScoreBoard,
) -> Routed {
    router::simulate_with(policy, engines, needs, now, board, project)
}

/// Pick tools for many orders at once. Each order gets the policy's usable engines, scored
/// from the board, and the scheduler's inputs decide which are worth their time.
#[must_use]
pub fn batch(
    policy: &Policy,
    engines: &[Candidate],
    project: &str,
    jobs: &[BatchJob],
    inputs: &Inputs,
    board: &ScoreBoard,
    now: DateTime<Utc>,
) -> Vec<Pick> {
    let loaded: BTreeSet<&str> = inputs.loaded.iter().map(String::as_str).collect();
    jobs.iter()
        .map(|job| {
            let kind = job.needs.kind.as_str();
            let routed = ranked_for(policy, engines, project, &job.needs, now, board);
            let floor = routed.decision.threshold;
            let mut ranked = Vec::new();
            let mut dropped = Vec::new();
            for &index in &routed.order {
                let engine = &engines[index];
                let tool = tool_of(engine);
                let estimate = router::estimate_with(engine, &job.needs, now, board, project);
                let warm = loaded.contains(tool.as_str());
                let load_secs = if warm { 0.0 } else { board.load_secs(&tool) };
                let expected_secs = board.expected_secs(&tool, kind, job.units);
                if load_secs + expected_secs > inputs.window_secs {
                    dropped.push(format!(
                        "{tool}: {:.0}s to load and {:.0}s to run do not fit the {:.0}s left",
                        load_secs, expected_secs, inputs.window_secs
                    ));
                    continue;
                }
                ranked.push(Ranked {
                    tool: tool.clone(),
                    machine: engine.machine.clone(),
                    p: (estimate.p * 1000.0).round() / 1000.0,
                    expected_secs,
                    load_secs,
                    fits_vram: fits(&inputs.vram_mb, &tool, inputs.free_vram_mb),
                    fits_ram: fits(&inputs.ram_mb, &tool, inputs.free_ram_mb),
                    warm,
                    sufficient: estimate.p + 1e-9 >= floor,
                    basis: estimate.basis,
                });
            }
            // Stable: within each group the policy's order (cheapest first) is kept.
            ranked.sort_by_key(|pick: &Ranked| {
                (
                    !(pick.fits_vram && pick.fits_ram),
                    !pick.sufficient,
                    !(pick.sufficient && pick.warm),
                )
            });
            Pick {
                id: job.id.clone(),
                job: format!("{kind}@{project}"),
                floor,
                ranked,
                dropped,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        capability::{Capabilities, Cost, Modality},
        policy::{ModelClass, Policy},
        work::{Size, WorkKind, resolve_modalities},
    };
    use chrono::Duration;

    fn now() -> DateTime<Utc> {
        "2026-12-01T12:00:00Z".parse().unwrap()
    }

    fn engine(name: &str, model: &str, machine: &str) -> Candidate {
        Candidate {
            agent: format!("{name}-agent"),
            machine: machine.into(),
            name: name.into(),
            model: Some(model.into()),
            tier: "build".into(),
            paid: "free-tier".into(),
            class: Some(ModelClass::Large),
            state: "up".into(),
            capabilities: Capabilities {
                modalities: vec![Modality::Text, Modality::Code],
                strengths: Vec::new(),
                context_k: None,
                cost: Some(Cost::FREE),
                local: false,
            },
            ..Candidate::default()
        }
    }

    fn needs(kind: WorkKind, size: Size) -> Needs {
        Needs {
            modalities: resolve_modalities(&[], kind),
            kind,
            size,
            min_context_k: 0,
        }
    }

    /// A review of one revision by `machine`, for `tool` on `job`.
    fn review(
        tool: &str,
        job: &str,
        machine: &str,
        score: f64,
        reason: Option<&str>,
        at: DateTime<Utc>,
    ) -> Score {
        let (_, project) = job.split_once('@').unwrap_or(("", job));
        Score {
            order_id: format!("{tool}-{machine}-{}", at.timestamp()),
            revision: 1,
            project_id: project.to_string(),
            tool: tool.into(),
            engine: tool.split('/').next().unwrap_or(tool).into(),
            model: tool.split_once('/').map(|(_, model)| model.to_string()),
            machine: Some(machine.into()),
            agent: "worker".into(),
            job: job.into(),
            score,
            worker_score: if reason == Some("process") {
                0.0
            } else {
                score
            },
            reason: reason.map(str::to_string),
            source: "review".into(),
            reviewer: Some("josh".into()),
            reviewed_at: at,
            note: None,
            wall_secs: Some(120),
            load_secs: Some(30),
            units_planned: None,
            units_done: None,
            grade: None,
        }
    }

    #[test]
    fn scores_pool_across_machines_by_model_and_never_across_models() {
        let mut scores = Vec::new();
        for i in 0..3 {
            scores.push(review(
                "claude-cli/sonnet",
                "docs@ferryman",
                "beastly",
                1.0,
                None,
                now() - Duration::days(i),
            ));
            scores.push(review(
                "claude-cli/sonnet",
                "docs@ferryman",
                "grouchly",
                0.0,
                Some("quality"),
                now() - Duration::days(i),
            ));
        }
        scores.push(review(
            "claude-cli/haiku",
            "docs@ferryman",
            "beastly",
            1.0,
            None,
            now(),
        ));
        let board = ScoreBoard::from_scores(scores);

        // Six sonnet reviews from two machines are one pool; haiku is its own tool.
        let sonnet = board
            .evidence("claude-cli/sonnet", "docs", "docs@ferryman", now())
            .unwrap();
        assert_eq!(sonnet.reviews, 6);
        assert_eq!(sonnet.sent_back_for_quality, 3);
        assert!(sonnet.verified > 2.0 && sonnet.refuted > 2.0, "{sonnet:?}");
        let haiku = board
            .evidence("claude-cli/haiku", "docs", "docs@ferryman", now())
            .unwrap();
        assert_eq!(haiku.reviews, 1);
        assert!(
            board
                .evidence("claude-cli/opus", "docs", "docs@ferryman", now())
                .is_none()
        );
    }

    #[test]
    fn a_job_is_judged_on_its_own_only_after_five_scores() {
        let job = "code-change@ferryman";
        let kind_elsewhere = "code-change@other";
        let mut scores: Vec<Score> = (0..4)
            .map(|i| {
                review(
                    "nvidia/nemotron",
                    job,
                    "beastly",
                    1.0,
                    None,
                    now() - Duration::hours(i),
                )
            })
            .collect();
        scores.push(review(
            "nvidia/nemotron",
            kind_elsewhere,
            "beastly",
            0.0,
            Some("quality"),
            now(),
        ));
        let board = ScoreBoard::from_scores(scores.clone());

        // Four on this job: not enough, so the kind across every project decides.
        let before = board
            .evidence("nvidia/nemotron", "code-change", job, now())
            .unwrap();
        assert_eq!(before.scope, "code-change");
        assert_eq!(before.reviews, 5);

        scores.push(review("nvidia/nemotron", job, "grouchly", 1.0, None, now()));
        let board = ScoreBoard::from_scores(scores);
        let after = board
            .evidence("nvidia/nemotron", "code-change", job, now())
            .unwrap();
        assert_eq!(after.scope, job);
        assert_eq!(after.reviews, 5);
        assert_eq!(after.sent_back_for_quality, 0);
    }

    #[test]
    fn a_process_failure_is_neutral_for_the_model_and_a_quality_miss_is_not() {
        let process = review(
            "claude-cli/sonnet",
            "docs@ferryman",
            "beastly",
            0.5,
            Some("process"),
            now(),
        );
        let quality = review(
            "claude-cli/sonnet",
            "docs@ferryman",
            "beastly",
            0.0,
            Some("quality"),
            now(),
        );
        let board = ScoreBoard::from_scores(vec![process]);
        let e = board
            .evidence("claude-cli/sonnet", "docs", "docs@ferryman", now())
            .unwrap();
        assert!((e.verified - 0.5).abs() < 1e-9 && (e.refuted - 0.5).abs() < 1e-9);
        assert_eq!(
            e.sent_back_for_quality, 0,
            "a harness failure is not a quality miss"
        );

        let board = ScoreBoard::from_scores(vec![quality]);
        let e = board
            .evidence("claude-cli/sonnet", "docs", "docs@ferryman", now())
            .unwrap();
        assert!(e.verified.abs() < 1e-9 && (e.refuted - 1.0).abs() < 1e-9);
        assert_eq!(e.sent_back_for_quality, 1);
    }

    #[test]
    fn a_revision_scored_in_two_channels_counts_once_and_the_later_review_wins() {
        let early = review(
            "claude-cli/sonnet",
            "docs@ferryman",
            "beastly",
            0.0,
            Some("quality"),
            now() - Duration::hours(1),
        );
        let mut late = early.clone();
        late.score = 1.0;
        late.worker_score = 1.0;
        late.reason = None;
        late.reviewed_at = now();
        let board = ScoreBoard::from_scores(vec![early, late]);
        assert_eq!(board.len(), 1);
        let e = board
            .evidence("claude-cli/sonnet", "docs", "docs@ferryman", now())
            .unwrap();
        assert!((e.verified - 1.0).abs() < 1e-9 && e.refuted.abs() < 1e-9);
    }

    #[test]
    fn a_walled_projects_scores_stay_with_it() {
        let comms = tempfile::tempdir().unwrap();
        let route = |id: &str| {
            let channel = comms.path().join(id);
            std::fs::create_dir_all(channel.join("scores")).unwrap();
            let score = review(
                "alpha/big-a",
                &format!("docs@{id}"),
                "beastly",
                1.0,
                None,
                now(),
            );
            std::fs::write(
                channel.join("scores").join("o-r1.json"),
                serde_json::to_vec(&score).unwrap(),
            )
            .unwrap();
            crate::ProjectRoute {
                project_id: id.into(),
                workspace: comms.path().join("repo").join(id),
                attachment: comms.path().join("repo").join(id).join(".ferryman"),
                communications: channel,
                shared_remote: String::new(),
                git_remote: String::new(),
                git_visibility: String::new(),
                agents: Vec::new(),
            }
        };
        let (open, other, client) = (route("open"), route("other"), route("client"));
        std::fs::write(client.communications.join(crate::wall::WALLED), "").unwrap();
        let jobs = |route: &crate::ProjectRoute| {
            let board = ScoreBoard::for_route(route);
            let mut jobs: Vec<_> = board.observations.iter().map(|o| o.job.clone()).collect();
            jobs.sort();
            jobs
        };
        assert_eq!(jobs(&open), ["docs@open", "docs@other"]);
        assert_eq!(jobs(&other), ["docs@open", "docs@other"]);
        assert_eq!(jobs(&client), ["docs@client"]);
    }

    #[test]
    fn repeated_quality_misses_lose_the_job_to_the_next_tool_in_simulate_and_in_batch() {
        let policy = Policy::default();
        let engines = [
            engine("alpha", "big-a", "beastly"),
            engine("beta", "big-b", "beastly"),
        ];
        let work = needs(WorkKind::CodeChange, Size::Small);
        let fresh = ScoreBoard::default();
        let first = router::simulate_with(&policy, &engines, &work, now(), &fresh, "ferryman");
        assert_eq!(
            engines[first.order[0]].name, "alpha",
            "the tie goes to the policy's first"
        );

        // Six quality misses on alpha for this job. Its estimate falls well under 0.75.
        let sent_back: Vec<Score> = (0..6)
            .map(|i| {
                review(
                    "alpha/big-a",
                    "code-change@ferryman",
                    "beastly",
                    0.0,
                    Some("quality"),
                    now() - Duration::minutes(i),
                )
            })
            .collect();
        let board = ScoreBoard::from_scores(sent_back);
        let live = router::simulate_with(&policy, &engines, &work, now(), &board, "ferryman");
        assert_eq!(
            engines[live.order[0]].name,
            "beta",
            "{}",
            live.decision.lines().join("\n")
        );
        assert!(
            live.decision.candidates.iter().any(|c| c
                .basis
                .as_deref()
                .is_some_and(|b| b.contains("reviews on code-change@ferryman"))),
            "the basis names the scores behind the estimate"
        );

        let picks = batch(
            &policy,
            &engines,
            "ferryman",
            &[BatchJob {
                id: "o1".into(),
                needs: work.clone(),
                units: None,
            }],
            &Inputs {
                window_secs: 3600.0,
                ..Inputs::default()
            },
            &board,
            now(),
        );
        assert_eq!(picks[0].ranked[0].tool, "beta/big-b");
        assert!(
            !picks[0]
                .ranked
                .iter()
                .find(|r| r.tool == "alpha/big-a")
                .unwrap()
                .sufficient
        );
        assert!((picks[0].floor - 0.75).abs() < 1e-9);
    }

    #[test]
    fn batch_prefers_a_warm_tool_within_the_floor_and_drops_a_load_that_does_not_pay() {
        let policy = Policy::default();
        let engines = [
            engine("alpha", "big-a", "beastly"),
            engine("beta", "big-b", "beastly"),
        ];
        // Alpha is cold and slow to load (200 s): nothing else would fit in the window.
        let history = ScoreBoard::from_scores(vec![
            Score {
                load_secs: Some(200),
                ..review(
                    "alpha/big-a",
                    "code-change@ferryman",
                    "beastly",
                    1.0,
                    None,
                    now(),
                )
            },
            Score {
                load_secs: Some(5),
                ..review(
                    "beta/big-b",
                    "code-change@ferryman",
                    "beastly",
                    1.0,
                    None,
                    now(),
                )
            },
        ]);
        let job = BatchJob {
            id: "o1".into(),
            needs: needs(WorkKind::CodeChange, Size::Small),
            units: None,
        };
        // Alpha: 200 s to load + 120 s to run. Beta: 5 + 120. A 300 s window fits only beta.
        let window = Inputs {
            window_secs: 300.0,
            ..Inputs::default()
        };
        let picks = batch(
            &policy,
            &engines,
            "ferryman",
            std::slice::from_ref(&job),
            &window,
            &history,
            now(),
        );
        assert!(
            picks[0]
                .dropped
                .iter()
                .any(|why| why.starts_with("alpha/big-a")),
            "{:?}",
            picks[0].dropped
        );
        assert_eq!(picks[0].ranked[0].tool, "beta/big-b");

        // Warm alpha in a long window: its load is free, so it is ranked by the policy's order and beta follows.
        let warm = Inputs {
            loaded: vec!["alpha/big-a".into()],
            window_secs: 3600.0,
            ..Inputs::default()
        };
        let picks = batch(
            &policy,
            &engines,
            "ferryman",
            &[job],
            &warm,
            &history,
            now(),
        );
        assert!(picks[0].ranked[0].warm, "{:?}", picks[0].ranked);
        assert_eq!(picks[0].ranked[0].load_secs, 0.0);
    }

    #[test]
    fn batch_marks_a_tool_that_does_not_fit_the_free_vram_and_keeps_it_last() {
        let policy = Policy::default();
        let engines = [
            engine("alpha", "big-a", "beastly"),
            engine("beta", "big-b", "beastly"),
        ];
        let job = BatchJob {
            id: "o1".into(),
            needs: needs(WorkKind::CodeChange, Size::Small),
            units: None,
        };
        let inputs = Inputs {
            window_secs: 3600.0,
            free_vram_mb: Some(8_000),
            vram_mb: BTreeMap::from([("alpha/big-a".to_string(), 20_000)]),
            ..Inputs::default()
        };
        let picks = batch(
            &policy,
            &engines,
            "ferryman",
            &[job],
            &inputs,
            &ScoreBoard::default(),
            now(),
        );
        let ranked = &picks[0].ranked;
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].tool, "beta/big-b");
        assert!(!ranked[1].fits_vram && ranked[1].tool == "alpha/big-a");
    }

    #[test]
    fn expected_time_comes_from_seconds_per_unit_when_units_are_known() {
        let mut first = review("alpha/big-a", "docs@ferryman", "beastly", 1.0, None, now());
        first.wall_secs = Some(100);
        first.units_done = Some(10);
        let board = ScoreBoard::from_scores(vec![first]);
        assert!((board.expected_secs("alpha/big-a", "docs", Some(50)) - 500.0).abs() < 1e-9);
        assert!((board.expected_secs("alpha/big-a", "docs", None) - 100.0).abs() < 1e-9);
        assert_eq!(board.expected_secs("never/seen", "docs", None), 0.0);
    }
}
