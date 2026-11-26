//! The fleet register: every item a person sees has a short number (`FO12`) and its history.
//!
//! Six kinds, each counting from 1 with no gaps, never reused, never renumbered:
//! `FC` communication, `FO` order, `FR` request from an outside system, `FD` decision,
//! `FI` incident, `FV` release.
//!
//! One append-only file per channel (`register.jsonl`), one signed line per number. Only the
//! allocator writes it: the master, and only where the master's key is held. Anywhere else
//! an order shows `pending` until the allocator can number it. The file lock is what keeps two
//! local issuers from sharing a number; a second machine never writes this file.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use ed25519_dalek::Signer;
use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::{AgentIdentity, ProjectRoute, SignatureCheck, check_signature};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Communication,
    Order,
    Request,
    Decision,
    Incident,
    Release,
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Communication,
        Kind::Order,
        Kind::Request,
        Kind::Decision,
        Kind::Incident,
        Kind::Release,
    ];

    pub fn prefix(self) -> &'static str {
        match self {
            Kind::Communication => "FC",
            Kind::Order => "FO",
            Kind::Request => "FR",
            Kind::Decision => "FD",
            Kind::Incident => "FI",
            Kind::Release => "FV",
        }
    }

    /// Accepts a word (`request`) or a prefix (`FR`), in any case.
    pub fn parse(text: &str) -> Option<Kind> {
        let text = text.trim().to_ascii_lowercase();
        Kind::ALL.into_iter().find(|kind| {
            let word = format!("{kind:?}").to_ascii_lowercase();
            text == word || text == kind.prefix().to_ascii_lowercase()
        })
    }
}

/// One numbered item. Never edited or removed once written.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Record {
    pub kind: Kind,
    pub number: u32,
    /// What the number stands for in its own system: an order id, or an outside system's id.
    pub reference: String,
    pub title: String,
    /// The allocator that issued the number; its key signed `signature`.
    pub issued_by: String,
    pub issued_at: DateTime<Utc>,
    pub signature: String,
}

impl Record {
    /// The token a person types and reads: `FO12`.
    pub fn token(&self) -> String {
        format!("{}{}", self.kind.prefix(), self.number)
    }
}

fn payload(
    kind: Kind,
    number: u32,
    reference: &str,
    title: &str,
    by: &str,
    at: DateTime<Utc>,
) -> String {
    // A JSON array: unambiguous whatever the title contains.
    serde_json::to_string(&(kind.prefix(), number, reference, title, by, at.to_rfc3339()))
        .expect("a tuple of strings serializes")
}

/// Where a channel keeps its register.
pub fn path(route: &ProjectRoute) -> PathBuf {
    route.communications.join("register.jsonl")
}

/// Every record, in the order written. A line that does not parse is an error: a register that
/// cannot be read must not be quietly numbered over.
pub fn read_at(path: &Path) -> Result<Vec<Record>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    fs::read_to_string(path)?
        .lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
        .map(|(index, line)| {
            serde_json::from_str(line).with_context(|| format!("register line {}", index + 1))
        })
        .collect()
}

/// Whether a record's signature checks against the channel's roster.
pub fn verified(record: &Record, roster: &[crate::AgentRoute]) -> bool {
    let body = payload(
        record.kind,
        record.number,
        &record.reference,
        &record.title,
        &record.issued_by,
        record.issued_at,
    );
    check_signature(
        Some(&record.issued_by),
        Some(&record.signature),
        &body,
        roster,
    ) == SignatureCheck::Valid
}

/// Give `reference` its number of `kind`, or return the number it already has.
///
/// Idempotent: an item never gets two numbers, so calling this twice is the same as once.
pub fn take_at(
    path: &Path,
    allocator: &AgentIdentity,
    kind: Kind,
    reference: &str,
    title: &str,
) -> Result<Record> {
    if reference.trim().is_empty() {
        bail!("a register item needs a reference");
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // A lock file, not the register itself: the register is appended to, and the lock must
    // hold across the read and the append.
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path.with_file_name("register.lock"))?;
    lock.lock_exclusive()?;

    let records = read_at(path)?;
    if let Some(existing) = records
        .iter()
        .find(|record| record.kind == kind && record.reference == reference)
    {
        return Ok(existing.clone());
    }
    // Never reused, never renumbered: the next number is one past the highest ever written.
    let number = records
        .iter()
        .filter(|record| record.kind == kind)
        .map(|record| record.number)
        .max()
        .unwrap_or(0)
        + 1;
    let issued_at = Utc::now();
    let by = allocator.name();
    let body = payload(kind, number, reference, title, by, issued_at);
    let signature = allocator.signing.sign(body.as_bytes());
    let record = Record {
        kind,
        number,
        reference: reference.to_owned(),
        title: title.to_owned(),
        issued_by: by.to_owned(),
        issued_at,
        signature: hex::encode(signature.to_bytes()),
    };
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{}", serde_json::to_string(&record)?)?;
    Ok(record)
}

