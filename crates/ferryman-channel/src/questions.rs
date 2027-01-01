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
/// The answer that decides nothing: the master did not understand what is asked. The
/// asker explains it in plain words and asks again (Josh, 12 Dec 2026).
pub const NOT_UNDERSTOOD: &str = "don't understand";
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
/// `head-<agent>` and its words are [`crate::head::approval_text`]. An Approve from the
/// master's own key (dashboard) or their phone counts as the master naming the agent; see
/// [`crate::head`].
pub const HEAD: &str = "head";
/// A seat waiting to become a Member: Approve or Decline. The question id is `seat-<alias>`
/// and its words are [`crate::seat::approval_text`]. An Approve from the dashboard or the
/// phone makes the seat a Member; see [`crate::seat::approved`].
pub const SEAT: &str = "seat";

/// The master lets an agent accept or send back hand-ins under the master's name: Approve or
/// Decline. The question id is `review-<agent>` and its words are
/// [`crate::delegation::review_text`]. An Approve from the dashboard or the phone is a
/// `review` delegation to that agent in this project only; it still never accepts its own
/// work. See [`crate::delegation::authority`].
pub const DELEGATE_REVIEW: &str = "delegate-review";
/// The master lets an agent answer routine `ask` questions in every project: Approve or
/// Decline, one card in the fleet home channel. The id is `answers-<agent>` and its words are
/// [`crate::delegation::answers_text`]. Its Approve is the authority by itself (see
/// [`crate::delegation::ANSWERS`]); only the master's own key or phone carries it.
pub const DELEGATE_ANSWERS: &str = "delegate-answers";
/// The kind an agent's plain question to the master has (`ferry_ask_human`, `head tap`).
pub const ASK: &str = "ask";
/// One exact change to the engine policy, proposed for the master: Approve or Decline. The
/// change is written beside it ([`crate::policy::ask_change`]) and its words say exactly
/// what it does; an Approve applies exactly that, and never the adversary's terms.
pub const POLICY_CHANGE: &str = "policy-change";
/// Ids starting with this are another tool's own confirmation (`head confirm`): a [`HEAD`]
/// kind question whose words are already plain. It can mean root on a server, so only the
/// master's phone (its fingerprint) answers it: a key a machine holds, the master's own
/// included, does not. It is shown as asked, and its asker may close it when the tool was
/// answered somewhere else.
pub const CONFIRM_PREFIX: &str = "confirm-";

/// Whether a question is another tool's own confirmation ([`CONFIRM_PREFIX`]).
#[must_use]
pub fn is_confirmation(question: &Question) -> bool {
    question.id.starts_with(CONFIRM_PREFIX)
}

