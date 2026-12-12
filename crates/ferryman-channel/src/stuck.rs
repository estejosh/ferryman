//! An order nobody can claim never goes silent.
//!
//! Twerp's build report was issued on 3 Nov to a machine and sat "Offered" for 22 days. The
//! issuer heard nothing and neither did the operator. The causes were all checkable at the
//! time: nothing served the project on that machine, no repository was attached there, the
//! order was addressed to a retired identity, and no live transport carried the channel
//! there.
//!
//! This is the watcher that says so. A worker runs it on every pass, with no model: an order
//! still unclaimed after `stuck_after` (urgent ones sooner) gets its checks, in order. Every
//! check that fails is named. The issuer gets one message in the channel saying which checks
//! failed and what to do, and the operator gets one notice. Nothing repeats until the set of
//! failing checks changes: the first worker to write the record for a cause says it, and
//! later passes (on any machine, the record is in the channel) stay quiet.
//!
//! One mechanical fix: an order addressed to a retired identity, or to a machine with no live
//! worker, is re-offered to a live worker that serves the project (on the same machine when
//! there is one), when the watching identity may do that (the order's issuer or the project's
//! master). A hardware action stays with its machine. Anything else is answered "no one can
//! do this" with the reasons, and left with the head.
//!
//! What cannot be seen from here is not counted as a failure. A repository and an engine are
//! checked only on the machine doing the watching; for another machine they are unknown.

use std::{collections::BTreeMap, fs, fs::OpenOptions, io::Write, path::PathBuf};

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    AgentIdentity, Message, Priority, ProjectRoute, SignatureCheck, Task, TaskState, notices,
    offer, receipts,
};

/// How long an unclaimed order may wait before it is diagnosed. Overridden by the config key
/// `stuck_after_secs`.
pub const DEFAULT_STUCK_AFTER_SECS: i64 = 15 * 60;

/// One check, in the order they are made. Each is a fact about the channel or this machine,
/// not a guess about why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    /// The addressee is revoked: it will never claim the order.
    Retired,
    /// The addressee is not an identity or machine on this channel.
    Unknown,
    /// No live worker on the addressed machine serves this project.
    NoServingAgent,
    /// Nothing from the addressed machine has reached this channel lately.
    NoTransport,
    /// This machine has no repository for the project. Only checked on this machine.
    NoRepository,
    /// Every engine on this machine is out of credit. Only checked on this machine.
    NoEngine,
}

impl Check {
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Check::Retired => "retired",
            Check::Unknown => "unknown",
            Check::NoServingAgent => "no-serving-agent",
            Check::NoTransport => "no-transport",
            Check::NoRepository => "no-repository",
            Check::NoEngine => "no-engine",
        }
    }

    /// What is wrong, in a sentence.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Check::Retired => "the addressee is retired (revoked), so it will never claim this",
            Check::Unknown => "the addressee is not an identity or machine on this channel",
            Check::NoServingAgent => {
                "no live worker on the addressed machine is serving this project"
            }
            Check::NoTransport => {
                "nothing from the addressed machine has reached this channel recently"
            }
            Check::NoRepository => "this machine has no repository attached for this project",
            Check::NoEngine => "every engine on this machine is out of credit",
        }
    }

    /// What to do about it.
    #[must_use]
    pub fn fix(self) -> &'static str {
        match self {
            Check::Retired => "the master re-offers it to a live identity",
            Check::Unknown => "address it to a name on the roster, or the master re-offers it",
            Check::NoServingAgent => "start a worker for this project on that machine",
            Check::NoTransport => "check the sync or Git transport to that machine",
            Check::NoRepository => "attach the repository on that machine",
            Check::NoEngine => "check the engines on that machine, or unblock one",
        }
    }
}

/// What the checks read. Built by [`facts`]; `diagnose` is pure over it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    pub retired: bool,
    pub known: bool,
    /// A live, verified worker on the addressed machine that is not revoked, preferring the
    /// addressee itself.
    pub serving_agent: Option<String>,
    /// A live, verified worker on any machine that serves this project and is not revoked.
    pub any_worker: Option<String>,
    /// Some verified, live presence from the addressed machine.
    pub machine_seen: bool,
    /// `None` when the machine is not this one.
    pub repository: Option<bool>,
    /// `None` when the machine is not this one, or there are no engines to judge.
    pub engine_up: Option<bool>,
}

