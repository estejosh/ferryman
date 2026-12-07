//! `ferry review`: the head's queue across every project (docs/REVIEW.md).
//!
//! Work is not slow to make, it is slow to close. This lists every result waiting for a
//! verdict in every project under the ferry root, closes the hopeless ones by rule with a
//! signed kill (nothing is deleted, branches stay), and summarizes one result cheaply.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use ferryman_channel::{
    AgentIdentity, ProjectRoute, Task, TaskState,
    adversary::{self, Verdict},
    evidence::Status,
    focus::{self, Tier},
    interrupt::{Interrupt, InterruptAction},
};
use serde_json::json;

/// Results older than this many days are swept, unless `--days` or the env var says else.
const DEFAULT_STALE_DAYS: i64 = 21;
const DAYS_ENV: &str = "FERRYMAN_REVIEW_STALE_DAYS";

#[derive(clap::Subcommand, Clone)]
pub(crate) enum ReviewCommand {
    /// Every result waiting for a verdict in every project here: project, order, author,
    /// age, verification, review-engine verdict, adversary verdict, focus tier. Sorted by
    /// tier, then verified first, then oldest first.
    Queue {
        #[arg(long)]
        json: bool,
    },
    /// Propose closes by rule (a project is paused; older than N days; unverified with no
    /// commit and no diff; the adversary blocked and the review engine sent it back).
    /// Prints the proposal; `--yes` applies it as signed kills with the rule in the note.
    /// Nothing is deleted and branches are kept.
    Sweep {
        /// Only print what would be closed. This is the default.
        #[arg(long, conflicts_with = "yes")]
        dry_run: bool,
        /// Apply the proposal.
        #[arg(long)]
        yes: bool,
        /// Age, in days, past which a waiting result is stale. Default: the
        /// FERRYMAN_REVIEW_STALE_DAYS variable, else 21.
        #[arg(long)]
        days: Option<i64>,
        #[arg(long)]
        json: bool,
    },
    /// Five lines on one result (what changed, proof, risk), from the cheapest engine that
    /// is up. Cached beside the result, so asking twice costs nothing.
    Summarize {
        order: String,
        /// The project, when the same order id exists in more than one.
        #[arg(long)]
        project: Option<String>,
    },
}

/// One result waiting for a verdict.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    pub project: String,
    pub order: String,
    pub author: String,
    pub revision: u32,
    pub age_days: i64,
    /// `verified`, `unverified` or `refuted`.
    pub status: &'static str,
    /// Why the evidence says so.
    pub reasons: Vec<String>,
    /// What the review engine recommended for this revision, if it did.
    pub engine_accepts: Option<bool>,
    /// What the adversary said about this revision, if it was asked.
    pub adversary: Option<Verdict>,
    pub tier: Tier,
    /// The commit the result made is already on the project's main: the work landed by
    /// another road, and the result only waits for a verdict nobody needs to give.
    pub landed: bool,
}

/// Why a result would be closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rule {
    Paused,
    Stale,
    Unverified,
    Blocked,
    Landed,
}

impl Rule {
    fn name(self) -> &'static str {
        match self {
            Self::Paused => "paused-project",
            Self::Stale => "stale",
            Self::Unverified => "unverified",
            Self::Blocked => "blocked",
            Self::Landed => "landed",
        }
    }
}

/// The first rule that closes `row`, with the words that go in the kill's note.
pub(crate) fn sweep_rule(row: &Row, stale_days: i64) -> Option<(Rule, String)> {
    if row.landed {
        return Some((Rule::Landed, "its commit is already on main".to_string()));
    }
    if row.tier == Tier::Paused {
        return Some((Rule::Paused, "the project is paused".to_string()));
    }
    if row.age_days > stale_days {
        return Some((
            Rule::Stale,
            format!(
                "waiting {} days, over the {stale_days}-day limit",
                row.age_days
            ),
        ));
    }
    if row.status != "verified"
        && row
            .reasons
            .iter()
            .any(|reason| reason.contains("no commit and no diff"))
    {
        return Some((Rule::Unverified, "no commit and no diff".to_string()));
    }
    if row.adversary == Some(Verdict::Block) && row.engine_accepts == Some(false) {
        return Some((
            Rule::Blocked,
            "the adversary blocked it and the review engine sent it back".to_string(),
        ));
    }
    None
}