/// Split a typed token into its kind (if given) and number: `FO12` and `12` both work.
pub fn parse_token(token: &str) -> Result<(Option<Kind>, u32)> {
    let token = token.trim();
    let split = token
        .find(|c: char| c.is_ascii_digit())
        .with_context(|| format!("{token} is not a register number like FO12"))?;
    let (letters, digits) = token.split_at(split);
    if !digits.chars().all(|c| c.is_ascii_digit()) {
        bail!("{token} is not a register number like FO12");
    }
    let number: u32 = digits
        .parse()
        .with_context(|| format!("{token} is not a register number like FO12"))?;
    if letters.is_empty() {
        return Ok((None, number));
    }
    match Kind::parse(letters) {
        Some(kind) => Ok((Some(kind), number)),
        None => bail!("{letters} is not a register kind (FC, FO, FR, FD, FI, FV)"),
    }
}

/// The record a typed token names. A bare number must match one kind only.
pub fn lookup_in(records: &[Record], token: &str) -> Result<Record> {
    let (kind, number) = parse_token(token)?;
    let mut hits: Vec<Record> = records
        .iter()
        .filter(|record| record.number == number && kind.is_none_or(|k| record.kind == k))
        .cloned()
        .collect();
    match hits.len() {
        0 => bail!("{token} is not in the register"),
        1 => Ok(hits.remove(0)),
        _ => bail!("{number} is in more than one kind: say the kind, e.g. FO{number}"),
    }
}

/// The number an order has, from a register that has already been read.
pub fn order_token(records: &[Record], order_id: &str) -> Option<String> {
    records
        .iter()
        .find(|record| record.kind == Kind::Order && record.reference == order_id)
        .map(Record::token)
}

/// The number an item of `kind` has in this channel, `FC7` and so on; `None` while pending.
pub fn token_of(route: &ProjectRoute, kind: Kind, reference: &str) -> Option<String> {
    read(route)
        .ok()?
        .iter()
        .find(|r| r.kind == kind && r.reference == reference)
        .map(Record::token)
}

/// What a person calls an order: its first line of work, cut short. Never the id.
pub fn order_title(order: &crate::Order) -> String {
    let text = order
        .payload
        .get("title")
        .or_else(|| order.payload.get("task"))
        .and_then(|value| value.as_str())
        .unwrap_or("order");
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("order");
    let first = first.trim_start_matches('#').trim();
    if first.chars().count() > 70 {
        format!("{}...", first.chars().take(67).collect::<String>())
    } else {
        first.to_owned()
    }
}

/// One line of an item's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub at: DateTime<Utc>,
    pub text: String,
    /// `ok`, `unsigned`, `UNVERIFIED`: every line says how far it can be trusted.
    pub signature: &'static str,
}

fn status(check: SignatureCheck) -> &'static str {
    match check {
        SignatureCheck::Valid => "ok",
        SignatureCheck::Unsigned => "unsigned",
        _ => "UNVERIFIED",
    }
}

