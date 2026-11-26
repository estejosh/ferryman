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

/// Number every order in the channel that is not numbered yet, in creation order.
///
/// Returns the count still `pending` (no allocator reachable from here). Idempotent: running it
/// again gives the same numbers.
pub fn number_orders(route: &ProjectRoute) -> Result<usize> {
    let tasks = crate::list_tasks(route)?;
    let Some(allocator) = allocator(route)? else {
        return Ok(tasks.len());
    };
    let file = path(route);
    for task in &tasks {
        take_at(
            &file,
            &allocator,
            Kind::Order,
            &task.order.id,
            &order_title(&task.order),
        )?;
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
}
