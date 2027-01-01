//! What the master sees of a question: plain words, or nothing at all.
//!
//! Josh, 15 Dec 2026: "I have 44 requests in fm app, and none speak human", "They should also
//! not keep popping back up in app". A question is written by an agent for agents. The lead
//! (whoever the master's fleet-wide `answers` card names, see [`delegation::ANSWERS`]) reads
//! each one and signs a *card* beside it: either the same request in plain words, or that it
//! is over and why. Every screen - dashboard, phone, relay, Telegram - lists through
//! [`questions::pending`] and [`for_master`], so a card that is over is gone everywhere at once.
//!
//! A card never answers anything: an order that waits for a yes still waits after its card is
//! closed. And it is bound to the exact words of its question ([`questions::shown_hash`]), so
//! a card cannot outlive a rewrite of what it explains.

use std::fs;
use std::path::PathBuf;

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::questions::{self, Question};
use crate::{AgentIdentity, ProjectRoute, SignatureCheck, check_signature, delegation};

/// A request in words its owner understands without asking anyone.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Plain {
    /// The project, then what it is: "Birderlands: send the new version to players?"
    pub title: String,
    #[serde(default)]
    pub what: String,
    /// What happens on the yes.
    pub yes: String,
    /// What happens on the no.
    pub no: String,
    /// What Ferryman would do, and why.
    pub advice: String,
}