/// Everything the channel knows about an item, oldest first: its number, and for an order every
/// offer, claim, release, hand-in, review, kill, ledger line and message that names it.
pub fn history(route: &ProjectRoute, record: &Record) -> Vec<Event> {
    let mut events = vec![Event {
        at: record.issued_at,
        text: format!(
            "{} issued by {}: {}",
            record.token(),
            record.issued_by,
            record.title
        ),
        signature: status(if verified(record, &route.agents) {
            SignatureCheck::Valid
        } else {
            SignatureCheck::Invalid
        }),
    }];
    let id = record.reference.as_str();
    let token = record.token();
    if record.kind == Kind::Order
        && let Ok(task) = crate::read_task(route, id)
    {
        let roster = &route.agents;
        events.push(Event {
            at: task.order.created_at,
            text: format!("order issued by {}", task.order.issued_by),
            signature: status(crate::verify_order(&task.order, roster)),
        });
        for o in &task.offers {
            events.push(Event {
                at: o.at,
                text: format!(
                    "offered to {} by {}",
                    o.to.as_deref().unwrap_or("the queue"),
                    o.offered_by
                ),
                signature: status(crate::offer::verify(o, roster)),
            });
        }
        for c in &task.claims {
            events.push(Event {
                at: c.claimed_at,
                text: format!("claimed by {}", c.agent),
                signature: "unsigned",
            });
        }
        for r in &task.releases {
            events.push(Event {
                at: r.at,
                text: format!(
                    "claim of {} released by {}: {}",
                    r.released, r.releaser, r.reason
                ),
                signature: status(crate::verify_release(r, roster)),
            });
        }
        for r in &task.results {
            events.push(Event {
                at: r.submitted_at,
                text: format!("hand-in r{} by {}", r.revision, r.agent),
                signature: status(crate::verify_result(r, roster)),
            });
        }
        for r in &task.reviews {
            events.push(Event {
                at: r.reviewed_at,
                text: format!(
                    "r{} {} by {}{}",
                    r.revision,
                    if r.accepted { "approved" } else { "sent back" },
                    r.reviewer,
                    r.notes
                        .as_deref()
                        .map(|n| format!(": {n}"))
                        .unwrap_or_default()
                ),
                signature: status(crate::verify_review(r, roster)),
            });
        }
    }
    if let Ok(log) = crate::ledger::read_ledger(route) {
        for e in log
            .entries
            .iter()
            .filter(|e| e.reference.as_deref() == Some(id))
        {
            events.push(Event {
                at: e.created_at,
                text: format!("{}: {}", e.kind, e.summary),
                signature: if e.signature.is_none() {
                    "unsigned"
                } else if log.intact {
                    "ok"
                } else {
                    "UNVERIFIED"
                },
            });
        }
    }
    for m in crate::list_messages_with_archive(route).unwrap_or_default() {
        let body = m.payload.to_string();
        if body.contains(id) || body.contains(&token) {
            events.push(Event {
                at: m.created_at,
                text: format!("message from {} to {}", m.sender, m.recipient),
                signature: status(crate::verify_message(&m, &route.agents)),
            });
        }
    }
    events.sort_by_key(|e| e.at);
    events
}

/// The allocator, if its key is on this machine: the channel's master, signing with its own key.
pub fn allocator(route: &ProjectRoute) -> Result<Option<AgentIdentity>> {
    let Some(declaration) = crate::master::read_master(route)? else {
        return Ok(None);
    };
    AgentIdentity::load_existing(&declaration.master, &route.attachment)
}

/// An order id, or the number (`FO12`, `12`) standing for one: what a command was given, as
/// the id the channel files use. A real order id always wins; anything else passes through.
pub fn resolve_order(route: &ProjectRoute, given: &str) -> String {
    if crate::read_task(route, given).is_ok() {
        return given.to_owned();
    }
    let hit = read(route).ok().and_then(|records| {
        let records: Vec<Record> = records
            .into_iter()
            .filter(|r| r.kind == Kind::Order)
            .collect();
        lookup_in(&records, given).ok()
    });
    hit.map_or_else(|| given.to_owned(), |record| record.reference)
}

pub fn read(route: &ProjectRoute) -> Result<Vec<Record>> {
    read_at(&path(route))
}

/// A signed request for a number, filed by a member that is not the allocator. The channel's
/// own folder is the transport: it reaches the allocator when the channel syncs, however late.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Request {
    pub kind: Kind,
    pub reference: String,
    pub title: String,
    pub requested_by: String,
    pub requested_at: DateTime<Utc>,
    pub signature: String,
}

fn request_body(kind: Kind, reference: &str, title: &str, by: &str, at: DateTime<Utc>) -> String {
    payload(kind, 0, reference, title, by, at)
}

fn requests_dir(route: &ProjectRoute) -> PathBuf {
    route.communications.join("register-requests")
}

/// Ask the allocator for a number. One file per item, so asking twice is asking once; the
/// item shows "number pending" until the allocator has served it.
pub fn ask(
    route: &ProjectRoute,
    requester: &AgentIdentity,
    kind: Kind,
    reference: &str,
    title: &str,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    if reference.trim().is_empty() {
        bail!("a register item needs a reference");
    }
    let name = hex::encode(Sha256::digest(format!("{}:{reference}", kind.prefix())));
    let file = requests_dir(route).join(format!("{}.json", &name[..32]));
    if file.exists() {
        return Ok(());
    }
    fs::create_dir_all(requests_dir(route))?;
    let at = Utc::now();
    let by = requester.name();
    let signature = requester
        .signing
        .sign(request_body(kind, reference, title, by, at).as_bytes());
    let request = Request {
        kind,
        reference: reference.to_owned(),
        title: title.to_owned(),
        requested_by: by.to_owned(),
        requested_at: at,
        signature: hex::encode(signature.to_bytes()),
    };
    crate::atomic_json(&file, &request)
}

