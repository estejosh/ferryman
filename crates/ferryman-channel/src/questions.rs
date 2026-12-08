//! Questions the fleet asks the project's master, and the master's signed answers.
//!
//! ```text
//! <channel>/questions/
//!   clarify-2026-w39-1.json          asked by an agent, signed by it
//!   clarify-2026-w39-1.answer.json   answered by the master, or by their delegate
//! ```
//!
//! The improve loop asks two kinds: a clarifying question while planning, and a "ready to
//! merge" notice once an improvement is accepted. Neither makes anything happen on its
//! own - above all, nothing merges. An answer is a signed statement the loop reads on its
//! next run. Only the master's answer counts: their own signature, or a delegate's under
//! their `improve` delegation, recorded as "josh via telegram-grouchly".

use std::{fs, path::PathBuf};

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{AgentIdentity, ProjectRoute, SignatureCheck, check_signature, delegation};

/// A question that shapes a plan.
pub const CLARIFY: &str = "clarify";
/// Accepted work that a person may now merge. A notice: it merges nothing itself.
pub const MERGE: &str = "merge";
/// Background work held by the engine policy, or a free tier that asked for money.
/// Answered with the policy's buttons; see [`crate::policy`].
pub const POLICY: &str = "engine-policy";
/// A proposed interface contract, waiting for the master to lock or reject it. Answered
/// with the contract's Lock / Reject buttons; see [`crate::interface`].
pub const CONTRACT: &str = "contract";
/// The adversary blocked a failing order's next attempt. One question per (order,
/// revision); see [`crate::adversary`].
pub const ADVERSARY: &str = "adversary";
/// An outside suggestion waiting for the master: accept, decline or ask more. Nothing is
/// built from one until the master's signed answer says Accept; see [`crate::suggestions`].
pub const SUGGESTION: &str = "suggestion";
/// A timed grant is about to end: renew it or let it end. The question id carries the grant
/// it is about and the date a renewal would run to; see [`crate::master::ask_renewals`].
pub const ACCESS: &str = "access";
/// Yesterday's improvements across the fleet: what was built, how it was graded and what
/// it cost. A notice; its one button only says it was read.
pub const DIGEST: &str = "digest";
/// A proposal that an agent be head of the project: Approve or Decline. The question id is
/// `head-<agent>`. Approving makes the master's dashboard sign the words that name the agent,
/// which the agent then claims; see [`crate::head`].
pub const HEAD: &str = "head";
/// A chat seat waiting to become a Member: Approve or Decline. The question id is
/// `seat-<alias>`. Approving makes the master's dashboard sign the seat's Member grant, so
/// the master taps once and never needs a terminal; see [`crate::seat::approve`].
pub const SEAT: &str = "seat";

/// The master lets the project's head agent accept or send back hand-ins under the
/// master's name: Approve or Decline. The question id is `review-<agent>`. Approving makes
/// the master's dashboard sign a `review` delegation to that agent in this project only; it
/// still never accepts its own work. See [`crate::delegation`].
pub const DELEGATE_REVIEW: &str = "delegate-review";

/// Whether a question of this kind may be answered on the phone through the relay. The
/// kinds whose dashboard answer signs something more (a policy, a head, a seat, a review
/// delegation) stay on the dashboard, and the digest is a notice.
#[must_use]
pub fn on_the_phone(kind: &str) -> bool {
    ![DIGEST, POLICY, HEAD, SEAT, DELEGATE_REVIEW].contains(&kind)
}

/// The agent a [`DELEGATE_REVIEW`] question would let review, read from its id.
#[must_use]
pub fn review_delegate(question: &Question) -> Option<&str> {
    (question.kind == DELEGATE_REVIEW)
        .then(|| question.id.strip_prefix("review-"))
        .flatten()
        .filter(|agent| !agent.is_empty())
}