/// The checks that fail, in order. Retired and unknown are one question: an identity that is
/// retired is not unknown, and reporting both would say the same thing twice.
#[must_use]
pub fn diagnose(facts: &Facts) -> Vec<Check> {
    let mut failed = Vec::new();
    if facts.retired {
        failed.push(Check::Retired);
    } else if !facts.known {
        failed.push(Check::Unknown);
    }
    if facts.serving_agent.is_none() {
        failed.push(Check::NoServingAgent);
    }
    if !facts.machine_seen {
        failed.push(Check::NoTransport);
    }
    if facts.repository == Some(false) {
        failed.push(Check::NoRepository);
    }
    if facts.engine_up == Some(false) {
        failed.push(Check::NoEngine);
    }
    failed
}

/// Read the facts for an order addressed to `addressee` (or to the queue, when `None`).
///
/// `here` describes this machine; its repository and engine are read only when the addressed
/// machine is this one.
///
/// # Errors
/// The channel's presence or roster cannot be read.
pub fn facts(
    route: &ProjectRoute,
    addressee: Option<&str>,
    here: &Here,
    now: DateTime<Utc>,
) -> Result<Facts> {
    let roster = match crate::read_agent_roster(&route.communications) {
        Ok(roster) if !roster.is_empty() => roster,
        _ => route.agents.clone(),
    };
    let presence = receipts::list_presence(route)?;
    let live = |p: &receipts::Presence| {
        now.signed_duration_since(p.seen_at)
            <= Duration::seconds(receipts::PRESENCE_ABSENT_AFTER_SECS)
    };
    let verified =
        |p: &receipts::Presence, c: &SignatureCheck| *c == SignatureCheck::Valid && live(p);
    // Live workers that are not revoked: the only ones that can claim.
    let workers: Vec<&receipts::Presence> = presence
        .iter()
        .filter(|(p, c)| verified(p, c))
        .filter(|(p, _)| !crate::master::is_revoked_in(&route.communications, &roster, &p.agent))
        .map(|(p, _)| p)
        .collect();
    let Some(addressee) = addressee else {
        // The queue: whoever picks it up first. Only whether anyone is there matters.
        return Ok(Facts {
            known: true,
            serving_agent: workers.first().map(|p| p.agent.clone()),
            any_worker: workers.first().map(|p| p.agent.clone()),
            machine_seen: !workers.is_empty(),
            repository: workers.is_empty().then_some(here.repository),
            engine_up: if workers.is_empty() {
                here.engine_up
            } else {
                None
            },
            ..Facts::default()
        });
    };
    let retired = crate::master::is_revoked_in(&route.communications, &roster, addressee);
    let known = roster
        .iter()
        .any(|agent| agent.name.eq_ignore_ascii_case(addressee))
        || presence.iter().any(|(p, _)| {
            p.agent.eq_ignore_ascii_case(addressee) || p.machine.eq_ignore_ascii_case(addressee)
        })
        || roster
            .iter()
            .any(|agent| crate::addressed_to(addressee, &agent.name));
    // The machine the addressee runs on: its presence's machine, or the name itself.
    let machine = presence
        .iter()
        .find(|(p, _)| p.agent.eq_ignore_ascii_case(addressee))
        .map(|(p, _)| p.machine.clone())
        .unwrap_or_else(|| addressee.to_string());
    let on_machine: Vec<&receipts::Presence> = workers
        .iter()
        .copied()
        .filter(|p| p.machine.eq_ignore_ascii_case(&machine))
        .collect();
    let serving_agent = on_machine
        .iter()
        .find(|p| p.agent.eq_ignore_ascii_case(addressee))
        .or(on_machine.first())
        .map(|p| p.agent.clone());
    let machine_seen = presence
        .iter()
        .any(|(p, c)| verified(p, c) && p.machine.eq_ignore_ascii_case(&machine));
    let here_machine = machine.eq_ignore_ascii_case(here.machine);
    Ok(Facts {
        retired,
        known,
        serving_agent,
        any_worker: workers.first().map(|p| p.agent.clone()),
        machine_seen,
        repository: here_machine.then_some(here.repository),
        engine_up: if here_machine { here.engine_up } else { None },
    })
}