/// Requests from the roster's members that are signed correctly, oldest first. A request whose
/// signature does not check is ignored: only the roster can ask for a number.
fn requests(route: &ProjectRoute) -> Vec<Request> {
    let Ok(entries) = fs::read_dir(requests_dir(route)) else {
        return Vec::new();
    };
    let mut out: Vec<Request> = entries
        .flatten()
        .filter_map(|e| serde_json::from_slice::<Request>(&fs::read(e.path()).ok()?).ok())
        .filter(|r| {
            check_signature(
                Some(&r.requested_by),
                Some(&r.signature),
                &request_body(
                    r.kind,
                    &r.reference,
                    &r.title,
                    &r.requested_by,
                    r.requested_at,
                ),
                &route.agents,
            ) == SignatureCheck::Valid
        })
        .collect();
    out.sort_by_key(|r| r.requested_at);
    out
}

/// The allocator numbers what members asked for. Returns how many it served (already-numbered
/// items count too: serving is idempotent). Does nothing where the allocator's key is not held.
pub fn serve_requests(route: &ProjectRoute) -> Result<usize> {
    let Some(allocator) = allocator(route)? else {
        return Ok(0);
    };
    let file = path(route);
    let mut served = 0;
    for r in requests(route) {
        take_at(&file, &allocator, r.kind, &r.reference, &r.title)?;
        served += 1;
    }
    Ok(served)
}

/// Any identity of the roster whose key is on this machine: who asks the allocator, when this
/// machine is not it.
fn local_requester(route: &ProjectRoute) -> Option<AgentIdentity> {
    route.agents.iter().find_map(|a| {
        AgentIdentity::load_existing(&a.name, &route.attachment)
            .ok()
            .flatten()
    })
}

/// Number one item: issue it where the allocator's key is, otherwise ask the allocator over the
/// transport and return `None` (number pending). Never fails the caller's own work.
pub fn number_item(
    route: &ProjectRoute,
    kind: Kind,
    reference: &str,
    title: &str,
) -> Option<Record> {
    if let Ok(Some(allocator)) = allocator(route) {
        return take_at(&path(route), &allocator, kind, reference, title).ok();
    }
    if let Some(me) = local_requester(route) {
        let _ = ask(route, &me, kind, reference, title);
    }
    None
}

fn clip(text: &str) -> String {
    if text.chars().count() > 70 {
        format!("{}...", text.chars().take(67).collect::<String>())
    } else {
        text.to_owned()
    }
}

fn first_line(text: &str) -> String {
    clip(
        text.lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("question"),
    )
}

/// Number a question put to the operator (`FC`). Best effort, once per question.
pub fn number_question(route: &ProjectRoute, id: &str, text: &str) -> Option<Record> {
    number_item(route, Kind::Communication, id, &first_line(text))
}

/// What a person reads for an order: its number (`FO12`), or `number pending`. Never the long id.
pub fn label(route: &ProjectRoute, order_id: &str) -> String {
    read(route)
        .ok()
        .and_then(|records| order_token(&records, order_id))
        .unwrap_or_else(|| "number pending".to_owned())
}

/// Number every order in the channel that is not numbered yet, in creation order, and serve
/// what other members asked for.
///
/// Returns the count still `pending` (no allocator reachable from here; those are asked for
/// over the transport). Idempotent: running it again gives the same numbers.
pub fn number_orders(route: &ProjectRoute) -> Result<usize> {
    let tasks = crate::list_tasks(route)?;
    if allocator(route)?.is_none() {
        let known = read(route)?;
        let mut pending = 0;
        for task in &tasks {
            if order_token(&known, &task.order.id).is_none() {
                pending += 1;
                number_item(
                    route,
                    Kind::Order,
                    &task.order.id,
                    &order_title(&task.order),
                );
            }
        }
        return Ok(pending);
    }
    serve_requests(route)?;
    for task in &tasks {
        number_item(
            route,
            Kind::Order,
            &task.order.id,
            &order_title(&task.order),
        );
    }
    Ok(0)
}

/// Issue a number for an item from outside the channel (`ferry register take`).
pub fn take(route: &ProjectRoute, kind: Kind, reference: &str, title: &str) -> Result<Record> {
    let Some(allocator) = allocator(route)? else {
        bail!("number pending: the allocator's key is not on this machine");
    };
    take_at(&path(route), &allocator, kind, reference, title)
}