/// The seat a [`SEAT`] question asks to approve, read from its id.
#[must_use]
pub fn seat_candidate(question: &Question) -> Option<&str> {
    (question.kind == SEAT)
        .then(|| question.id.strip_prefix("seat-"))
        .flatten()
        .filter(|alias| !alias.is_empty())
}

/// The agent a [`HEAD`] question proposes, read from its id.
#[must_use]
pub fn head_candidate(question: &Question) -> Option<&str> {
    (question.kind == HEAD)
        .then(|| question.id.strip_prefix("head-"))
        .flatten()
        .filter(|agent| !agent.is_empty())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Question {
    pub id: String,
    pub project_id: String,
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub options: Vec<String>,
    /// The order it is about, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    pub asked_by: String,
    pub asked_at: DateTime<Utc>,
    pub signed_by: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Answer {
    pub question_id: String,
    pub project_id: String,
    pub answer: String,
    /// Whose answer it is: the master.
    pub by: String,
    pub answered_at: DateTime<Utc>,
    /// Who signed it: the master, or their delegate.
    pub signed_by: String,
    pub signature: String,
    /// [`shown_hash`] of the question as the answering screen displayed it (ADR 0036,
    /// 0039). When present it is signed, and the answer counts only while the question
    /// still hashes the same: a tap answers what was shown, not what the ask became.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<String>,
}

impl Answer {
    /// `josh`, or `josh via telegram-grouchly`.
    #[must_use]
    pub fn from(&self) -> String {
        delegation::label(&self.by, &self.signed_by)
    }
}

fn question_payload(question: &Question) -> String {
    let body = serde_json::to_string(&(&question.text, &question.options)).unwrap_or_default();
    format!(
        "ferryman-question-v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        question.id,
        question.project_id,
        question.kind,
        question.order_id.as_deref().unwrap_or_default(),
        question.asked_by,
        question.asked_at.to_rfc3339(),
        hex::encode(Sha256::digest(body.as_bytes()))
    )
}

/// The bytes an answer is signed over: v1, or v2 when it carries `shown` (the phone signs
/// these itself, ADR 0039).
#[must_use]
pub fn answer_payload(answer: &Answer) -> String {
    let head = format!(
        "{}\n{}\n{}\n{}",
        answer.question_id,
        answer.project_id,
        answer.by,
        answer.answered_at.to_rfc3339(),
    );
    // With `shown`, a v2 payload that puts it before the free-text answer: appended after
    // it, `shown` could be moved into the answer text and dropped with the bytes unchanged.
    // Without it, v1 as ever, so every answer signed before `shown` existed still verifies.
    match &answer.shown {
        Some(shown) => format!("ferryman-answer-v2\n{head}\n{shown}\n{}", answer.answer),
        None => format!("ferryman-answer-v1\n{head}\n{}", answer.answer),
    }
}

/// SHA-256 (hex) of what an answering screen shows for `question`: its id, its words and
/// its options. A phone puts this in its answer's `shown`; [`answer_to`] refuses the answer
/// if the question no longer hashes the same.
#[must_use]
pub fn shown_hash(question: &Question) -> String {
    // Hashes of each part rather than JSON, so the phone recomputes it from what it shows
    // without matching any JSON encoder: SHA-256 of "ferryman-shown-v2\n{id}\n" followed by
    // the hex SHA-256 of the text and of each option, each ending in "\n".
    let part = |s: &str| hex::encode(Sha256::digest(s.as_bytes()));
    let mut body = format!(
        "ferryman-shown-v2\n{}\n{}\n",
        question.id,
        part(&question.text)
    );
    for option in &question.options {
        body.push_str(&part(option));
        body.push('\n');
    }
    hex::encode(Sha256::digest(body.as_bytes()))
}

fn dir(route: &ProjectRoute) -> PathBuf {
    route.communications.join("questions")
}

fn question_path(route: &ProjectRoute, id: &str) -> PathBuf {
    dir(route).join(format!("{id}.json"))
}

fn answer_path(route: &ProjectRoute, id: &str) -> PathBuf {
    dir(route).join(format!("{id}.answer.json"))
}

/// Ask, once. Returns false when a question with this id is already there.
pub fn ask(
    route: &ProjectRoute,
    identity: &AgentIdentity,
    id: &str,
    kind: &str,
    text: &str,
    options: &[String],
    order_id: Option<&str>,
) -> Result<bool> {
    if !crate::is_safe_component(id) {
        bail!("a question id must be a path-safe identifier");
    }
    if text.trim().is_empty() {
        bail!("a question needs words");
    }
    let path = question_path(route, id);
    if path.exists() {
        return Ok(false);
    }
    let mut question = Question {
        id: id.to_string(),
        project_id: route.project_id.clone(),
        kind: kind.to_string(),
        text: text.trim().to_string(),
        options: options
            .iter()
            .map(|option| option.trim().to_string())
            .filter(|option| !option.is_empty())
            .collect(),
        order_id: order_id.map(str::to_string),
        asked_by: identity.name().to_string(),
        asked_at: Utc::now(),
        signed_by: identity.name().to_string(),
        signature: String::new(),
    };
    question.signature = identity.sign_bytes(question_payload(&question).as_bytes());
    crate::atomic_json(&path, &question)?;
    // The operator reads a number, not an id. Best effort: a number that cannot be given now
    // is asked for over the transport and arrives later.
    let _ = crate::register::number_question(route, id, &question.text);
    Ok(true)
}

/// Every question on disk, verified or not, oldest first: the register numbers the unverified
/// ones too and marks them. The flag says whether it verified.
#[must_use]
pub fn list_raw(route: &ProjectRoute) -> Vec<(Question, bool)> {
    let Ok(entries) = fs::read_dir(dir(route)) else {
        return Vec::new();
    };
    let mut out: Vec<(Question, bool)> = entries
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.ends_with(".json") && !n.ends_with(".answer.json") && !n.contains(".sync-conflict-")
        })
        .filter_map(|e| serde_json::from_slice::<Question>(&fs::read(e.path()).ok()?).ok())
        .map(|q| {
            let ok = question_holds(route, &q);
            (q, ok)
        })
        .collect();
    out.sort_by(|a, b| a.0.asked_at.cmp(&b.0.asked_at).then(a.0.id.cmp(&b.0.id)));
    out
}