/// This machine, as the watcher sees it: its label, whether it has a repository for the
/// project, and whether any engine is still usable (`None` when there are none to judge).
#[derive(Debug, Clone, Copy)]
pub struct Here<'a> {
    pub machine: &'a str,
    pub repository: bool,
    pub engine_up: Option<bool>,
}

/// One order the watcher diagnosed this pass.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub order_id: String,
    pub causes: Vec<Check>,
    /// Set when the order was re-offered to a live worker.
    pub reoffered_to: Option<String>,
    /// Whether the issuer's message was written.
    pub told_issuer: bool,
    /// The operator's notice. The caller submits it (`notices::submit`).
    pub notice: notices::Notice,
}

fn record_path(route: &ProjectRoute, order_id: &str, key: &str) -> PathBuf {
    route
        .communications
        .join("stuck")
        .join(format!("{order_id}.{key}.json"))
}

/// Write the cause record if it is not there. False when another pass (here or elsewhere, via
/// the channel) already wrote it.
fn claim_record(route: &ProjectRoute, order_id: &str, key: &str) -> Result<bool> {
    let path = record_path(route, order_id, key);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            file.write_all(key.as_bytes())?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Diagnose every unclaimed order past its `stuck_after` (a quarter of it when urgent), and
/// report each new set of failing checks once.
///
pub fn watch(
    route: &ProjectRoute,
    identity: &AgentIdentity,
    here: &Here,
    stuck_after_secs: i64,
    tasks: &[Task],
    now: DateTime<Utc>,
) -> Vec<Report> {
    let people = crate::people(route);
    let mut reports = Vec::new();
    let mut messages: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();
    for task in tasks {
        if !matches!(task.state(), TaskState::Open | TaskState::Offered { .. }) {
            continue;
        }
        let urgent = task.order.effective_priority(&people) == Priority::High;
        let limit = if urgent {
            stuck_after_secs / 4
        } else {
            stuck_after_secs
        };
        if now.signed_duration_since(task.order.created_at) < Duration::seconds(limit) {
            continue;
        }
        if !crate::dependencies_satisfied(route, &task.order).unwrap_or(false) {
            continue;
        }
        let order_id = task.order.id.clone();
        let addressee = task.assignee().map(str::to_owned);
        let Ok(found) = facts(route, addressee.as_deref(), here, now) else {
            continue;
        };
        let causes = diagnose(&found);
        if causes.is_empty() {
            continue;
        }
        let key = causes
            .iter()
            .map(|cause| cause.key())
            .collect::<Vec<_>>()
            .join("+");
        match claim_record(route, &order_id, &key) {
            Ok(true) => {}
            _ => continue,
        }
        // The one mechanical fix: a retired addressee's order goes to the live worker serving
        // the project on that machine; an order for a machine nobody serves goes to any live
        // worker that serves the project, unless it is hardware, which only its machine does.
        // Only when this identity may hand it over.
        let mut reoffered_to = None;
        let target = if found.retired {
            found.serving_agent.as_deref()
        } else if addressee.is_some()
            && found.serving_agent.is_none()
            && crate::hardware::matched(&task.order).is_empty()
        {
            found.any_worker.as_deref()
        } else {
            None
        };
        if let Some(serving) = target
            && offer::may_offer(route, &task.order.issued_by, identity.name())
            && offer::reoffer(
                route,
                &order_id,
                Some(serving),
                &format!(
                    "{} {}; {serving} serves this project",
                    addressee.clone().unwrap_or_default(),
                    if found.retired {
                        "is retired"
                    } else {
                        "has no live worker"
                    }
                ),
                identity,
            )
            .is_ok()
        {
            reoffered_to = Some(serving.to_owned());
        }
        let age = now.signed_duration_since(task.order.created_at);
        let lines: Vec<String> = causes
            .iter()
            .map(|cause| format!("- {}. {}.", cause.reason(), capitalise(cause.fix())))
            .collect();
        let text = format!(
            "Order {order_id} has not been claimed after {}. Ferryman checked and found:\n{}\n{}",
            waited(age),
            lines.join("\n"),
            reoffered_to.as_deref().map_or_else(
                || "No one can do this now; it waits until the above is fixed.".to_string(),
                |to| format!("Re-offered to {to}, which serves this project.")
            )
        );
        messages
            .entry(task.order.issued_by.clone())
            .or_default()
            .push((reports.len(), text));
        reports.push(Report {
            order_id: order_id.clone(),
            causes: causes.clone(),
            reoffered_to,
            told_issuer: false,
            notice: notices::Notice {
                source: "ferryman-watch".into(),
                subject: format!("order {order_id}"),
                state: key,
                level: if urgent {
                    notices::Level::Urgent
                } else {
                    notices::Level::Act
                },
                text: format!(
                    "Order {order_id} unclaimed {}: {}",
                    waited(age),
                    causes
                        .iter()
                        .map(|c| c.reason())
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
                at: now,
            },
        });
    }
    for (issuer, entries) in messages {
        let text = if entries.len() == 1 {
            entries[0].1.clone()
        } else {
            let mut text = format!(
                "{} of your orders have not been claimed. Ferryman checked each:\n\n{}",
                entries.len(),
                entries
                    .iter()
                    .take(20)
                    .map(|(_, text)| text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n")
            );
            if entries.len() > 20 {
                text.push_str(&format!(
                    "\n\nAnd {} more; `ferry channel tasks` lists them.",
                    entries.len() - 20
                ));
            }
            text
        };
        let sent = tell(route, identity, &issuer, &text);
        for (index, _) in entries {
            reports[index].told_issuer = sent;
        }
    }
    reports
}

fn waited(age: Duration) -> String {
    let (n, unit) = if age < Duration::hours(2) {
        (age.num_minutes(), "minute")
    } else if age < Duration::days(2) {
        (age.num_hours(), "hour")
    } else {
        (age.num_days(), "day")
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

fn capitalise(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// A signed message in the channel, from this identity to `to`. False if it could not be
/// written, which the caller reports as not told.
fn tell(route: &ProjectRoute, identity: &AgentIdentity, to: &str, text: &str) -> bool {
    let mut message = Message::new(
        route.project_id.clone(),
        identity.name(),
        to,
        "text/plain",
        json!({ "text": text }),
        false,
        None,
    );
    identity.sign(&mut message);
    crate::persist_message(&crate::delivery_path(route, &message), &message).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentRoute, Order, issue_order, list_tasks, route_for};

    fn identity(name: &str, seed: u8) -> AgentIdentity {
        AgentIdentity::from_seed(name, [seed; 32])
    }

    fn roster_entry(identity: &AgentIdentity, role: &str) -> AgentRoute {
        AgentRoute {
            name: identity.name().to_string(),
            role: role.into(),
            capabilities: Vec::new(),
            public_key: Some(identity.public_key_hex()),
            encryption_key: None,
        }
    }

    /// A project whose roster knows fang and nebra (workers) and the operator, with the
    /// operator as master.
    fn channel() -> (
        tempfile::TempDir,
        ProjectRoute,
        AgentIdentity,
        AgentIdentity,
        AgentIdentity,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("project");
        let attachment = workspace.join(".ferryman");
        let communications = attachment.join("ferryman");
        fs::create_dir_all(&communications).unwrap();
        let slash = |p: &std::path::Path| p.display().to_string().replace('\\', "/");
        fs::write(
            attachment.join("bridge.toml"),
            format!(
                "project = \"demo\"\nworkspace = \"{}\"\nattachment = \"{}\"\ncommunications = \"{}\"\nshared_remote = \"demo-ferryman\"\ngit_remote = \"\"\ngit_visibility = \"private\"\n",
                slash(&workspace),
                slash(&attachment),
                slash(&communications)
            ),
        )
        .unwrap();
        let mut route = route_for(&workspace).unwrap();
        let fang = identity("fang", 1);
        let nebra = identity("nebra", 2);
        let operator = identity("operator", 3);
        route.agents = vec![
            roster_entry(&fang, "worker"),
            roster_entry(&nebra, "worker"),
            roster_entry(&operator, "operator"),
        ];
        crate::master::initialize_master(&route, &operator, "operator").unwrap();
        (temp, route, fang, nebra, operator)
    }

    fn issue_three_hours_ago(route: &ProjectRoute, by: &AgentIdentity, id: &str, to: &str) {
        issue_task(route, by, id, to, "build the report");
    }

    fn issue_task(route: &ProjectRoute, by: &AgentIdentity, id: &str, to: &str, task: &str) {
        let mut order = Order {
            id: id.into(),
            project_id: "demo".into(),
            issued_by: by.name().into(),
            assigned_to: Some(to.into()),
            created_at: Utc::now() - Duration::hours(3),
            payload: json!({ "task": task }),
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
        };
        by.sign_order(&mut order);
        issue_order(route, &order).unwrap();
    }

    /// The reproduction: an order addressed to a retired identity, on a project nobody
    /// serves. One pass must report it and name both the retirement and the lack of a server.
    #[test]
    fn a_retired_addressee_on_a_project_nobody_serves_is_reported_in_one_pass() {
        let (_t, route, _fang, _nebra, operator) = channel();
        issue_three_hours_ago(&route, &operator, "build-1", "fang");
        crate::master::revoke_member(&route, &operator, "fang", "retired").unwrap();
        let now = Utc::now();
        let tasks = list_tasks(&route).unwrap();

        let here = Here {
            machine: "beastly",
            repository: true,
            engine_up: Some(true),
        };
        let reports = watch(&route, &operator, &here, 7200, &tasks, now);

        assert_eq!(reports.len(), 1, "one pass reports the order");
        let report = &reports[0];
        assert!(
            report.causes.contains(&Check::Retired),
            "{:?}",
            report.causes
        );
        assert!(
            report.causes.contains(&Check::NoServingAgent),
            "{:?}",
            report.causes
        );
        assert!(
            report.causes.contains(&Check::NoTransport),
            "{:?}",
            report.causes
        );
        assert_eq!(
            report.reoffered_to, None,
            "nobody serves it, so nothing is re-offered"
        );
        assert!(report.told_issuer);
        assert_eq!(report.notice.level, notices::Level::Act);
        assert!(report.notice.text.contains("retired"));
        assert!(report.notice.text.contains("no live worker"));

        // The same causes on the next pass say nothing new.
        assert!(watch(&route, &operator, &here, 7200, &tasks, now).is_empty());
    }

    /// A retired addressee whose project is served on the same machine is re-offered to that
    /// worker, by the master, and the order is then the live worker's.
    #[test]
    fn a_retired_addressee_is_reoffered_to_the_worker_serving_its_machine() {
        let (_t, route, fang, nebra, operator) = channel();
        issue_three_hours_ago(&route, &operator, "build-2", "fang");
        // fang last ran on grouchly, and nebra serves there now.
        receipts::refresh_presence(&route, &fang, "grouchly", "0.6.4", None, false, Utc::now())
            .unwrap();
        crate::master::revoke_member(&route, &operator, "fang", "retired").unwrap();
        receipts::refresh_presence(&route, &nebra, "grouchly", "0.6.4", None, false, Utc::now())
            .unwrap();
        let tasks = list_tasks(&route).unwrap();
        let here = Here {
            machine: "beastly",
            repository: true,
            engine_up: None,
        };

        let reports = watch(&route, &operator, &here, 7200, &tasks, Utc::now());

        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].causes, vec![Check::Retired]);
        assert_eq!(reports[0].reoffered_to.as_deref(), Some("nebra"));
        let after = crate::read_task(&route, "build-2").unwrap();
        assert_eq!(after.assignee(), Some("nebra"));
    }

    /// An order for a machine with no live worker goes to a live worker that serves the
    /// project elsewhere; a hardware order stays with its machine and is answered instead.
    #[test]
    fn an_order_for_a_dead_machine_is_reoffered_unless_it_is_hardware() {
        let (_t, route, _fang, nebra, operator) = channel();
        issue_task(
            &route,
            &operator,
            "build-3",
            "thinkspeakeasy",
            "build the report",
        );
        issue_task(
            &route,
            &operator,
            "flash-1",
            "thinkspeakeasy",
            "Reflash the Heltec boards",
        );
        receipts::refresh_presence(&route, &nebra, "grouchly", "0.6.4", None, false, Utc::now())
            .unwrap();
        let tasks = list_tasks(&route).unwrap();
        let here = Here {
            machine: "beastly",
            repository: true,
            engine_up: None,
        };

        let reports = watch(&route, &operator, &here, 900, &tasks, Utc::now());

        let by_id = |id: &str| reports.iter().find(|r| r.order_id == id).unwrap();
        assert_eq!(by_id("build-3").reoffered_to.as_deref(), Some("nebra"));
        assert_eq!(
            crate::read_task(&route, "build-3").unwrap().assignee(),
            Some("nebra")
        );
        assert_eq!(by_id("flash-1").reoffered_to, None, "hardware stays put");
        assert!(by_id("flash-1").causes.contains(&Check::NoServingAgent));
    }

    #[test]
    fn batches_orders_per_issuer() {
        let (_t, route, _fang, _nebra, operator) = channel();
        for i in 0..5 {
            issue_three_hours_ago(&route, &operator, &format!("batch-{i}"), "absent");
        }
        let here = Here {
            machine: "here",
            repository: false,
            engine_up: None,
        };
        let reports = watch(
            &route,
            &operator,
            &here,
            900,
            &list_tasks(&route).unwrap(),
            Utc::now(),
        );
        assert_eq!(reports.len(), 5);
        assert!(reports.iter().all(|r| r.told_issuer));
        let messages = crate::list_messages(&route).unwrap();
        assert_eq!(messages.len(), 1);
        let text = messages[0].payload["text"].as_str().unwrap();
        assert!(text.starts_with("5 of your orders have not been claimed"));
        for i in 0..5 {
            assert!(text.contains(&format!("batch-{i}")));
        }
    }

    #[test]
    fn queue_with_live_worker_does_not_blame_local_machine() {
        let (_t, route, _fang, nebra, _operator) = channel();
        let now = Utc::now();
        receipts::refresh_presence(&route, &nebra, "elsewhere", "0.6.4", None, false, now).unwrap();
        let here = Here {
            machine: "here",
            repository: false,
            engine_up: Some(false),
        };
        let found = facts(&route, None, &here, now).unwrap();
        assert_eq!(found.repository, None);
        assert_eq!(found.engine_up, None);
        assert!(diagnose(&found).is_empty());
    }

    #[test]
    fn waited_uses_readable_units() {
        for (age, expected) in [
            (1, "1 minute"),
            (45, "45 minutes"),
            (300, "5 hours"),
            (12917, "8 days"),
        ] {
            assert_eq!(waited(Duration::minutes(age)), expected);
        }
    }

    #[test]
    fn checks_are_named_in_their_order_and_a_healthy_order_is_quiet() {
        let healthy = Facts {
            known: true,
            serving_agent: Some("nebra".into()),
            machine_seen: true,
            repository: Some(true),
            engine_up: Some(true),
            ..Facts::default()
        };
        assert!(diagnose(&healthy).is_empty());
        let broken = Facts {
            retired: true,
            known: true,
            machine_seen: false,
            repository: Some(false),
            engine_up: Some(false),
            ..Facts::default()
        };
        assert_eq!(
            diagnose(&broken),
            vec![
                Check::Retired,
                Check::NoServingAgent,
                Check::NoTransport,
                Check::NoRepository,
                Check::NoEngine,
            ]
        );
    }
}