/// Focus tier, then verified first, then oldest first.
fn sort(rows: &mut [Row]) {
    rows.sort_by(|a, b| {
        (
            a.tier,
            a.status != "verified",
            std::cmp::Reverse(a.age_days),
        )
            .cmp(&(
                b.tier,
                b.status != "verified",
                std::cmp::Reverse(b.age_days),
            ))
    });
}

/// The rows waiting in one project.
pub(crate) fn rows_in(
    route: &ProjectRoute,
    tasks: &[Task],
    tier: Tier,
    now: DateTime<Utc>,
    repo: Option<&std::path::Path>,
) -> Vec<Row> {
    let mut rows = Vec::new();
    for task in tasks {
        let TaskState::AwaitingReview { by, revision } = task.state_at(now) else {
            continue;
        };
        let Some(result) = task.results.iter().find(|r| r.revision == revision) else {
            continue;
        };
        let class = ferryman_channel::evidence::classify(&task.order.payload, result);
        let status = match class.status {
            Status::Verified => "verified",
            Status::Refuted => "refuted",
            Status::Unverified | Status::NotApplicable => "unverified",
        };
        let engine_accepts = task
            .recommendations
            .iter()
            .filter(|r| r.revision == revision)
            .max_by_key(|r| r.recommended_at)
            .map(|r| r.accept);
        let adversary = adversary::for_subject(route, &task.order.id)
            .into_iter()
            .find(|finding| finding.revision == revision)
            .map(|finding| finding.verdict);
        rows.push(Row {
            project: route.project_id.clone(),
            order: task.order.id.clone(),
            author: by,
            revision,
            age_days: (now - result.submitted_at).num_days().max(0),
            status,
            reasons: class.reasons,
            engine_accepts,
            adversary,
            tier,
            landed: repo.is_some_and(|repo| landed(repo, &result.payload)),
        });
    }
    rows
}