fn question_holds(route: &ProjectRoute, question: &Question) -> bool {
    question.project_id == route.project_id
        && question.asked_by.eq_ignore_ascii_case(&question.signed_by)
        && check_signature(
            Some(&question.signed_by),
            Some(&question.signature),
            &question_payload(question),
            &route.agents,
        ) == SignatureCheck::Valid
}

fn answer_holds(route: &ProjectRoute, question: &Question, answer: &Answer) -> bool {
    let Ok(Some(master)) = crate::master::read_master(route) else {
        return false;
    };
    answer.question_id == question.id
        && answer.project_id == route.project_id
        && answer.by.eq_ignore_ascii_case(&master.master)
        && answer
            .shown
            .as_ref()
            .is_none_or(|shown| *shown == shown_hash(question))
        && delegation::authority(
            &route.communications,
            &route.project_id,
            &answer.by,
            &answer.signed_by,
            delegation::IMPROVE,
            Utc::now(),
        )
        .allowed()
        && check_signature(
            Some(&answer.signed_by),
            Some(&answer.signature),
            &answer_payload(answer),
            &route.agents,
        ) == SignatureCheck::Valid
}

/// One question by id, when it verifies.
#[must_use]
pub fn read(route: &ProjectRoute, id: &str) -> Option<Question> {
    let question: Question =
        serde_json::from_slice(&fs::read(question_path(route, id)).ok()?).ok()?;
    question_holds(route, &question).then_some(question)
}

