//! A silent lead, put to the master as one question with the replacement named, and the
//! replacement taking over once the master says so.
//!
//! The primary (the Marvin holder, ADR 0017) can go quiet for good: a retired machine
//! name, a worker that was switched off. Until somebody takes over nobody leads, and the
//! master was told only "choose a new primary in the dashboard", which is a hunt. Here the
//! first live agent to notice asks once, naming who should lead (the named head if it is
//! alive, else itself), and the answer button is the appointment: "make <agent> lead".
//! The named agent sees the master's signed answer on its next pass and takes Marvin.
//!
//! The answer is checked like every answer ([`questions::answer_to`]): the master's own
//! signature or their delegate's. Nothing is taken by force: if somebody else took over
//! in the meantime, the old answer no longer applies.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};

use crate::{AgentIdentity, ProjectRoute, canonical_agent_name, marvin, questions, receipts};

/// The question kind. The same kind agents raise with `ferry_ask_human`, so every place
/// that lists asks (Telegram, the dashboard) lists this one.
pub const KIND: &str = "ask";
const PREFIX: &str = "ask-new-lead-";

/// A worker that only reads orders never touches Marvin, so while it leads it refreshes
/// the holding itself, at most this often: each write is a file every machine syncs.
const TOUCH_EVERY_MINUTES: i64 = 10;

/// The button that appoints `agent`.
#[must_use]
pub fn approve_option(agent: &str) -> String {
    format!("make {} lead", canonical_agent_name(agent))
}

fn question_id(silent: &str) -> String {
    format!("{PREFIX}{}", canonical_agent_name(silent))
}

/// Whether `id` is one of these questions (the dashboard answers only these and access).
#[must_use]
pub fn is_lead_question(id: &str) -> bool {
    id.starts_with(PREFIX)
}

fn live(route: &ProjectRoute, agent: &str, now: DateTime<Utc>) -> bool {
    receipts::list_presence(route)
        .unwrap_or_default()
        .iter()
        .any(|(p, _)| {
            canonical_agent_name(&p.agent) == canonical_agent_name(agent)
                && !p.paused
                && now.signed_duration_since(p.seen_at)
                    < Duration::seconds(receipts::PRESENCE_ABSENT_AFTER_SECS)
        })
}

/// The holder, when it has gone quiet and no live worker answers to its name.
#[must_use]
pub fn silent_holder(route: &ProjectRoute, now: DateTime<Utc>) -> Option<marvin::Holding> {
    let holder = marvin::current_holder(route).ok()??;
    (holder.has_gone_quiet(now) && !live(route, &holder.agent, now)).then_some(holder)
}

/// Refresh our own holding when it is due, and nothing else: no question, no takeover.
/// Safe to call from a timer while the pass is busy running orders, which is when a lead
/// used to go silent (a pass that runs three orders for an hour never reached `tend`).
pub fn keep_own(
    route: &ProjectRoute,
    identity: &AgentIdentity,
    now: DateTime<Utc>,
) -> Result<bool> {
    let Some(holder) = marvin::current_holder(route)? else {
        return Ok(false);
    };
    if canonical_agent_name(&holder.agent) != canonical_agent_name(identity.name())
        || now.signed_duration_since(holder.touched_at) < Duration::minutes(TOUCH_EVERY_MINUTES)
    {
        return Ok(false);
    }
    marvin::take(route, identity, &holder.note, false)?;
    Ok(true)
}