/// Whether a question of this kind may be answered on the phone through the relay. Every
/// kind but the digest, which is a notice (ADR 0039, 9 Dec 2026: an owner who must be at
/// the PC to sign is not served by Ferryman). Each phone answer names what it was shown, so
/// it signs exactly the action on the card.
#[must_use]
pub fn on_the_phone(kind: &str) -> bool {
    kind != DIGEST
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

pub(crate) fn question_holds(route: &ProjectRoute, question: &Question) -> bool {
    question.project_id == route.project_id
        && question.asked_by.eq_ignore_ascii_case(&question.signed_by)
        && check_signature(
            Some(&question.signed_by),
            Some(&question.signature),
            &question_payload(question),
            &route.agents,
        ) == SignatureCheck::Valid
}

/// Whether `answer` is the master's, with a delegate's permission judged at `at`. A new answer is
/// judged now; one already on file, when it was given: judged now, every card Josh ever answered
/// on his phone would have come back the day that phone's 30-day permission ran out (7 Jan 2027).
/// A revocation still ends it at any time.
fn answer_holds(
    route: &ProjectRoute,
    question: &Question,
    answer: &Answer,
    at: DateTime<Utc>,
) -> bool {
    let Ok(Some(master)) = crate::master::read_master(route) else {
        return false;
    };
    // A confirmation answered by anything but the phone is no answer: it stays open.
    (!is_confirmation(question) || carries_effect(route, question, answer))
        && answer.question_id == question.id
        && answer.project_id == route.project_id
        && answer.by.eq_ignore_ascii_case(&master.master)
        && answer
            .shown
            .as_ref()
            .is_none_or(|shown| *shown == shown_hash(question))
        && (delegation::authority(
            &route.communications,
            &route.project_id,
            &answer.by,
            &answer.signed_by,
            delegation::IMPROVE,
            at,
        )
        .allowed()
            || may_answer_ask(route, question, &answer.by, &answer.signed_by))
        && check_signature(
            Some(&answer.signed_by),
            Some(&answer.signature),
            &answer_payload(answer),
            &route.agents,
        ) == SignatureCheck::Valid
}

/// Whether `signer` may answer this plain `ask` for `by` under the fleet-wide `answers` card.
fn may_answer_ask(route: &ProjectRoute, question: &Question, by: &str, signer: &str) -> bool {
    question.kind == ASK
        && delegation::authority(
            &route.communications,
            &route.project_id,
            by,
            signer,
            delegation::ANSWERS,
            Utc::now(),
        )
        .allowed()
}

/// A route for a channel read by path alone (an access level, a head, a delegation, a
/// policy), so the answers in it can be checked.
pub(crate) fn route_at(
    channel: &std::path::Path,
    project_id: &str,
    roster: Vec<crate::AgentRoute>,
) -> ProjectRoute {
    ProjectRoute {
        project_id: project_id.to_string(),
        workspace: PathBuf::new(),
        attachment: PathBuf::new(),
        communications: channel.to_path_buf(),
        shared_remote: String::new(),
        git_remote: String::new(),
        git_visibility: String::new(),
        agents: roster,
    }
}

/// The answer file for `id`, as written, checked or not.
pub(crate) fn stored_answer(route: &ProjectRoute, id: &str) -> Option<Answer> {
    serde_json::from_slice(&fs::read(answer_path(route, id)).ok()?).ok()
}

/// Whether `answer` may carry an effect by itself (ADR 0039, 9 Dec 2026): the master's,
/// given after the ask, and signed either by the master's own key (the dashboard) or by a
/// phone key (P-256, Keystore) under the master's `improve` delegation that names what it
/// was shown. A machine-held delegate's answer (a bridge) never does: it records a word,
/// and whatever it should change that bridge signs itself.
///
/// The phone's delegation is judged at the time of the answer, so an approval outlives the
/// delegation's expiry; a revocation of it, or of the phone, ends it.
pub fn carries_effect(route: &ProjectRoute, question: &Question, answer: &Answer) -> bool {
    let Ok(Some(master)) = crate::master::read_master(route) else {
        return false;
    };
    if answer.question_id != question.id
        || answer.project_id != route.project_id
        || !answer.by.eq_ignore_ascii_case(&master.master)
        || answer.answered_at.timestamp() < question.asked_at.timestamp()
        || answer
            .shown
            .as_ref()
            .is_some_and(|shown| *shown != shown_hash(question))
        || check_signature(
            Some(&answer.signed_by),
            Some(&answer.signature),
            &answer_payload(answer),
            &route.agents,
        ) != SignatureCheck::Valid
    {
        return false;
    }
    if answer.signed_by.eq_ignore_ascii_case(&master.master) {
        return !is_confirmation(question);
    }
    let phone = route
        .agents
        .iter()
        .find(|agent| agent.name.eq_ignore_ascii_case(&answer.signed_by))
        .and_then(|agent| agent.public_key.as_deref())
        .is_some_and(delegation::is_phone_key);
    answer.shown.is_some()
        && phone
        && delegation::authority(
            &route.communications,
            &route.project_id,
            &answer.by,
            &answer.signed_by,
            delegation::IMPROVE,
            answer.answered_at,
        )
        .allowed()
}

/// The master's `yes` to exactly the action `text` states, asked under `id`: the answer,
/// when one stands that [`carries_effect`]. The words are the verifier's own, made from
/// what it is checking, so an asker cannot show one action and have another approved: the
/// answer's `shown` binds the words, and the words must be these.
#[must_use]
pub fn approved(route: &ProjectRoute, id: &str, text: &str, yes: &str) -> Option<Answer> {
    let question = read(route, id)?;
    if question.text != text.trim() {
        return None;
    }
    let answer = stored_answer(route, id)?;
    (answer.answer == yes && carries_effect(route, &question, &answer)).then_some(answer)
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
    answer_holds(route, question, &answer, answer.answered_at.min(Utc::now())).then_some(answer)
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

/// Questions still waiting for the master: not answered, and not closed by the lead
/// ([`crate::cards::close`]).
#[must_use]
pub fn pending(route: &ProjectRoute) -> Vec<Question> {
    list(route)
        .into_iter()
        .filter(|(question, answer)| answer.is_none() && !crate::cards::is_closed(route, question))
        .map(|(question, _)| question)
        .collect()
}

/// Held while an answer is checked and written, so two answers arriving at once cannot both
/// be "the first". The system drops it when the holder exits, however it exits. One machine
/// only: two machines answering before they sync still meet as a sync conflict.
fn answer_lock(route: &ProjectRoute, id: &str) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir(route).join(format!(".{id}.lock")))?;
    file.lock()?;
    Ok(file)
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
    if is_confirmation(&question) {
        bail!("{question_id} is approved or denied only on the phone, in the Ferryman app");
    }
    let _first = answer_lock(route, &question.id)?;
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
    ) && !may_answer_ask(route, &question, by, signer.name())
    {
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
    crate::wake::signal("answer", &route.project_id, &question.id);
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
    let _first = answer_lock(route, &question.id)?;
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
            "{} is a {} notice, not a question",
            answer.question_id, question.kind
        )));
    }
    if let Some(why) = held_back(route, &question, &answer.answer) {
        return Ok(Accepted::Refused(why));
    }
    if !answer_holds(route, &question, answer, Utc::now()) {
        return Ok(Accepted::Refused(format!(
            "the answer to {} from {} does not hold (key, delegation, or the ask changed)",
            answer.question_id, answer.signed_by
        )));
    }
    crate::atomic_json(&answer_path(route, &question.id), answer)?;
    crate::wake::signal("answer", &route.project_id, &question.id);
    Ok(Accepted::Filed)
}