/// The master's answer to a question, when there is one that verifies.
#[must_use]
pub fn answer_to(route: &ProjectRoute, question: &Question) -> Option<Answer> {
    let answer: Answer =
        serde_json::from_slice(&fs::read(answer_path(route, &question.id)).ok()?).ok()?;
    answer_holds(route, question, &answer).then_some(answer)
}

/// Every question that verifies, oldest first, each with its answer if it has one.
#[must_use]
pub fn list(route: &ProjectRoute) -> Vec<(Question, Option<Answer>)> {
    list_with_prefix(route, "")
}

/// [`list`], for the questions whose id starts with `prefix`. The prefix is checked before
/// anything is read or verified, so a caller that knows the shape of the ids it wants (a
/// grant's renewal questions) does not pay to verify every other question in the channel.
#[must_use]
pub fn list_with_prefix(route: &ProjectRoute, prefix: &str) -> Vec<(Question, Option<Answer>)> {
    let Ok(entries) = fs::read_dir(dir(route)) else {
        return Vec::new();
    };
    let mut out: Vec<(Question, Option<Answer>)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let id = name.strip_suffix(".json")?;
            (id.starts_with(prefix) && !id.ends_with(".answer") && !id.contains(".sync-conflict-"))
                .then(|| id.to_string())
        })
        .filter_map(|id| read(route, &id))
        .map(|question| {
            let answer = answer_to(route, &question);
            (question, answer)
        })
        .collect();
    out.sort_by(|a, b| a.0.asked_at.cmp(&b.0.asked_at).then(a.0.id.cmp(&b.0.id)));
    out
}

/// Questions still waiting for the master.
#[must_use]
pub fn pending(route: &ProjectRoute) -> Vec<Question> {
    list(route)
        .into_iter()
        .filter(|(_, answer)| answer.is_none())
        .map(|(question, _)| question)
        .collect()
}

/// Record `by`'s answer, signed by `signer`: the master, or their `improve` delegate.
/// Written once; a second answer is refused.
pub fn answer(
    route: &ProjectRoute,
    question_id: &str,
    text: &str,
    by: &str,
    signer: &AgentIdentity,
) -> Result<Answer> {
    let Some(question) = read(route, question_id) else {
        bail!("there is no question {question_id} in {}", route.project_id);
    };
    if answer_to(route, &question).is_some() {
        bail!("{question_id} is already answered");
    }
    let Some(master) = crate::master::read_master(route)? else {
        bail!("{} has no master to answer it", route.project_id);
    };
    if !by.eq_ignore_ascii_case(&master.master) {
        bail!(
            "only {}, the master, answers the fleet's questions",
            master.master
        );
    }
    if let delegation::Authority::Refused(why) = delegation::authority(
        &route.communications,
        &route.project_id,
        by,
        signer.name(),
        delegation::IMPROVE,
        Utc::now(),
    ) {
        bail!("{} cannot answer for {by}: {why}", signer.name());
    }
    if text.trim().is_empty() {
        bail!("an answer needs words");
    }
    let mut answer = Answer {
        question_id: question.id.clone(),
        project_id: route.project_id.clone(),
        answer: text.trim().to_string(),
        by: master.master.clone(),
        answered_at: Utc::now(),
        signed_by: signer.name().to_string(),
        signature: String::new(),
        shown: None,
    };
    answer.signature = signer.sign_bytes(answer_payload(&answer).as_bytes());
    crate::atomic_json(&answer_path(route, &question.id), &answer)?;
    Ok(answer)
}