/// Called on every pass by a live agent. Does at most one of: refresh our own holding,
/// take over because the master chose us, or ask the master to choose. Returns what it
/// did, for the log; errors are left to the caller to treat as best effort.
pub fn tend(
    route: &ProjectRoute,
    identity: &AgentIdentity,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let me = canonical_agent_name(identity.name());
    let Some(holder) = marvin::current_holder(route)? else {
        return Ok(None);
    };
    if canonical_agent_name(&holder.agent) == me {
        keep_own(route, identity, now)?;
        return Ok(None);
    }
    let Some(silent) = silent_holder(route, now) else {
        return Ok(None);
    };
    let id = question_id(&silent.agent);
    if let Some(question) = questions::read(route, &id) {
        let chose_me = questions::answer_to(route, &question)
            .is_some_and(|answer| answer.answer == approve_option(&me));
        if !chose_me {
            return Ok(None);
        }
        let note = format!(
            "the master chose {me} to lead after {} went silent",
            silent.agent
        );
        marvin::take(route, identity, &note, false)?;
        return Ok(Some(note));
    }
    // Recommend the named head when it is alive; otherwise the agent that noticed.
    let pick = crate::head::current(&route.communications, &route.project_id)
        .ok()
        .flatten()
        .map(|head| canonical_agent_name(&head.agent))
        .filter(|head| *head != canonical_agent_name(&silent.agent) && live(route, head, now))
        .unwrap_or_else(|| me.clone());
    let quiet = silent.quiet_minutes(now);
    let text = format!(
        "{project}'s lead '{old}' has been silent for {age} and no worker answers to that name.\n\
         Recommendation: make {pick} the lead (it is alive now).\n\
         Why: until someone leads, nobody plans or reviews this project's work. \
         Pressing the button is the appointment; {pick} takes over on its next pass.",
        project = route.project_id,
        old = silent.agent,
        age = if quiet >= 24 * 60 {
            format!("{} days", quiet / (24 * 60))
        } else {
            format!("{} hours", (quiet / 60).max(1))
        },
    );
    let options = [approve_option(&pick), "not now".to_string()];
    if questions::ask(route, identity, &id, KIND, &text, &options, None)? {
        return Ok(Some(format!(
            "asked the master to make {pick} lead ({} is silent)",
            silent.agent
        )));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentRoute;

    fn person(name: &str, seed: u8) -> AgentIdentity {
        AgentIdentity::from_seed(name, [seed; 32])
    }

    fn route(dir: &std::path::Path, members: &[&AgentIdentity]) -> ProjectRoute {
        let communications = dir.join("demo-ferryman");
        std::fs::create_dir_all(&communications).unwrap();
        let mut route = ProjectRoute {
            project_id: "demo".into(),
            workspace: dir.join("demo"),
            attachment: dir.join("attachment"),
            communications,
            shared_remote: String::new(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        for member in members {
            let agent = AgentRoute {
                name: member.name().into(),
                role: "operator".into(),
                capabilities: Vec::new(),
                public_key: Some(member.public_key_hex()),
                encryption_key: None,
            };
            crate::register_agent(&route, &agent).unwrap();
            route.agents.push(agent);
        }
        crate::master::initialize_master(&route, members[0], members[0].name()).unwrap();
        route
    }

    /// `old` took Marvin and has been quiet past the quiet period.
    fn gone_quiet(route: &ProjectRoute, old: &AgentIdentity) {
        marvin::take(route, old, "", false).unwrap();
        let mut holding = marvin::read_holding(route, old.name()).unwrap().unwrap();
        holding.touched_at =
            Utc::now() - Duration::minutes(marvin::HOLDING_GOES_QUIET_AFTER_MINUTES + 5);
        crate::atomic_json(&marvin::holding_path(route, old.name()), &holding).unwrap();
    }

    #[test]
    fn a_silent_lead_is_asked_about_once_and_the_master_s_button_moves_it() {
        let dir = tempfile::tempdir().unwrap();
        let josh = person("josh", 1);
        let old = person("old-swarm", 2);
        let crane = person("crane", 3);
        let route = route(dir.path(), &[&josh, &old, &crane]);
        // The old lead went quiet; crane is alive.
        gone_quiet(&route, &old);
        let later = Utc::now();
        receipts::refresh_presence(&route, &crane, "grouchly", "0", None, false, later).unwrap();

        // Crane notices and asks, naming itself; a second pass does not ask again.
        let did = tend(&route, &crane, later).unwrap().unwrap();
        assert!(did.contains("make crane lead"), "{did}");
        assert_eq!(tend(&route, &crane, later).unwrap(), None);
        let question = questions::read(&route, "ask-new-lead-old-swarm").unwrap();
        assert_eq!(question.options[0], "make crane lead");

        // Nothing moves until the master answers, and a worker cannot answer for them.
        assert!(
            questions::answer(&route, &question.id, "make crane lead", "josh", &crane).is_err()
        );
        assert_eq!(
            marvin::current_holder(&route).unwrap().unwrap().agent,
            "old-swarm"
        );

        questions::answer(&route, &question.id, "make crane lead", "josh", &josh).unwrap();
        let did = tend(&route, &crane, later).unwrap().unwrap();
        assert!(did.contains("master chose crane"), "{did}");
        assert_eq!(
            marvin::current_holder(&route).unwrap().unwrap().agent,
            "crane"
        );
    }

    /// The keeper refreshes only its own holding, and only once it is due.
    #[test]
    fn keep_own_refreshes_only_its_own_due_holding() {
        let dir = tempfile::tempdir().unwrap();
        let lead = person("lead", 1);
        let other = person("other", 2);
        let route = route(dir.path(), &[&lead, &other]);
        marvin::take(&route, &lead, "", false).unwrap();
        assert!(
            !keep_own(&route, &lead, Utc::now()).unwrap(),
            "fresh: not due"
        );
        let later = Utc::now() + Duration::minutes(TOUCH_EVERY_MINUTES + 1);
        assert!(
            !keep_own(&route, &other, later).unwrap(),
            "not other's to touch"
        );
        assert!(keep_own(&route, &lead, later).unwrap(), "due: refreshed");
    }

    #[test]
    fn not_now_leaves_the_lead_where_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let josh = person("josh", 1);
        let old = person("old-swarm", 2);
        let crane = person("crane", 3);
        let route = route(dir.path(), &[&josh, &old, &crane]);
        gone_quiet(&route, &old);
        let later = Utc::now();
        receipts::refresh_presence(&route, &crane, "grouchly", "0", None, false, later).unwrap();
        tend(&route, &crane, later).unwrap();
        questions::answer(&route, "ask-new-lead-old-swarm", "not now", "josh", &josh).unwrap();
        assert_eq!(tend(&route, &crane, later).unwrap(), None);
        assert_eq!(
            marvin::current_holder(&route).unwrap().unwrap().agent,
            "old-swarm"
        );
    }
}