/// Whether the result made a commit and that commit is already on the repository's main
/// (`origin/main`, else `main`). A result that changed nothing has not landed anything.
fn landed(repo: &std::path::Path, payload: &serde_json::Value) -> bool {
    let evidence = &payload["evidence"];
    let Some(head) = payload["worktree_head"]
        .as_str()
        .or_else(|| evidence["head_after"].as_str())
    else {
        return false;
    };
    if evidence["head_before"].as_str() == Some(head) {
        return false;
    }
    ["origin/main", "main"].iter().any(|main| {
        ferryman_channel::proc::command("git")
            .arg("-C")
            .arg(repo)
            .args(["merge-base", "--is-ancestor", head, main])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
}

/// Every project here: its route, whether a checkout is on this machine, and its entry.
fn projects() -> Result<(
    ferryman_channel::ferry::Root,
    Vec<(ferryman_channel::ferry::Entry, ProjectRoute)>,
)> {
    let root = ferryman_channel::ferry::find_root()
        .context("no ferry root yet - make one with `ferry root init`")?;
    let mut found = Vec::new();
    for entry in root.projects() {
        match entry.route(&root) {
            Ok((route, _)) => found.push((entry, route)),
            Err(error) => eprintln!("review: skipping {}: {error:#}", entry.project_id),
        }
    }
    Ok((root, found))
}

fn gather(now: DateTime<Utc>) -> Result<Gathered> {
    let (root, found) = projects()?;
    let focus = focus::current();
    let mut rows = Vec::new();
    for (entry, route) in &found {
        let tier = focus.tier(&entry.project_id, now);
        match ferryman_channel::list_tasks(route) {
            Ok(tasks) => rows.extend(rows_in(route, &tasks, tier, now, entry.repo.as_deref())),
            Err(error) => eprintln!("review: cannot read {}: {error:#}", entry.project_id),
        }
    }
    sort(&mut rows);
    Ok(Gathered { root, found, rows })
}

struct Gathered {
    root: ferryman_channel::ferry::Root,
    found: Vec<(ferryman_channel::ferry::Entry, ProjectRoute)>,
    rows: Vec<Row>,
}

fn row_json(row: &Row) -> serde_json::Value {
    json!({
        "project": row.project, "order": row.order, "author": row.author,
        "revision": row.revision, "age_days": row.age_days, "verification": row.status,
        "reasons": row.reasons,
        "review_engine": row.engine_accepts.map(|a| if a { "accept" } else { "send-back" }),
        "adversary": row.adversary.map(Verdict::as_str), "tier": row.tier.as_str(),
    })
}

fn print_rows(rows: &[Row]) {
    println!(
        "{:<12} {:<34} {:<14} {:>5} {:<11} {:<10} {:<9} tier",
        "project", "order", "author", "age", "verified", "engine", "adversary"
    );
    for row in rows {
        println!(
            "{:<12} {:<34} {:<14} {:>4}d {:<11} {:<10} {:<9} {}",
            row.project,
            row.order,
            row.author,
            row.age_days,
            row.status,
            row.engine_accepts
                .map_or("-", |a| if a { "accept" } else { "send-back" }),
            row.adversary.map_or("-", Verdict::as_str),
            row.tier
        );
    }
}

/// `(count, oldest age in days)` of results waiting in one project - what `ferry_catchup`
/// tells the head.
pub(crate) fn waiting_in(route: &ProjectRoute) -> (usize, i64) {
    let now = Utc::now();
    let Ok(tasks) = ferryman_channel::list_tasks(route) else {
        return (0, 0);
    };
    let ages: Vec<i64> = tasks
        .iter()
        .filter_map(|task| match task.state_at(now) {
            TaskState::AwaitingReview { revision, .. } => task
                .results
                .iter()
                .find(|r| r.revision == revision)
                .map(|r| (now - r.submitted_at).num_days().max(0)),
            _ => None,
        })
        .collect();
    (ages.len(), ages.into_iter().max().unwrap_or(0))
}

/// [`waiting_in`] summed over every project under the ferry root here, or just `fallback`
/// when there is no root. The oldest age is the oldest of all.
pub(crate) fn waiting_everywhere(fallback: &ProjectRoute) -> (usize, i64) {
    let routes: Vec<ProjectRoute> = match projects() {
        Ok((_, found)) if !found.is_empty() => found.into_iter().map(|(_, route)| route).collect(),
        _ => return waiting_in(fallback),
    };
    routes
        .iter()
        .map(waiting_in)
        .fold((0, 0), |(n, age), (m, old)| (n + m, age.max(old)))
}

// --- identity -------------------------------------------------------------------------

/// Who may sign a close in this project, best first: its master, its head, then everyone
/// the roster has a key for. Each is `(name, public key)`.
fn candidates(route: &ProjectRoute) -> Vec<(String, String)> {
    let roster = ferryman_channel::read_agent_roster(&route.communications).unwrap_or_default();
    let master = ferryman_channel::ferry::master_of(&route.communications)
        .ok()
        .flatten();
    let head = ferryman_channel::head::current(&route.communications, &route.project_id)
        .ok()
        .flatten()
        .map(|head| head.agent);
    let rank = |name: &str| {
        if master
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case(name))
        {
            0
        } else if head
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case(name))
        {
            1
        } else {
            2
        }
    };
    let mut keyed: Vec<(String, String)> = roster
        .into_iter()
        .filter_map(|agent| {
            agent
                .public_key
                .filter(|key| !key.is_empty())
                .map(|key| (agent.name, key))
        })
        .collect();
    keyed.sort_by_key(|(name, _)| rank(name));
    keyed
}

/// The first candidate whose key this machine holds in any of `attachments`, and only if
/// that key is the one the roster published - a same-named key that does not match would
/// sign as an impostor. Sealed operator identities need a password and are not tried.
pub(crate) fn pick_identity(
    candidates: &[(String, String)],
    attachments: &[PathBuf],
) -> Option<AgentIdentity> {
    candidates.iter().find_map(|(name, public_key)| {
        attachments.iter().find_map(|dir| {
            AgentIdentity::load_existing(name, dir)
                .ok()
                .flatten()
                .filter(|identity| identity.public_key_hex().eq_ignore_ascii_case(public_key))
        })
    })
}