/// Like [`take`], but a member that is not the allocator asks it over the transport and gets
/// `None` (pending) instead of an error.
pub fn take_or_ask(
    route: &ProjectRoute,
    kind: Kind,
    reference: &str,
    title: &str,
) -> Result<Option<Record>> {
    if allocator(route)?.is_some() {
        return take(route, kind, reference, title).map(Some);
    }
    let me = local_requester(route).context("no member key on this machine to ask with")?;
    ask(route, &me, kind, reference, title)?;
    Ok(None)
}

/// What a rebuild found.
#[derive(Debug, Default)]
pub struct Rebuilt {
    /// Items still waiting for the allocator.
    pub pending: usize,
    /// Numbered, but their own signature does not check (or the ledger chain is broken).
    pub unverified: Vec<String>,
    /// Records it could not place under a kind.
    pub unplaced: Vec<String>,
}

/// Which kind a ledger line is, if it is one a person is told about.
pub fn ledger_kind(kind: &str) -> Option<Kind> {
    match kind {
        "engine-fault" | "interrupt" | "incident" => Some(Kind::Incident),
        "grant" | "grant-renew" | "grant-revoke" | "decision" => Some(Kind::Decision),
        "release" => Some(Kind::Release),
        _ => None,
    }
}

/// The reference a ledger line is numbered under: a hash of the line's identity, so the same
/// line gets the same number whether it is numbered when written or by a later rebuild.
pub fn ledger_reference(entry: &crate::ledger::LedgerEntry) -> String {
    use sha2::{Digest, Sha256};
    let key = hex::encode(Sha256::digest(format!(
        "{}|{}|{}|{}",
        entry.kind,
        entry.actor,
        entry.created_at.to_rfc3339(),
        entry.summary
    )));
    format!("ledger:{}", &key[..16])
}

/// Number a ledger line as it is written, if it is a decision, incident or release (FD, FI, FV).
/// Best effort: the ledger write never fails because numbering did.
pub fn number_ledger_entry(route: &ProjectRoute, entry: &crate::ledger::LedgerEntry) {
    if let Some(kind) = ledger_kind(&entry.kind) {
        number_item(route, kind, &ledger_reference(entry), &clip(&entry.summary));
    }
}

type Item = (DateTime<Utc>, Kind, String, String, bool);