/// File an answer someone else signed, as it came (the phone's, through the relay, ADR
/// 0039). Kept only when it holds for the question as it stands now: the master's, signed
/// by them or their `improve` delegate, for what was shown. The first answer wins; `Ok(false)`
/// when the question already has one.
///
/// # Errors
/// No such question, or the answer does not hold for it.
pub fn accept_signed(route: &ProjectRoute, answer: &Answer) -> Result<Accepted> {
    if !crate::is_safe_component(&answer.question_id) {
        return Ok(Accepted::Refused(
            "the question id is not a plain name".into(),
        ));
    }
    let Some(question) = read(route, &answer.question_id) else {
        // Perhaps not synced here yet: the caller may try again later.
        bail!(
            "there is no question {} in {}",
            answer.question_id,
            route.project_id
        );
    };
    if answer_to(route, &question).is_some() {
        return Ok(Accepted::Already);
    }
    // Through the relay an answer must say what it was shown, and come after the ask: an
    // older answer, or one bound only to an id, could be replayed onto a question asked
    // again under the same id.
    // Whole seconds: the phone signs its time without a fraction.
    if answer.shown.is_none() || answer.answered_at.timestamp() < question.asked_at.timestamp() {
        return Ok(Accepted::Refused(format!(
            "the answer to {} does not name what it was shown, or predates the ask",
            answer.question_id
        )));
    }
    if !on_the_phone(&question.kind) {
        return Ok(Accepted::Refused(format!(
            "{} is a {} question, answered on the dashboard only",
            answer.question_id, question.kind
        )));
    }
    if !answer_holds(route, &question, answer) {
        return Ok(Accepted::Refused(format!(
            "the answer to {} from {} does not hold (key, delegation, or the ask changed)",
            answer.question_id, answer.signed_by
        )));
    }
    crate::atomic_json(&answer_path(route, &question.id), answer)?;
    Ok(Accepted::Filed)
}