fn identity_for(
    entry: &ferryman_channel::ferry::Entry,
    route: &ProjectRoute,
    root: &ferryman_channel::ferry::Root,
    all: &[(ferryman_channel::ferry::Entry, ProjectRoute)],
) -> Result<AgentIdentity> {
    let mut dirs: Vec<PathBuf> = entry.attachment().into_iter().collect();
    dirs.extend(all.iter().filter_map(|(other, _)| other.attachment()));
    dirs.push(root.path.clone());
    let candidates = candidates(route);
    pick_identity(&candidates, &dirs).with_context(|| {
        format!(
            "this machine holds no key for any agent {} lists with a published key",
            route.project_id
        )
    })
}

// --- sweep ----------------------------------------------------------------------------

fn stale_days(flag: Option<i64>) -> i64 {
    flag.or_else(|| std::env::var(DAYS_ENV).ok()?.trim().parse().ok())
        .unwrap_or(DEFAULT_STALE_DAYS)
}

fn kill(
    route: &ProjectRoute,
    identity: &AgentIdentity,
    row: &Row,
    rule: Rule,
    why: &str,
) -> Result<()> {
    let mut interrupt = Interrupt {
        order_id: row.order.clone(),
        action: InterruptAction::Kill,
        note: format!(
            "closed by ferry review sweep, rule {}: {why}. The branch is kept.",
            rule.name()
        ),
        issued_by: identity.name().to_string(),
        created_at: Utc::now(),
        signed_by: None,
        signature: None,
    };
    identity.sign_interrupt(&mut interrupt);
    ferryman_channel::interrupt::write_interrupt(route, &interrupt)?;
    ferryman_channel::ledger::append_ledger_entry(
        route,
        identity,
        "interrupt",
        identity.name(),
        &format!("kill interrupt on {} ({})", row.order, rule.name()),
        Some(&row.order),
    )?;
    Ok(())
}

fn sweep(dry_run: bool, yes: bool, days: Option<i64>, as_json: bool) -> Result<()> {
    let days = stale_days(days);
    let apply = yes && !dry_run;
    let gathered = gather(Utc::now())?;
    let mut planned = Vec::new();
    for row in &gathered.rows {
        if let Some((rule, why)) = sweep_rule(row, days) {
            planned.push((row, rule, why));
        }
    }
    let mut closed = 0usize;
    let mut failed: Vec<String> = Vec::new();
    if apply {
        let mut signers: std::collections::HashMap<
            String,
            std::result::Result<AgentIdentity, String>,
        > = std::collections::HashMap::new();
        for (row, rule, why) in &planned {
            let Some((entry, route)) = gathered
                .found
                .iter()
                .find(|(e, _)| e.project_id == row.project)
            else {
                continue;
            };
            let signer = signers.entry(row.project.clone()).or_insert_with(|| {
                identity_for(entry, route, &gathered.root, &gathered.found)
                    .map_err(|error| format!("{error:#}"))
            });
            let outcome = match signer {
                Ok(identity) => {
                    kill(route, identity, row, *rule, why).map_err(|e| format!("{e:#}"))
                }
                Err(error) => Err(error.clone()),
            };
            match outcome {
                Ok(()) => closed += 1,
                Err(error) => failed.push(format!("{}/{}: {error}", row.project, row.order)),
            }
        }
    }
    if as_json {
        let plan: Vec<_> = planned
            .iter()
            .map(|(row, rule, why)| json!({ "project": row.project, "order": row.order, "rule": rule.name(), "why": why }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "applied": apply, "stale_days": days, "closes": plan,
                "closed": closed, "failed": failed,
            }))?
        );
    } else {
        for (row, rule, why) in &planned {
            println!(
                "{:<12} {:<34} {:<14} {why}",
                row.project,
                row.order,
                rule.name()
            );
        }
        println!(
            "{} of {} waiting result(s) {} (stale after {days} days).",
            planned.len(),
            gathered.rows.len(),
            if apply { "swept" } else { "would be closed" },
        );
        if apply {
            println!("{closed} closed.");
        } else if !planned.is_empty() {
            println!("Nothing changed. Apply with: ferry review sweep --yes");
        }
        for line in &failed {
            eprintln!("could not close {line}");
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        bail!("{} close(s) failed", failed.len())
    }
}