/// Why a phone answer cannot take effect yet, when it cannot: an engine-policy question
/// asked before its changes were written down exactly (only the dashboard can apply that
/// one), or a contract Lock the adversary stands against (the dashboard's override does
/// that). Refused, the question stays open for another tap.
fn held_back(route: &ProjectRoute, question: &Question, answer: &str) -> Option<String> {
    if !crate::policy::phone_ready(route, question) {
        return Some(format!(
            "{} was asked before its policy change was written down exactly; answer it on              the dashboard",
            question.id
        ));
    }
    if question.kind == CONTRACT
        && answer.eq_ignore_ascii_case(crate::interface::LOCK)
        && let Some(contract) = crate::interface::contract_for_question(route, &question.id)
    {
        let (policy, _) = crate::policy::effective(&route.communications, &route.project_id);
        return crate::adversary::lock_refusal(route, &policy, &contract);
    }
    None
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
        route_for(dir, "demo", members)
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

    #[test]
    fn one_answers_card_in_the_fleet_home_lets_the_lead_answer_asks_in_every_project() {
        let dir = tempfile::tempdir().unwrap();
        let josh = person("josh", 1);
        let charon = person("charon", 2);
        let demo = route(dir.path(), &[&josh, &charon]);
        let home = route_for(dir.path(), "ferryman", &[&josh, &charon]);
        let yes_no = vec!["approve".to_string(), "decline".to_string()];
        ask(
            &demo,
            &charon,
            "ask-1",
            ASK,
            "Use the S4 key?",
            &yes_no,
            None,
        )
        .unwrap();
        ask(
            &demo,
            &charon,
            "clarify-1",
            CLARIFY,
            "Drop Win7?",
            &yes_no,
            None,
        )
        .unwrap();
        assert!(answer(&demo, "ask-1", "approve", "josh", &charon).is_err());

        let card = ["Approve".to_string(), "Decline".to_string()];
        ask(
            &home,
            &charon,
            "answers-charon",
            DELEGATE_ANSWERS,
            &delegation::answers_text("charon"),
            &card,
            None,
        )
        .unwrap();
        answer(&home, "answers-charon", "Decline", "josh", &josh).unwrap();
        assert!(
            answer(&demo, "ask-1", "approve", "josh", &charon).is_err(),
            "Decline grants nothing"
        );
        fs::remove_file(answer_path(&home, "answers-charon")).unwrap();
        answer(&home, "answers-charon", "Approve", "josh", &josh).unwrap();

        answer(&demo, "ask-1", "approve", "josh", &charon).unwrap();
        assert!(
            answer_to(&demo, &read(&demo, "ask-1").unwrap()).is_some(),
            "the answer verifies"
        );
        assert!(
            answer(&demo, "clarify-1", "approve", "josh", &charon).is_err(),
            "asks only"
        );
    }

    #[test]
    fn answers_arriving_at_once_leave_exactly_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        let josh = person("josh", 1);
        let route = route(dir.path(), &[&josh]);
        let options = vec!["Approve".to_string(), "Deny".to_string()];
        for round in 0..10 {
            let id = format!("run-{round}");
            ask(&route, &josh, &id, HEAD, "Run it?", &options, None).unwrap();
            let start = std::sync::Barrier::new(8);
            let won: Vec<String> = std::thread::scope(|scope| {
                let tries: Vec<_> = (0..8)
                    .map(|n| {
                        let (route, josh, id, start) = (&route, &josh, &id, &start);
                        scope.spawn(move || {
                            start.wait();
                            answer(route, id, &format!("word {n}"), "josh", josh).ok()
                        })
                    })
                    .collect();
                tries
                    .into_iter()
                    .filter_map(|t| t.join().unwrap())
                    .map(|a| a.answer)
                    .collect()
            });
            assert_eq!(won.len(), 1, "round {round}: {won:?}");
            let kept = stored_answer(&route, &id).unwrap();
            assert_eq!(kept.answer, won[0]);
        }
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

        // The digest is a notice: nothing from the phone is filed against it.
        ask(
            &route,
            &wisp,
            "d1",
            DIGEST,
            "Yesterday's improvements",
            &["Read".to_string()],
            None,
        )
        .unwrap();
        let d1 = read(&route, "d1").unwrap();
        let mut read_it = phone_answer(&route, &phone, "d1", Some(shown_hash(&d1)));
        fs::remove_file(answer_path(&route, "d1")).unwrap();
        read_it.answer = "Read".into();
        read_it.signature = phone_sign(&phone, &answer_payload(&read_it));
        assert!(matches!(
            accept_signed(&route, &read_it).unwrap(),
            Accepted::Refused(_)
        ));
        assert!(!answer_path(&route, "d1").exists());
    }

    /// The phone's Approve to a card, as the relay files it: signed by the phone key, naming
    /// what it was shown.
    fn approve_on_phone(
        route: &ProjectRoute,
        key: &p256::ecdsa::SigningKey,
        id: &str,
        option: &str,
    ) -> Accepted {
        let question = read(route, id).unwrap();
        let mut answer = Answer {
            question_id: id.into(),
            project_id: route.project_id.clone(),
            answer: option.into(),
            by: "josh".into(),
            answered_at: Utc::now(),
            signed_by: "phone-josh".into(),
            signature: String::new(),
            shown: Some(shown_hash(&question)),
        };
        answer.signature = phone_sign(key, &answer_payload(&answer));
        accept_signed(route, &answer).unwrap()
    }

    /// A channel mastered by josh, with wisp asking, grouchly an agent, prism-chat a seat and
    /// josh's phone delegated `improve`, as "make this phone a signer" leaves it.
    fn phone_fleet(
        dir: &Path,
    ) -> (
        ProjectRoute,
        AgentIdentity,
        AgentIdentity,
        p256::ecdsa::SigningKey,
    ) {
        crate::licensing::use_machine_state_dir_per_thread(dir.join("state"));
        let josh = person("josh", 1);
        let wisp = person("wisp", 2);
        let grouchly = person("grouchly", 3);
        let mut route = route(dir, &[&josh, &wisp, &grouchly]);
        let (phone, public) = phone_key(7);
        for (name, role, key) in [
            ("phone-josh", crate::DELEGATE_ROLE, public),
            (
                "prism-chat",
                crate::access::SEAT_ROLE,
                person("prism-chat", 4).public_key_hex(),
            ),
        ] {
            let agent = AgentRoute {
                name: name.into(),
                role: role.into(),
                capabilities: Vec::new(),
                public_key: Some(key),
                encryption_key: None,
            };
            crate::register_agent(&route, &agent).unwrap();
            route.agents.push(agent);
        }
        delegation::grant(
            &route.communications,
            "demo",
            &josh,
            "phone-josh",
            &[delegation::IMPROVE.to_string()],
            Some(Utc::now() + chrono::Duration::days(30)),
        )
        .unwrap();
        (route, wisp, grouchly, phone)
    }

    #[test]
    fn a_confirmation_is_answered_by_the_phone_and_by_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let (route, wisp, _, phone) = phone_fleet(dir.path());
        let josh = person("josh", 1);
        let options = vec!["Approve".to_string(), "Deny".to_string()];
        ask(&route, &wisp, "confirm-1", HEAD, "Run it?", &options, None).unwrap();
        // The master's own key is on a machine: refused, and a planted file is no answer.
        assert!(answer(&route, "confirm-1", "Approve", "josh", &josh).is_err());
        let asked = read(&route, "confirm-1").unwrap();
        let mut planted = Answer {
            question_id: "confirm-1".into(),
            project_id: route.project_id.clone(),
            answer: "Approve".into(),
            by: "josh".into(),
            answered_at: Utc::now() + chrono::Duration::seconds(2),
            signed_by: "josh".into(),
            signature: String::new(),
            shown: Some(shown_hash(&asked)),
        };
        planted.signature = josh.sign_bytes(answer_payload(&planted).as_bytes());
        assert!(matches!(
            accept_signed(&route, &planted).unwrap(),
            Accepted::Refused(_)
        ));
        crate::atomic_json(&answer_path(&route, "confirm-1"), &planted).unwrap();
        assert!(answer_to(&route, &asked).is_none());
        assert!(!carries_effect(&route, &asked, &planted));

        assert!(matches!(
            approve_on_phone(&route, &phone, "confirm-1", "Approve"),
            Accepted::Filed
        ));
        let kept = answer_to(&route, &asked).unwrap();
        assert!(carries_effect(&route, &asked, &kept));
    }

    #[test]
    fn a_phone_approve_seats_a_member_and_a_forged_or_inexact_one_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let (route, wisp, _, phone) = phone_fleet(dir.path());
        let level = || crate::access::level_of(&route.communications, "demo", "prism-chat");
        assert_eq!(
            level(),
            crate::access::Level::Worker,
            "a seat starts as a Worker"
        );
        assert!(crate::seat::ask_approval(&route, &wisp, "prism-chat").unwrap());
        assert_eq!(
            read(&route, "seat-prism-chat").unwrap().text,
            "Seat prism-chat as a Member of demo."
        );

        // Another P-256 key signing as the phone: refused at the door, and no Member even
        // if the file is put there by hand.
        let (thief, _) = phone_key(8);
        assert!(matches!(
            approve_on_phone(&route, &thief, "seat-prism-chat", "Approve"),
            Accepted::Refused(_)
        ));
        let question = read(&route, "seat-prism-chat").unwrap();
        let mut forged = Answer {
            question_id: "seat-prism-chat".into(),
            project_id: "demo".into(),
            answer: "Approve".into(),
            by: "josh".into(),
            answered_at: Utc::now(),
            signed_by: "phone-josh".into(),
            signature: String::new(),
            shown: Some(shown_hash(&question)),
        };
        forged.signature = phone_sign(&thief, &answer_payload(&forged));
        crate::atomic_json(&answer_path(&route, "seat-prism-chat"), &forged).unwrap();
        assert_eq!(level(), crate::access::Level::Worker);
        // A worker's own key answering for josh.
        forged.signed_by = "wisp".into();
        forged.signature = wisp.sign_bytes(answer_payload(&forged).as_bytes());
        crate::atomic_json(&answer_path(&route, "seat-prism-chat"), &forged).unwrap();
        assert_eq!(level(), crate::access::Level::Worker);
        fs::remove_file(answer_path(&route, "seat-prism-chat")).unwrap();

        // The phone's own Approve: a Member on every machine that reads the channel.
        assert_eq!(
            approve_on_phone(&route, &phone, "seat-prism-chat", "Approve"),
            Accepted::Filed
        );
        assert_eq!(level(), crate::access::Level::Member);

        // A card whose words are not the exact action approves nothing.
        let mut vague = read(&route, "seat-prism-chat").unwrap();
        vague.text = "Let prism-chat help out.".into();
        vague.signature = wisp.sign_bytes(question_payload(&vague).as_bytes());
        crate::atomic_json(&question_path(&route, "seat-prism-chat"), &vague).unwrap();
        fs::remove_file(answer_path(&route, "seat-prism-chat")).unwrap();
        assert_eq!(
            approve_on_phone(&route, &phone, "seat-prism-chat", "Approve"),
            Accepted::Filed
        );
        assert_eq!(level(), crate::access::Level::Worker);
    }

    #[test]
    fn a_phone_approve_names_a_head_and_lets_an_agent_review() {
        let dir = tempfile::tempdir().unwrap();
        let (route, wisp, grouchly, phone) = phone_fleet(dir.path());
        let channel = route.communications.clone();

        // Head: the agent claims on the phone's Approve, and every machine accepts the claim.
        ask(
            &route,
            &wisp,
            "head-grouchly",
            HEAD,
            &crate::head::approval_text("grouchly", "demo"),
            &["Approve".to_string(), "Decline".to_string()],
            None,
        )
        .unwrap();
        assert!(crate::head::claim(&channel, "demo", &grouchly, None).is_err());
        assert_eq!(
            approve_on_phone(&route, &phone, "head-grouchly", "Approve"),
            Accepted::Filed
        );
        let head = crate::head::claim(&channel, "demo", &grouchly, None).unwrap();
        assert!(matches!(head.order, crate::head::Order::Approval(_)));
        assert_eq!(
            crate::head::current(&channel, "demo")
                .unwrap()
                .unwrap()
                .agent,
            "grouchly"
        );
        // Another agent cannot claim on it.
        assert!(crate::head::claim(&channel, "demo", &wisp, Some("head-grouchly")).is_err());

        // Review: an Approve is a `review` delegation in this project, and nothing more.
        let review = || {
            delegation::authority(
                &channel,
                "demo",
                "josh",
                "wisp",
                delegation::REVIEW,
                Utc::now(),
            )
        };
        assert!(!review().allowed());
        ask(
            &route,
            &grouchly,
            "review-wisp",
            DELEGATE_REVIEW,
            &delegation::review_text("wisp", "demo"),
            &["Approve".to_string(), "Decline".to_string()],
            None,
        )
        .unwrap();
        assert_eq!(
            approve_on_phone(&route, &phone, "review-wisp", "Decline"),
            Accepted::Filed
        );
        assert!(!review().allowed(), "Decline grants nothing");
        fs::remove_file(answer_path(&route, "review-wisp")).unwrap();
        assert_eq!(
            approve_on_phone(&route, &phone, "review-wisp", "Approve"),
            Accepted::Filed
        );
        assert!(review().allowed());
        assert!(
            !delegation::authority(
                &channel,
                "demo",
                "josh",
                "wisp",
                delegation::IMPROVE,
                Utc::now()
            )
            .allowed(),
            "review only"
        );
    }

    #[test]
    fn a_phone_approved_policy_card_applies_exactly_its_change_and_keeps_the_adversary() {
        use crate::policy::{self, AdversaryMode, Policy, PolicyChange, Role};
        let dir = tempfile::tempdir().unwrap();
        let (route, wisp, _, phone) = phone_fleet(dir.path());
        let channel = route.communications.clone();
        let josh = person("josh", 1);
        policy::set_policy(
            &channel,
            "demo",
            Some(Policy {
                adversary: AdversaryMode::Blocking,
                ..Policy::default()
            }),
            &josh,
        )
        .unwrap();
        // A card may not touch the adversary's terms.
        let mut sneaky = PolicyChange::default();
        sneaky
            .prefer
            .insert("adversary".into(), vec!["name:cheap".into()]);
        assert!(policy::ask_change(&route, &wisp, &sneaky).is_err());

        let change = PolicyChange {
            subscription_roles: Some(Role::BUILDING.to_vec()),
            ..PolicyChange::default()
        };
        let (id, asked) = policy::ask_change(&route, &wisp, &change).unwrap();
        assert!(asked);
        let card = read(&route, &id).unwrap();
        assert!(card.text.contains(
            "let subscription engines do plan, build, review and chore work, only within each \
             engine's weekly cap"
        ));
        assert!(policy::phone_ready(&route, &card));
        assert!(
            policy::effective(&channel, "demo")
                .0
                .subscription_roles
                .is_empty()
        );
        assert_eq!(
            approve_on_phone(&route, &phone, &id, "Approve"),
            Accepted::Filed
        );
        let (now, _) = policy::effective(&channel, "demo");
        assert_eq!(now.subscription_roles, Role::BUILDING.to_vec());
        assert!(
            now.protect_subscriptions,
            "within each engine's cap, as the card said"
        );
        assert_eq!(
            now.adversary,
            AdversaryMode::Blocking,
            "the adversary's terms stand"
        );

        // A Block on an engine-down card blocks exactly that engine.
        let down = policy::EngineDown {
            engine: "kimi",
            model: None,
            machine: "grouchly",
            failures: 3,
            error: "500",
            orders: &[],
            started: Utc::now(),
            until: Utc::now() + chrono::Duration::hours(1),
        };
        assert!(policy::ask_engine_down(&route, &wisp, &down).unwrap());
        let (engine_down, _) = list_with_prefix(&route, "engine-down-")
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(
            approve_on_phone(&route, &phone, &engine_down.id, "Block kimi"),
            Accepted::Filed
        );
        let (now, _) = policy::effective(&channel, "demo");
        assert!(
            now.never.contains(&"name:kimi".to_string()),
            "{:?}",
            now.never
        );
        assert_eq!(now.subscription_roles, Role::BUILDING.to_vec());

        // An older card, with no change written beside it, stays on the dashboard.
        ask(
            &route,
            &wisp,
            "free-tier-old",
            POLICY,
            "Block it?",
            &["Block gemini".to_string(), "Keep using it".to_string()],
            None,
        )
        .unwrap();
        assert!(!policy::phone_ready(
            &route,
            &read(&route, "free-tier-old").unwrap()
        ));
        assert!(matches!(
            approve_on_phone(&route, &phone, "free-tier-old", "Block gemini"),
            Accepted::Refused(_)
        ));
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