/// What [`accept_signed`] did with an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accepted {
    Filed,
    /// The question already had an answer; the first one stands.
    Already,
    /// It will never hold, and why.
    Refused(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentRoute;
    use std::path::Path;

    fn person(name: &str, seed: u8) -> AgentIdentity {
        AgentIdentity::from_seed(name, [seed; 32])
    }

    fn route(dir: &Path, members: &[&AgentIdentity]) -> ProjectRoute {
        let communications = dir.join("demo-ferryman");
        fs::create_dir_all(&communications).unwrap();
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

    #[test]
    fn a_question_is_answered_once_by_the_master_or_their_improve_delegate() {
        let dir = tempfile::tempdir().unwrap();
        let josh = person("josh", 1);
        let wisp = person("wisp", 2);
        let bridge = person("telegram-grouchly", 3);
        let route = route(dir.path(), &[&josh, &wisp, &bridge]);
        let options = vec!["Yes".to_string(), "No".to_string()];
        assert!(
            ask(
                &route,
                &wisp,
                "clarify-w39-1",
                CLARIFY,
                "Drop Windows 7?",
                &options,
                None
            )
            .unwrap()
        );
        assert!(
            !ask(
                &route,
                &wisp,
                "clarify-w39-1",
                CLARIFY,
                "again",
                &options,
                None
            )
            .unwrap()
        );
        assert_eq!(pending(&route).len(), 1);

        // A worker answering in josh's name, and the bridge before it is delegated.
        assert!(answer(&route, "clarify-w39-1", "Yes", "josh", &wisp).is_err());
        assert!(answer(&route, "clarify-w39-1", "Yes", "josh", &bridge).is_err());
        crate::delegation::grant(
            &route.communications,
            "demo",
            &josh,
            "telegram-grouchly",
            &["orders".to_string()],
            None,
        )
        .unwrap();
        assert!(
            answer(&route, "clarify-w39-1", "Yes", "josh", &bridge).is_err(),
            "orders is not improve"
        );
        crate::delegation::grant(
            &route.communications,
            "demo",
            &josh,
            "telegram-grouchly",
            &["improve".to_string()],
            None,
        )
        .unwrap();
        let answered = answer(&route, "clarify-w39-1", "Yes", "josh", &bridge).unwrap();
        assert_eq!(answered.from(), "josh via telegram-grouchly");
        assert!(pending(&route).is_empty());
        assert!(
            answer(&route, "clarify-w39-1", "No", "josh", &josh).is_err(),
            "once"
        );
    }

    #[test]
    fn a_forged_answer_or_question_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let josh = person("josh", 1);
        let wisp = person("wisp", 2);
        let route = route(dir.path(), &[&josh, &wisp]);
        ask(&route, &wisp, "q1", CLARIFY, "Which license?", &[], None).unwrap();
        // The worker writes an "answer from josh" itself.
        let mut forged = Answer {
            question_id: "q1".into(),
            project_id: "demo".into(),
            answer: "MIT".into(),
            by: "josh".into(),
            answered_at: Utc::now(),
            signed_by: "wisp".into(),
            signature: String::new(),
            shown: None,
        };
        forged.signature = wisp.sign_bytes(answer_payload(&forged).as_bytes());
        crate::atomic_json(&answer_path(&route, "q1"), &forged).unwrap();
        assert_eq!(pending(&route).len(), 1, "a forged answer answers nothing");
        // An edited question stops verifying.
        let mut question = read(&route, "q1").unwrap();
        question.text = "Merge everything?".into();
        crate::atomic_json(&question_path(&route, "q1"), &question).unwrap();
        assert!(list(&route).is_empty());
    }

    /// A P-256 key, as Android Keystore makes it, and its roster hex (SEC1, compressed).
    fn phone_key(seed: u8) -> (p256::ecdsa::SigningKey, String) {
        let key = p256::ecdsa::SigningKey::from_slice(&[seed; 32]).unwrap();
        let public = hex::encode(key.verifying_key().to_encoded_point(true).as_bytes());
        (key, public)
    }

    /// DER, low-S: what `SHA256withECDSA` on the phone hands back.
    fn phone_sign(key: &p256::ecdsa::SigningKey, payload: &str) -> String {
        use p256::ecdsa::signature::Signer as _;
        let signature: p256::ecdsa::Signature = key.sign(payload.as_bytes());
        let signature = signature.normalize_s().unwrap_or(signature);
        hex::encode(signature.to_der().as_bytes())
    }

    fn phone_answer(
        route: &ProjectRoute,
        key: &p256::ecdsa::SigningKey,
        id: &str,
        shown: Option<String>,
    ) -> Answer {
        let mut answer = Answer {
            question_id: id.into(),
            project_id: "demo".into(),
            answer: "Yes".into(),
            by: "josh".into(),
            answered_at: Utc::now(),
            signed_by: "phone-josh".into(),
            signature: String::new(),
            shown,
        };
        answer.signature = phone_sign(key, &answer_payload(&answer));
        crate::atomic_json(&answer_path(route, id), &answer).unwrap();
        answer
    }

    #[test]
    fn a_phone_key_answers_for_the_master_only_while_delegated_and_only_what_it_showed() {
        let dir = tempfile::tempdir().unwrap();
        let josh = person("josh", 1);
        let wisp = person("wisp", 2);
        let mut route = route(dir.path(), &[&josh, &wisp]);
        let (phone, public) = phone_key(7);
        let (thief, _) = phone_key(8);
        let agent = AgentRoute {
            name: "phone-josh".into(),
            role: crate::DELEGATE_ROLE.into(),
            capabilities: Vec::new(),
            public_key: Some(public),
            encryption_key: None,
        };
        crate::register_agent(&route, &agent).unwrap();
        route.agents.push(agent);
        let month = Some(Utc::now() + chrono::Duration::days(30));
        let improve = vec![delegation::IMPROVE.to_string()];
        delegation::grant(
            &route.communications,
            "demo",
            &josh,
            "phone-josh",
            &improve,
            month,
        )
        .unwrap();
        let options = vec!["Yes".to_string(), "No".to_string()];
        ask(
            &route,
            &wisp,
            "q1",
            "license",
            "Ship under MIT?",
            &options,
            None,
        )
        .unwrap();
        ask(
            &route,
            &wisp,
            "q2",
            "license",
            "Ship under GPL?",
            &options,
            None,
        )
        .unwrap();
        let q1 = read(&route, "q1").unwrap();
        let q2 = read(&route, "q2").unwrap();

        // Accepted: the phone's key, delegated, answering what it showed.
        let good = phone_answer(&route, &phone, "q1", Some(shown_hash(&q1)));
        assert_eq!(
            answer_to(&route, &q1).unwrap().from(),
            "josh via phone-josh"
        );
        // Without `shown` it still counts (the dashboard's answers carry none).
        phone_answer(&route, &phone, "q1", None);
        assert!(answer_to(&route, &q1).is_some());

        // A replay: the same signed answer copied onto another question.
        crate::atomic_json(&answer_path(&route, "q2"), &good).unwrap();
        assert!(
            answer_to(&route, &q2).is_none(),
            "an answer is bound to its question"
        );

        // Another P-256 key signing as the phone.
        phone_answer(&route, &thief, "q1", Some(shown_hash(&q1)));
        assert!(answer_to(&route, &q1).is_none(), "a wrong key is refused");

        // A changed ask: the asker rewrites q1 after the phone showed it.
        phone_answer(&route, &phone, "q1", Some(shown_hash(&q1)));
        let mut changed = q1.clone();
        changed.text = "Ship under MIT, and merge everything?".into();
        changed.signature = wisp.sign_bytes(question_payload(&changed).as_bytes());
        crate::atomic_json(&question_path(&route, "q1"), &changed).unwrap();
        let changed = read(&route, "q1").expect("re-signed by its asker, it is a question");
        assert!(
            answer_to(&route, &changed).is_none(),
            "a tap answers what it was shown"
        );
        crate::atomic_json(&question_path(&route, "q1"), &q1).unwrap();
        assert!(answer_to(&route, &q1).is_some());

        // `shown` stripped and its line folded into the answer text: the signed bytes differ.
        let mut folded = phone_answer(&route, &phone, "q1", Some(shown_hash(&q1)));
        folded.answer = format!("{}\nshown:{}", folded.answer, shown_hash(&q1));
        folded.shown = None;
        crate::atomic_json(&answer_path(&route, "q1"), &folded).unwrap();
        assert!(
            answer_to(&route, &q1).is_none(),
            "shown cannot be moved out of the way"
        );

        // A high-S twin of a good signature is refused.
        let mut twin = phone_answer(&route, &phone, "q1", Some(shown_hash(&q1)));
        let der = hex::decode(&twin.signature).unwrap();
        let low = p256::ecdsa::Signature::from_der(&der).unwrap();
        let (r, s) = low.split_scalars();
        let high = p256::ecdsa::Signature::from_scalars(r, -*s).unwrap();
        twin.signature = hex::encode(high.to_bytes());
        crate::atomic_json(&answer_path(&route, "q1"), &twin).unwrap();
        assert!(answer_to(&route, &q1).is_none());

        // Expired.
        let past = Some(Utc::now() - chrono::Duration::minutes(1));
        delegation::grant(
            &route.communications,
            "demo",
            &josh,
            "phone-josh",
            &improve,
            past,
        )
        .unwrap();
        phone_answer(&route, &phone, "q1", Some(shown_hash(&q1)));
        assert!(
            answer_to(&route, &q1).is_none(),
            "an expired delegation answers nothing"
        );

        // Revoked.
        delegation::grant(
            &route.communications,
            "demo",
            &josh,
            "phone-josh",
            &improve,
            month,
        )
        .unwrap();
        assert!(answer_to(&route, &q1).is_some());
        delegation::revoke(&route.communications, "demo", &josh, "phone-josh", "lost").unwrap();
        assert!(
            answer_to(&route, &q1).is_none(),
            "a revoked delegation answers nothing"
        );

        // Through the relay: a revoked phone's answer is refused, a delegated one filed once.
        let stray = phone_answer(&route, &phone, "q2", Some(shown_hash(&q2)));
        fs::remove_file(answer_path(&route, "q2")).unwrap();
        assert!(matches!(
            accept_signed(&route, &stray).unwrap(),
            Accepted::Refused(_)
        ));
        delegation::grant(
            &route.communications,
            "demo",
            &josh,
            "phone-josh",
            &improve,
            month,
        )
        .unwrap();
        // Without `shown`, or dated before the ask, it is refused through this door.
        let bare = phone_answer(&route, &phone, "q2", None);
        fs::remove_file(answer_path(&route, "q2")).unwrap();
        assert!(matches!(
            accept_signed(&route, &bare).unwrap(),
            Accepted::Refused(_)
        ));
        let mut late = phone_answer(&route, &phone, "q2", Some(shown_hash(&q2)));
        fs::remove_file(answer_path(&route, "q2")).unwrap();
        let mut early = late.clone();
        early.answered_at = q2.asked_at - chrono::Duration::seconds(1);
        early.signature = phone_sign(&phone, &answer_payload(&early));
        assert!(matches!(
            accept_signed(&route, &early).unwrap(),
            Accepted::Refused(_)
        ));
        assert_eq!(accept_signed(&route, &late).unwrap(), Accepted::Filed);
        assert_eq!(
            answer_to(&route, &q2).unwrap().from(),
            "josh via phone-josh"
        );
        assert_eq!(
            accept_signed(&route, &late).unwrap(),
            Accepted::Already,
            "the first answer wins"
        );
        late.question_id = "q1".into();
        fs::remove_file(answer_path(&route, "q1")).unwrap();
        assert!(
            matches!(accept_signed(&route, &late).unwrap(), Accepted::Refused(_)),
            "not moved onto another question"
        );
        late.question_id = "../q1".into();
        assert!(matches!(
            accept_signed(&route, &late).unwrap(),
            Accepted::Refused(_)
        ));

        // A kind whose answer signs more is never filed from the phone.
        ask(
            &route,
            &wisp,
            "p1",
            POLICY,
            "Block the free tier?",
            &options,
            None,
        )
        .unwrap();
        let p1 = read(&route, "p1").unwrap();
        let policy = phone_answer(&route, &phone, "p1", Some(shown_hash(&p1)));
        fs::remove_file(answer_path(&route, "p1")).unwrap();
        assert!(matches!(
            accept_signed(&route, &policy).unwrap(),
            Accepted::Refused(_)
        ));
        assert!(!answer_path(&route, "p1").exists());
    }

    #[test]
    fn a_p256_key_only_verifies_on_a_delegate_entry() {
        let dir = tempfile::tempdir().unwrap();
        let josh = person("josh", 1);
        let wisp = person("wisp", 2);
        let mut route = route(dir.path(), &[&josh, &wisp]);
        let (phone, public) = phone_key(7);
        let agent = AgentRoute {
            name: "phone-josh".into(),
            role: "operator".into(),
            capabilities: Vec::new(),
            public_key: Some(public),
            encryption_key: None,
        };
        crate::register_agent(&route, &agent).unwrap();
        route.agents.push(agent);
        let payload = "anything";
        let signature = phone_sign(&phone, payload);
        assert_eq!(
            check_signature(
                Some(&"phone-josh".to_string()),
                Some(&signature),
                payload,
                &route.agents
            ),
            SignatureCheck::Invalid,
            "masters, operators and agents stay Ed25519"
        );
        route.agents.last_mut().unwrap().role = crate::DELEGATE_ROLE.into();
        assert_eq!(
            check_signature(
                Some(&"phone-josh".to_string()),
                Some(&signature),
                payload,
                &route.agents
            ),
            SignatureCheck::Valid
        );
    }
}