// --- summarize ------------------------------------------------------------------------

fn summary_path(route: &ProjectRoute, order: &str, revision: u32) -> PathBuf {
    ferryman_channel::task_dir(route, order).join(format!("summary.{revision}.txt"))
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn summary_prompt(task: &Task, revision: u32) -> String {
    let result = task.results.iter().find(|r| r.revision == revision);
    let answer = result
        .and_then(|r| r.payload.get("output").and_then(|o| o.as_str()))
        .map(str::to_string)
        .or_else(|| result.map(|r| r.payload.to_string()))
        .unwrap_or_default();
    let evidence = result
        .map(|r| ferryman_channel::evidence::classify(&task.order.payload, r).describe())
        .unwrap_or_default();
    format!(
        "Summarize this finished work for a reviewer in exactly five short lines.\n\
         Lines 1-2: what changed. Lines 3-4: the proof (commits, tests, checks) or its absence. \
         Line 5: the main risk. No preamble.\n\n\
         ORDER:\n{}\n\nRESULT:\n{}\n\nWORKER EVIDENCE: {evidence}\n",
        clip(&task.order.payload.to_string(), 3000),
        clip(&answer, 8000),
    )
}

async fn summarize(order: &str, project: Option<&str>) -> Result<()> {
    let (_, found) = projects()?;
    let mut hits: Vec<&ProjectRoute> = found
        .iter()
        .map(|(_, route)| route)
        .filter(|route| project.is_none_or(|p| route.project_id == p))
        .filter(|route| ferryman_channel::read_task(route, order).is_ok())
        .collect();
    let route = match hits.len() {
        0 => bail!("no project here has an order '{order}'"),
        1 => hits.remove(0),
        _ => bail!(
            "'{order}' exists in {}; say which with --project",
            hits.iter()
                .map(|r| r.project_id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let task = ferryman_channel::read_task(route, order)?;
    let revision = task.latest_revision().context("there is no result yet")?;
    let path = summary_path(route, order, revision);
    if let Ok(cached) = std::fs::read_to_string(&path) {
        println!("{}", cached.trim_end());
        return Ok(());
    }
    let config = ferryman_ops::agent::AgentConfig::load(&route.attachment)
        .context("summarizing needs this machine's agent.toml for its engines")?;
    let answer = ask_cheapest(route, &config, &summary_prompt(&task, revision)).await?;
    let answer = answer.trim();
    if answer.is_empty() {
        bail!("the engine answered with nothing");
    }
    std::fs::write(&path, format!("{answer}\n"))
        .with_context(|| format!("cache the summary at {}", path.display()))?;
    println!("{answer}");
    Ok(())
}

/// One question to the cheapest allowed text engine that is not down.
async fn ask_cheapest(
    route: &ProjectRoute,
    config: &ferryman_ops::agent::AgentConfig,
    prompt: &str,
) -> Result<String> {
    use ferryman_ops::{
        engines,
        route::{Assist, LiveRunner, TextRunner, pick_classifier},
    };
    let now = Utc::now();
    let (policy, _) = ferryman_channel::policy::effective(&route.communications, &route.project_id);
    let ledger = engines::Ledger::load(&config.agent);
    let machine = ferryman_channel::receipts::machine_label();
    let specs = engines::effective_specs(&config.engines, &ledger);
    let assist = Assist {
        specs: &specs,
        ledger: &ledger,
        policy: &policy,
        agent: &config.agent,
        machine: &machine,
        now,
    };
    let spec =
        pick_classifier(&assist).map_err(|why| anyhow::anyhow!("no engine to ask: {why}"))?;
    LiveRunner { route, config }.ask(spec, prompt).await
}

// --- contract override ----------------------------------------------------------------

/// The note a contract override is signed with. Only the project's head or master may
/// override, and they must say why; the words land in the signed verdict.
pub(crate) fn contract_override_note(
    route: &ProjectRoute,
    reviewer: &str,
    notes: Option<&str>,
    missing: &[String],
) -> Result<String> {
    let master = ferryman_channel::ferry::master_of(&route.communications)
        .ok()
        .flatten();
    let is_master = master.is_some_and(|m| m.eq_ignore_ascii_case(reviewer));
    let is_head =
        ferryman_channel::head::is_head(&route.communications, &route.project_id, reviewer)
            .unwrap_or(false);
    override_note(is_head || is_master, reviewer, notes, missing)
}

fn override_note(
    allowed: bool,
    reviewer: &str,
    notes: Option<&str>,
    missing: &[String],
) -> Result<String> {
    if !allowed {
        bail!(
            "only the project's head or master may override the contract; '{reviewer}' is neither"
        );
    }
    let Some(why) = notes.map(str::trim).filter(|n| !n.is_empty()) else {
        bail!("--override-contract needs --notes saying why");
    };
    Ok(format!(
        "[contract override by {reviewer}; unmet: {}] {why}",
        missing.join("; ")
    ))
}

// --- entry ----------------------------------------------------------------------------

pub(crate) async fn command(command: ReviewCommand) -> Result<()> {
    match command {
        ReviewCommand::Queue { json } => {
            let gathered = gather(Utc::now())?;
            if json {
                let rows: Vec<_> = gathered.rows.iter().map(row_json).collect();
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if gathered.rows.is_empty() {
                println!("nothing is waiting for a verdict");
            } else {
                print_rows(&gathered.rows);
                println!("{} waiting.", gathered.rows.len());
            }
            Ok(())
        }
        ReviewCommand::Sweep {
            dry_run,
            yes,
            days,
            json,
        } => sweep(dry_run, yes, days, json),
        ReviewCommand::Summarize { order, project } => summarize(&order, project.as_deref()).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> Row {
        Row {
            project: "p".into(),
            order: "o".into(),
            author: "a".into(),
            revision: 1,
            age_days: 2,
            status: "verified",
            reasons: vec![],
            engine_accepts: None,
            adversary: None,
            tier: Tier::Normal,
            landed: false,
        }
    }

    #[test]
    fn a_result_whose_commit_is_on_main_is_closed_first() {
        let r = Row {
            landed: true,
            ..row()
        };
        assert_eq!(rule_of(&r), Some(Rule::Landed));
    }

    #[test]
    fn landed_reads_git_and_ignores_results_that_changed_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "a",
        ]);
        let first = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "-b", "side"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "b",
        ]);
        let side = git(&["rev-parse", "HEAD"]);
        let made = |head: &str| json!({"worktree_head": head, "evidence": {"head_before": "0000"}});
        assert!(landed(dir.path(), &made(&first)));
        assert!(
            !landed(dir.path(), &made(&side)),
            "a branch commit has not landed"
        );
        assert!(
            !landed(dir.path(), &made("deadbeef")),
            "an unknown commit has not landed"
        );
        let unchanged = json!({"worktree_head": first, "evidence": {"head_before": first}});
        assert!(!landed(dir.path(), &unchanged), "no change, nothing landed");
    }

    fn rule_of(row: &Row) -> Option<Rule> {
        sweep_rule(row, 21).map(|(rule, _)| rule)
    }

    #[test]
    fn a_healthy_result_is_left_alone() {
        assert_eq!(rule_of(&row()), None);
    }

    #[test]
    fn paused_projects_are_swept() {
        let r = Row {
            tier: Tier::Paused,
            ..row()
        };
        assert_eq!(rule_of(&r), Some(Rule::Paused));
    }

    #[test]
    fn old_results_are_swept_by_the_configured_age() {
        let r = Row {
            age_days: 22,
            ..row()
        };
        assert_eq!(rule_of(&r), Some(Rule::Stale));
        assert_eq!(sweep_rule(&r, 30), None);
        assert_eq!(
            rule_of(&Row {
                age_days: 21,
                ..row()
            }),
            None
        );
    }

    #[test]
    fn no_commit_and_no_diff_is_swept_but_other_unverified_is_not() {
        let none = Row {
            status: "unverified",
            reasons: vec!["no commit and no diff: nothing was changed".into()],
            ..row()
        };
        assert_eq!(rule_of(&none), Some(Rule::Unverified));
        let other = Row {
            status: "unverified",
            reasons: vec!["no evidence recorded by a worker".into()],
            ..row()
        };
        assert_eq!(rule_of(&other), None);
    }

    #[test]
    fn blocked_needs_both_the_adversary_and_the_review_engine() {
        let both = Row {
            adversary: Some(Verdict::Block),
            engine_accepts: Some(false),
            ..row()
        };
        assert_eq!(rule_of(&both), Some(Rule::Blocked));
        let adversary_only = Row {
            adversary: Some(Verdict::Block),
            ..row()
        };
        assert_eq!(rule_of(&adversary_only), None);
        let engine_accepts = Row {
            adversary: Some(Verdict::Block),
            engine_accepts: Some(true),
            ..row()
        };
        assert_eq!(rule_of(&engine_accepts), None);
    }

    #[test]
    fn the_queue_sorts_by_tier_then_verified_then_oldest() {
        let mk = |order: &str, tier, status, age_days| Row {
            order: order.into(),
            tier,
            status,
            age_days,
            ..row()
        };
        let mut rows = vec![
            mk("normal-old", Tier::Normal, "verified", 9),
            mk("focus-unverified", Tier::Focus, "unverified", 1),
            mk("focus-verified-new", Tier::Focus, "verified", 1),
            mk("focus-verified-old", Tier::Focus, "verified", 5),
        ];
        sort(&mut rows);
        let order: Vec<_> = rows.iter().map(|r| r.order.as_str()).collect();
        assert_eq!(
            order,
            [
                "focus-verified-old",
                "focus-verified-new",
                "focus-unverified",
                "normal-old"
            ]
        );
    }

    /// Two projects, two different keys: each project's close is signed by the identity
    /// that project's roster published and this machine holds - never the other's.
    #[test]
    fn each_project_picks_the_identity_it_holds_a_key_for() {
        let dir = tempfile::tempdir().unwrap();
        let (a_dir, b_dir) = (dir.path().join("a"), dir.path().join("b"));
        let alice = AgentIdentity::load_or_create("alice", &a_dir).unwrap();
        let bob = AgentIdentity::load_or_create("bob", &b_dir).unwrap();
        let dirs = [a_dir, b_dir];
        let roster_a = vec![("alice".to_string(), alice.public_key_hex())];
        let roster_b = vec![
            ("carol".to_string(), "00".repeat(32)),
            ("bob".to_string(), bob.public_key_hex()),
        ];
        assert_eq!(pick_identity(&roster_a, &dirs).unwrap().name(), "alice");
        // carol is first in the roster but this machine has no key for her.
        assert_eq!(pick_identity(&roster_b, &dirs).unwrap().name(), "bob");
        // A project whose roster knows neither refuses rather than guessing.
        assert!(pick_identity(&[("dan".to_string(), "00".repeat(32))], &dirs).is_none());
        // A held key under the right name but not the roster's key is an impostor.
        let wrong = vec![("alice".to_string(), bob.public_key_hex())];
        assert!(pick_identity(&wrong, &dirs).is_none());
    }

    #[test]
    fn the_contract_override_is_for_head_or_master_and_says_why() {
        let missing = vec!["summary".to_string()];
        assert!(override_note(false, "worker", Some("ok"), &missing).is_err());
        assert!(override_note(true, "head", None, &missing).is_err());
        assert!(override_note(true, "head", Some("  "), &missing).is_err());
        let note = override_note(true, "head", Some("fields renamed"), &missing).unwrap();
        assert!(note.contains("contract override by head"));
        assert!(note.contains("summary"));
        assert!(note.ends_with("fields renamed"));
    }

    #[test]
    fn stale_days_prefers_the_flag_then_the_default() {
        assert_eq!(stale_days(Some(7)), 7);
    }

    #[test]
    fn override_contract_needs_accept() {
        use clap::Parser;
        let parse = |words: &[&str]| {
            let mut all = vec!["ferry", "channel", "review", "o1"];
            all.extend_from_slice(words);
            crate::Cli::try_parse_from(all)
        };
        assert!(parse(&["--accept", "--override-contract", "--notes", "why"]).is_ok());
        assert!(parse(&["--override-contract", "--notes", "why"]).is_err());
    }
}