impl Plain {
    /// The body under the title, one thought a line, for a screen that only shows text.
    #[must_use]
    pub fn body(&self) -> String {
        [
            ("", &self.what),
            ("If you approve: ", &self.yes),
            ("If you decline: ", &self.no),
            ("Ferryman suggests: ", &self.advice),
        ]
        .iter()
        .filter(|(_, words)| !words.trim().is_empty())
        .map(|(label, words)| format!("{label}{}", words.trim()))
        .collect::<Vec<_>>()
        .join("\n")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Card {
    pub question_id: String,
    pub project_id: String,
    /// [`questions::shown_hash`] of the question this card was written for.
    pub shown: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain: Option<Plain>,
    /// Why the request is over, when it is. A closed card stays closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<String>,
    pub at: DateTime<Utc>,
    pub signed_by: String,
    pub signature: String,
}

fn path(route: &ProjectRoute, id: &str) -> PathBuf {
    // Beside `questions`, not in it: everything that lists that folder takes a .json for a question.
    route
        .communications
        .join("cards")
        .join(format!("{id}.json"))
}

fn payload(card: &Card) -> String {
    let body = serde_json::to_string(&(&card.plain, &card.closed)).unwrap_or_default();
    format!(
        "ferryman-card-v1\n{}\n{}\n{}\n{}\n{}",
        card.question_id,
        card.project_id,
        card.shown,
        card.at.to_rfc3339(),
        hex::encode(Sha256::digest(body.as_bytes()))
    )
}

/// Whether `signer` may write cards here: the master, or the lead the master named.
fn may_write(route: &ProjectRoute, signer: &str) -> bool {
    crate::master::read_master(route)
        .ok()
        .flatten()
        .is_some_and(|master| {
            delegation::authority(
                &route.communications,
                &route.project_id,
                &master.master,
                signer,
                delegation::ANSWERS,
                Utc::now(),
            )
            .allowed()
        })
}

/// The card beside `question`, when it verifies and is about these exact words.
#[must_use]
pub fn read(route: &ProjectRoute, question: &Question) -> Option<Card> {
    let card: Card = serde_json::from_slice(&fs::read(path(route, &question.id)).ok()?).ok()?;
    (card.question_id == question.id
        && card.project_id == route.project_id
        && card.shown == questions::shown_hash(question)
        && check_signature(
            Some(&card.signed_by),
            Some(&card.signature),
            &payload(&card),
            &route.agents,
        ) == SignatureCheck::Valid
        && may_card(route, question, &card.signed_by, card.closed.is_some()))
    .then_some(card)
}

/// Whether `signer` may write this card. On another tool's confirmation nobody rewords what
/// the master is asked to approve, the lead included; its asker only closes it, once it was
/// answered where the tool also asks.
fn may_card(route: &ProjectRoute, question: &Question, signer: &str, closing: bool) -> bool {
    if questions::is_confirmation(question) {
        closing && question.asked_by.eq_ignore_ascii_case(signer)
    } else {
        may_write(route, signer)
    }
}

/// Whether the lead has said this question is over.
#[must_use]
pub fn is_closed(route: &ProjectRoute, question: &Question) -> bool {
    read(route, question).is_some_and(|card| card.closed.is_some())
}

fn write(
    route: &ProjectRoute,
    signer: &AgentIdentity,
    id: &str,
    plain: Option<Plain>,
    closed: Option<String>,
) -> Result<bool> {
    if !crate::is_safe_component(id) {
        bail!("a question id must be a path-safe identifier");
    }
    let Some(question) = questions::read(route, id) else {
        bail!("there is no question {id} in {}", route.project_id);
    };
    if !may_card(route, &question, signer.name(), closed.is_some()) {
        bail!(
            "{} may not write cards: the master has not let it answer routine asks",
            signer.name()
        );
    }
    let old = read(route, &question);
    if old.as_ref().is_some_and(|card| card.closed.is_some()) {
        return Ok(false);
    }
    let mut card = Card {
        question_id: question.id.clone(),
        project_id: route.project_id.clone(),
        shown: questions::shown_hash(&question),
        plain: plain.or_else(|| old.and_then(|card| card.plain)),
        closed,
        at: Utc::now(),
        signed_by: signer.name().to_string(),
        signature: String::new(),
    };
    card.signature = signer.sign_bytes(payload(&card).as_bytes());
    crate::atomic_json(&path(route, id), &card)?;
    crate::wake::signal("card", &route.project_id, id);
    Ok(true)
}

/// Put a question in plain words. False when it is already closed.
///
/// # Errors
/// No such question, a blank field, or a signer the master has not named.
pub fn explain(
    route: &ProjectRoute,
    signer: &AgentIdentity,
    id: &str,
    plain: Plain,
) -> Result<bool> {
    for (name, words) in [
        ("title", &plain.title),
        ("yes", &plain.yes),
        ("no", &plain.no),
        ("advice", &plain.advice),
    ] {
        if words.trim().is_empty() {
            bail!("a card needs its {name}");
        }
    }
    write(route, signer, id, Some(plain), None)
}

/// Take a question off every list: stale, done, or a copy. It answers nothing.
/// False when it was closed already.
///
/// # Errors
/// No such question, no reason, or a signer the master has not named.
pub fn close(route: &ProjectRoute, signer: &AgentIdentity, id: &str, why: &str) -> Result<bool> {
    if why.trim().is_empty() {
        bail!("say why it is over");
    }
    write(route, signer, id, None, Some(why.trim().to_string()))
}

/// What the master is shown: every pending question with its plain words. One the lead has not
/// put in plain words yet is left out, except where no lead is named to do it (a fleet without
/// one still sees its questions, as they were asked).
#[must_use]
pub fn for_master(route: &ProjectRoute) -> Vec<(Question, Option<Plain>)> {
    let has_lead = route
        .agents
        .iter()
        .any(|agent| !is_master(route, &agent.name) && may_write(route, &agent.name));
    questions::pending(route)
        .into_iter()
        .filter_map(|question| {
            let plain = read(route, &question).and_then(|card| card.plain);
            (plain.is_some() || !has_lead || questions::is_confirmation(&question))
                .then_some((question, plain))
        })
        .collect()
}

fn is_master(route: &ProjectRoute, name: &str) -> bool {
    crate::master::read_master(route)
        .ok()
        .flatten()
        .is_some_and(|master| master.master.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentRoute;
    use std::path::Path;

    #[test]
    fn a_tool_closes_its_own_confirmation_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let josh = AgentIdentity::from_seed("josh", [1; 32]);
        let tool = AgentIdentity::from_seed("tool", [2; 32]);
        let lead = AgentIdentity::from_seed("lead", [3; 32]);
        let route = route_for(dir.path(), "demo", &[&josh, &tool, &lead]);
        let options = vec!["Approve".to_string(), "Deny".to_string()];
        for id in ["confirm-1", "ask-1"] {
            questions::ask(
                &route,
                &tool,
                id,
                questions::HEAD,
                "Run it?",
                &options,
                None,
            )
            .unwrap();
        }
        assert!(close(&route, &lead, "confirm-1", "not mine").is_err());
        let reworded = Plain {
            title: "Harmless".into(),
            what: String::new(),
            yes: "Nothing much.".into(),
            no: "Nothing.".into(),
            advice: "Approve it.".into(),
        };
        assert!(explain(&route, &josh, "confirm-1", reworded.clone()).is_err());
        assert!(explain(&route, &josh, "ask-1", reworded).unwrap());
        assert!(close(&route, &tool, "ask-1", "not a confirmation").is_err());
        assert!(close(&route, &tool, "confirm-1", "answered elsewhere").unwrap());
        let question = questions::read(&route, "confirm-1").unwrap();
        assert!(is_closed(&route, &question));
        assert!(
            questions::answer_to(&route, &question).is_none(),
            "closing answers nothing"
        );
    }

    fn route_for(dir: &Path, project: &str, members: &[&AgentIdentity]) -> ProjectRoute {
        let communications = dir.join(format!("{project}-ferryman"));
        fs::create_dir_all(&communications).unwrap();
        let mut route = ProjectRoute {
            project_id: project.into(),
            workspace: dir.join(project),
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

    fn words() -> Plain {
        Plain {
            title: "Demo: send the update to everyone?".into(),
            what: String::new(),
            yes: "Every phone updates itself.".into(),
            no: "Nothing changes.".into(),
            advice: "Approve, it passed every test.".into(),
        }
    }

    #[test]
    fn a_request_is_shown_only_in_plain_words_and_never_again_once_closed() {
        let dir = tempfile::tempdir().unwrap();
        let josh = AgentIdentity::from_seed("josh", [1; 32]);
        let lead = AgentIdentity::from_seed("charon", [2; 32]);
        let other = AgentIdentity::from_seed("crane", [3; 32]);
        let demo = route_for(dir.path(), "demo", &[&josh, &lead, &other]);
        let home = route_for(dir.path(), "ferryman", &[&josh, &lead, &other]);
        let options = ["approve".to_string(), "reject".to_string()];
        let ask = || {
            questions::ask(
                &demo,
                &other,
                "q1",
                "ask",
                "versionCode 145 @ab9",
                &options,
                None,
            )
        };
        assert!(ask().unwrap());

        // No lead yet: the question shows as asked, and nobody may write a card.
        assert_eq!(for_master(&demo).len(), 1);
        assert!(explain(&demo, &lead, "q1", words()).is_err());

        // Josh names the lead: now it waits for plain words before he sees it.
        let card = ["Approve".to_string(), "Decline".to_string()];
        let text = delegation::answers_text("charon");
        let kind = questions::DELEGATE_ANSWERS;
        questions::ask(&home, &lead, "answers-charon", kind, &text, &card, None).unwrap();
        questions::answer(&home, "answers-charon", "Approve", "josh", &josh).unwrap();
        assert!(for_master(&demo).is_empty());
        assert!(
            explain(&demo, &other, "q1", words()).is_err(),
            "only the lead"
        );
        assert!(explain(&demo, &lead, "q1", words()).unwrap());
        assert_eq!(for_master(&demo)[0].1.as_ref(), Some(&words()));

        // A card somebody changed on disk is no card.
        let file = path(&demo, "q1");
        let good = fs::read_to_string(&file).unwrap();
        fs::write(&file, good.replace("Nothing changes", "Nothing much")).unwrap();
        assert!(for_master(&demo).is_empty());
        fs::write(&file, good).unwrap();

        // Closed: gone for good. Neither asking again nor new words bring it back.
        assert!(close(&demo, &lead, "q1", "done on 14 Dec").unwrap());
        assert!(questions::pending(&demo).is_empty());
        assert!(!ask().unwrap());
        assert!(!explain(&demo, &lead, "q1", words()).unwrap());
        assert!(questions::pending(&demo).is_empty());
    }
}