/// Number the channel's whole history, oldest first: orders, questions, messages to the master
/// and ledger lines. Same channel, same numbers, however often it runs. Nothing is dropped:
/// what cannot be verified is numbered and listed as unverified.
pub fn rebuild(route: &ProjectRoute) -> Result<Rebuilt> {
    let mut items: Vec<Item> = Vec::new();
    let mut out = Rebuilt::default();
    for t in crate::list_tasks(route)? {
        let ok = crate::verify_order(&t.order, &route.agents) == SignatureCheck::Valid;
        items.push((
            t.order.created_at,
            Kind::Order,
            t.order.id.clone(),
            order_title(&t.order),
            ok,
        ));
    }
    for (q, ok) in crate::questions::list_raw(route) {
        items.push((
            q.asked_at,
            Kind::Communication,
            q.id.clone(),
            first_line(&q.text),
            ok,
        ));
    }
    let master = crate::master::read_master(route)?.map(|m| m.master);
    for m in crate::list_messages_with_archive(route).unwrap_or_default() {
        let to_master = master
            .as_deref()
            .is_some_and(|x| x.eq_ignore_ascii_case(&m.recipient));
        if m.reply_required && to_master {
            let ok = crate::verify_message(&m, &route.agents) == SignatureCheck::Valid;
            items.push((
                m.created_at,
                Kind::Communication,
                m.id.clone(),
                format!("message from {}", m.sender),
                ok,
            ));
        }
    }
    if let Ok(log) = crate::ledger::read_ledger(route) {
        for e in &log.entries {
            let Some(kind) = ledger_kind(&e.kind) else {
                // Order, claim, result and review lines live under their order's number.
                if !matches!(e.kind.as_str(), "order" | "claim" | "result" | "review") {
                    out.unplaced
                        .push(format!("ledger line '{}': {}", e.kind, clip(&e.summary)));
                }
                continue;
            };
            items.push((
                e.created_at,
                kind,
                ledger_reference(e),
                clip(&e.summary),
                log.intact,
            ));
        }
    }
    items.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
    let allocator = allocator(route)?;
    let me = local_requester(route);
    let known = read(route)?;
    for (_, kind, reference, title, ok) in items {
        let title = if ok {
            title
        } else {
            format!("{title} (unverified)")
        };
        if let Some(a) = &allocator {
            let r = take_at(&path(route), a, kind, &reference, &title)?;
            if !ok {
                out.unverified.push(r.token());
            }
        } else if !known
            .iter()
            .any(|r| r.kind == kind && r.reference == reference)
        {
            out.pending += 1;
            if let Some(me) = &me {
                ask(route, me, kind, &reference, &title)?;
            }
        }
    }
    if allocator.is_some() {
        serve_requests(route)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentRoute, Order};
    use serde_json::json;

    fn identity() -> AgentIdentity {
        AgentIdentity::from_seed("josh", [7u8; 32])
    }

    #[test]
    fn three_orders_number_in_order_and_show_by_token() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("register.jsonl");
        let id = identity();
        for (reference, title) in [("ord-a", "one"), ("ord-b", "two"), ("ord-c", "three")] {
            take_at(&file, &id, Kind::Order, reference, title).unwrap();
        }
        let records = read_at(&file).unwrap();
        let tokens: Vec<String> = records.iter().map(Record::token).collect();
        assert_eq!(tokens, ["FO1", "FO2", "FO3"]);
        assert_eq!(lookup_in(&records, "FO2").unwrap().title, "two");
        assert_eq!(lookup_in(&records, "3").unwrap().reference, "ord-c");
        assert!(lookup_in(&records, "FO9").is_err());
    }

    #[test]
    fn an_item_never_gets_two_numbers_and_kinds_count_apart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("register.jsonl");
        let id = identity();
        let first = take_at(&file, &id, Kind::Order, "ord-a", "one").unwrap();
        let again = take_at(&file, &id, Kind::Order, "ord-a", "one").unwrap();
        assert_eq!(first, again);
        let request = take_at(&file, &id, Kind::Request, "ext-1", "outside").unwrap();
        assert_eq!(request.token(), "FR1");
        assert_eq!(read_at(&file).unwrap().len(), 2);
    }

    #[test]
    fn concurrent_issuers_never_share_a_number() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("register.jsonl");
        std::thread::scope(|scope| {
            for n in 0..8 {
                let file = file.clone();
                scope.spawn(move || {
                    let id = identity();
                    take_at(&file, &id, Kind::Order, &format!("ord-{n}"), "t").unwrap();
                });
            }
        });
        let mut numbers: Vec<u32> = read_at(&file).unwrap().iter().map(|r| r.number).collect();
        numbers.sort();
        assert_eq!(numbers, (1..=8).collect::<Vec<u32>>());
    }

    #[test]
    fn a_signed_record_verifies_and_a_tampered_one_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("register.jsonl");
        let id = identity();
        let mut record = take_at(&file, &id, Kind::Order, "ord-a", "one").unwrap();
        let roster = vec![crate::AgentRoute {
            name: id.name().into(),
            role: "operator".into(),
            capabilities: Vec::new(),
            public_key: Some(id.public_key_hex()),
            encryption_key: None,
        }];
        assert!(verified(&record, &roster));
        record.title = "changed".into();
        assert!(!verified(&record, &roster));
    }

    /// A channel whose master is `josh`; his key sits in `attachment`, so this machine allocates.
    fn channel(dir: &std::path::Path, master_key_here: bool) -> (AgentIdentity, ProjectRoute) {
        let communications = dir.join("demo-ferryman");
        fs::create_dir_all(&communications).unwrap();
        let josh = AgentIdentity::load_or_create_in(
            "josh",
            &dir.join("attachment"),
            Some(dir.join("machine")),
        )
        .unwrap();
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
        // Declared master: josh when his key is here, else someone whose key is not on this machine.
        let master = if master_key_here {
            AgentIdentity::from_seed(josh.name(), josh.seed_bytes())
        } else {
            AgentIdentity::from_seed("carol", [3u8; 32])
        };
        let josh_route = AgentRoute {
            name: josh.name().into(),
            role: "operator".into(),
            capabilities: Vec::new(),
            public_key: Some(josh.public_key_hex()),
            encryption_key: None,
        };
        let carol_route = AgentRoute {
            name: "carol".into(),
            role: "operator".into(),
            capabilities: Vec::new(),
            public_key: Some(AgentIdentity::from_seed("carol", [3u8; 32]).public_key_hex()),
            encryption_key: None,
        };
        for agent in [josh_route, carol_route] {
            crate::register_agent(&route, &agent).unwrap();
            route.agents.push(agent);
        }
        crate::master::initialize_master(&route, &master, master.name()).unwrap();
        (josh, route)
    }

    fn order(id: &str, task: &str) -> Order {
        Order {
            id: id.into(),
            project_id: "demo".into(),
            issued_by: "josh".into(),
            assigned_to: None,
            created_at: Utc::now(),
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
        }
    }

    #[test]
    fn three_orders_list_by_number_and_no_long_id_shows() {
        let dir = tempfile::tempdir().unwrap();
        let (_josh, route) = channel(dir.path(), true);
        for (id, task) in [
            ("t-long-id-1", "fix the login page"),
            ("t-long-id-2", "write the report"),
            ("t-long-id-3", "tidy the readme"),
        ] {
            crate::issue_order(&route, &order(id, task)).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(number_orders(&route).unwrap(), 0);
        let numbers = read(&route).unwrap();
        let tasks = crate::list_tasks(&route).unwrap();
        let lines: Vec<String> = tasks
            .iter()
            .map(|task| {
                format!(
                    "{} {} {}",
                    order_token(&numbers, &task.order.id).unwrap(),
                    order_title(&task.order),
                    task.holder().unwrap_or("-")
                )
            })
            .collect();
        assert_eq!(
            lines,
            [
                "FO1 fix the login page -",
                "FO2 write the report -",
                "FO3 tidy the readme -",
            ]
        );
        assert!(lines.iter().all(|line| !line.contains("t-long-id")));
        // Running it again gives the same numbers: rebuild is idempotent.
        number_orders(&route).unwrap();
        assert_eq!(read(&route).unwrap(), numbers);
    }

    #[test]
    fn orders_are_pending_when_the_allocators_key_is_not_here() {
        let dir = tempfile::tempdir().unwrap();
        let (_josh, route) = channel(dir.path(), false);
        crate::issue_order(&route, &order("t-1", "fix the login page")).unwrap();
        assert_eq!(number_orders(&route).unwrap(), 1);
        assert!(read(&route).unwrap().is_empty());
        assert!(take(&route, Kind::Request, "ext-1", "outside").is_err());
    }

    #[test]
    fn a_number_stands_for_its_order_and_its_history_reads_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let (_josh, route) = channel(dir.path(), true);
        crate::issue_order(&route, &order("t-long-id-1", "fix the login page")).unwrap();
        number_orders(&route).unwrap();
        assert_eq!(resolve_order(&route, "FO1"), "t-long-id-1");
        assert_eq!(resolve_order(&route, "1"), "t-long-id-1");
        assert_eq!(resolve_order(&route, "t-long-id-1"), "t-long-id-1");
        assert_eq!(resolve_order(&route, "FO7"), "FO7");
        crate::claim_order(&route, "t-long-id-1", "josh").unwrap();
        let record = lookup_in(&read(&route).unwrap(), "FO1").unwrap();
        let events = history(&route, &record);
        let text: Vec<&str> = events.iter().map(|e| e.text.as_str()).collect();
        assert!(
            text.iter().any(|t| t.starts_with("FO1 issued by josh")),
            "{text:?}"
        );
        assert!(text.contains(&"claimed by josh"), "{text:?}");
        assert!(events.windows(2).all(|w| w[0].at <= w[1].at));
    }

    #[test]
    fn kind_words_and_prefixes_parse() {
        assert_eq!(Kind::parse("request"), Some(Kind::Request));
        assert_eq!(Kind::parse("FO"), Some(Kind::Order));
        assert_eq!(Kind::parse("nope"), None);
    }

    #[test]
    fn a_member_asks_the_allocator_over_the_transport_and_forgeries_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let (josh, route) = channel(dir.path(), true);
        let carol = AgentIdentity::from_seed("carol", [3u8; 32]);
        let mallory = AgentIdentity::from_seed("mallory", [9u8; 32]);
        ask(&route, &carol, Kind::Request, "ext-1", "from carol").unwrap();
        ask(&route, &carol, Kind::Request, "ext-1", "from carol").unwrap();
        ask(&route, &mallory, Kind::Request, "ext-2", "forged").unwrap();
        // The allocator issues at the same time as a member asks: no shared number.
        let own = number_item(&route, Kind::Request, "ext-3", "from josh").unwrap();
        assert_eq!(serve_requests(&route).unwrap(), 1);
        let records = read(&route).unwrap();
        let mut tokens: Vec<String> = records.iter().map(Record::token).collect();
        tokens.sort();
        assert_eq!(tokens, ["FR1", "FR2"]);
        assert_eq!(own.issued_by, josh.name());
        assert!(records.iter().all(|r| r.reference != "ext-2"));
        // Serving again changes nothing.
        serve_requests(&route).unwrap();
        assert_eq!(read(&route).unwrap(), records);
    }

    #[test]
    fn offline_items_are_asked_for_and_show_pending_until_served() {
        let dir = tempfile::tempdir().unwrap();
        let (_josh, route) = channel(dir.path(), false);
        crate::issue_order(&route, &order("t-1", "fix the login page")).unwrap();
        assert_eq!(number_orders(&route).unwrap(), 1);
        assert!(read(&route).unwrap().is_empty());
        // Asking twice is asking once: one request file.
        number_orders(&route).unwrap();
        assert_eq!(fs::read_dir(requests_dir(&route)).unwrap().count(), 1);
        assert_eq!(requests(&route)[0].reference, "t-1");
        assert!(
            take_or_ask(&route, Kind::Request, "ext-1", "x")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn an_order_issued_while_the_allocator_is_away_gets_its_number_when_it_is_back() {
        let dir = tempfile::tempdir().unwrap();
        let (_josh, allocator_view) = channel(dir.path(), true);
        crate::issue_order(&allocator_view, &order("t-1", "fix the login page")).unwrap();
        // This machine holds no allocator key: the order is pending, and nothing is written.
        let mut member_view = allocator_view.clone();
        member_view.attachment = dir.path().join("member-machine");
        assert_eq!(number_orders(&member_view).unwrap(), 1);
        assert_eq!(label(&member_view, "t-1"), "number pending");
        assert!(read(&member_view).unwrap().is_empty());
        // The allocator is back on its next pass: it numbers the order once.
        assert_eq!(number_orders(&allocator_view).unwrap(), 0);
        assert_eq!(number_orders(&allocator_view).unwrap(), 0);
        assert_eq!(label(&member_view, "t-1"), "FO1");
        assert_eq!(read(&allocator_view).unwrap().len(), 1);
        assert_eq!(number_orders(&member_view).unwrap(), 0);
    }

    #[test]
    fn questions_get_fc_numbers_and_rebuild_numbers_the_whole_history_the_same_every_time() {
        let dir = tempfile::tempdir().unwrap();
        let (josh, route) = channel(dir.path(), true);
        crate::questions::ask(
            &route,
            &josh,
            "ask-1",
            "ask",
            "Ship it?\nWhy: ready",
            &[],
            None,
        )
        .unwrap();
        assert_eq!(
            token_of(&route, Kind::Communication, "ask-1").as_deref(),
            Some("FC1")
        );
        crate::issue_order(&route, &order("t-1", "one")).unwrap();
        crate::ledger::append_ledger_entry(
            &route,
            &josh,
            "engine-fault",
            "josh",
            "engine down",
            None,
        )
        .unwrap();
        crate::ledger::append_ledger_entry(&route, &josh, "grant", "josh", "access given", None)
            .unwrap();
        crate::ledger::append_ledger_entry(&route, &josh, "mystery", "josh", "odd", None).unwrap();
        let first = rebuild(&route).unwrap();
        let after_first = read(&route).unwrap();
        let tokens: Vec<String> = after_first.iter().map(Record::token).collect();
        for want in ["FC1", "FO1", "FI1", "FD1"] {
            assert!(tokens.contains(&want.to_string()), "{want} in {tokens:?}");
        }
        assert_eq!(first.unplaced.len(), 1, "{:?}", first.unplaced);
        rebuild(&route).unwrap();
        assert_eq!(read(&route).unwrap(), after_first);
    }

    #[test]
    fn decisions_incidents_and_releases_are_numbered_as_they_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let (josh, route) = channel(dir.path(), true);
        for (kind, summary) in [
            ("grant", "access given"),
            ("engine-fault", "engine down"),
            ("release", "v1 out"),
            ("review", "not a number"),
        ] {
            crate::ledger::append_ledger_entry(&route, &josh, kind, "josh", summary, None).unwrap();
        }
        let tokens: Vec<String> = read(&route).unwrap().iter().map(Record::token).collect();
        assert_eq!(tokens, ["FD1", "FI1", "FV1"]);
        // Rebuild finds the same lines under the same references: nothing new is numbered.
        rebuild(&route).unwrap();
        assert_eq!(read(&route).unwrap().len(), 3);
    }
}
