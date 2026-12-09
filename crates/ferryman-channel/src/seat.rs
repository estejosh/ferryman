//! Seats: one identity, key and charter for one chat session (an AI app) on one project.
//!
//! A chat session used to sign as the machine's worker on the command line and as a shared
//! chat identity through MCP. Its orders looked like a worker's or the head's, it had no
//! charter, and a worker claimed its report ten seconds after it was filed. A seat fixes
//! that: the session has its own name, key and charter, and the work queue keeps away from
//! anything that is its own.
//!
//! * `create` mints the key (machine keystore), puts the seat on the roster under
//!   [`SEAT_ROLE`] and writes its charter into the channel. Until the master signs a grant
//!   (`approve`, one tap) the seat is a Worker: it can claim, submit and talk, not file.
//! * [`SEAT_ROLE`] orders are never offered to anyone but the seat: see [`held_for_seat`].
//! * The charter is read back with [`charter`], by the seat's own name.

use std::fs;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::access::{Level, SEAT_ROLE};
use crate::{AgentIdentity, AgentRoute, Order, ProjectRoute, canonical_agent_name};

/// What a seat is for and may touch, in its own words. Plain text; the master reads it
/// when approving.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Charter {
    pub seat: String,
    pub project: String,
    pub text: String,
    /// May the seat hand an order to another name (`to`)? Off unless the master or the
    /// operator said so at `create`: a seat files its own reports and asks, and a charter
    /// written before this field existed reads as off.
    #[serde(default)]
    pub may_assign: bool,
}

fn charter_path(route: &ProjectRoute, seat: &str) -> std::path::PathBuf {
    route
        .communications
        .join("seats")
        .join(format!("{}.json", canonical_agent_name(seat)))
}

/// Make the seat: key, roster entry, charter. Idempotent for the same key; refuses a name
/// another key already holds (first key wins) and the master's own name. An existing
/// charter is kept as it is.
///
/// # Errors
/// The alias is not path-safe, it is the master, or the roster holds a different key for it.
pub fn create(
    route: &ProjectRoute,
    alias: &str,
    charter_text: &str,
    may_assign: bool,
) -> Result<AgentIdentity> {
    let name = canonical_agent_name(alias);
    if !crate::is_safe_component(&name) {
        bail!("a seat alias is letters, digits, '.', '-' and '_'");
    }
    if crate::master::read_master(route)
        .ok()
        .flatten()
        .is_some_and(|m| canonical_agent_name(&m.master) == name)
    {
        bail!("'{name}' is the master; a seat is never the master");
    }
    let identity = AgentIdentity::load_or_create(&name, &route.attachment)?;
    let encryption = crate::secrets::EncryptionIdentity::load_or_create(&name, &route.attachment)?;
    crate::register_agent_key(
        route,
        &AgentRoute {
            name: name.clone(),
            role: SEAT_ROLE.to_string(),
            capabilities: vec!["messages.receive".to_string()],
            public_key: None,
            encryption_key: Some(encryption.public_key_hex()),
        },
        &identity,
    )?;
    let path = charter_path(route, &name);
    if !path.exists() {
        fs::create_dir_all(path.parent().unwrap_or(&route.communications))?;
        let text = if charter_text.trim().is_empty() {
            format!(
                "Chat session '{name}' on {}: reports, asks and reviews. It does not run fleet work.",
                route.project_id
            )
        } else {
            charter_text.trim().to_string()
        };
        let charter = Charter {
            seat: name,
            project: route.project_id.clone(),
            text,
            may_assign,
        };
        fs::write(&path, serde_json::to_vec_pretty(&charter)?)?;
    }
    Ok(identity)
}

/// The master's one tap: sign the seat in as a Member.
///
/// # Errors
/// As [`crate::access::set_level`]: the signer is not the master, or the seat is unknown.
pub fn approve(route: &ProjectRoute, master: &AgentIdentity, alias: &str) -> Result<()> {
    if !is_seat(route, alias) {
        bail!("'{alias}' is not a seat on {}", route.project_id);
    }
    crate::access::set_level(route, master, alias, Level::Member).map(|_| ())
}

/// The words of the card that asks the master to seat `alias` (question id `seat-<alias>`):
/// exactly the action an Approve takes.
#[must_use]
pub fn approval_text(project: &str, alias: &str) -> String {
    format!(
        "Seat {} as a Member of {project}.",
        canonical_agent_name(alias)
    )
}

/// File the card that asks the master to seat `alias` as a Member. Approving it, on the
/// dashboard or the phone, is the Member grant: see [`approved`]. Returns whether it was
/// asked now.
///
/// # Errors
/// As [`crate::questions::ask`].
pub fn ask_approval(route: &ProjectRoute, asker: &AgentIdentity, alias: &str) -> Result<bool> {
    let name = canonical_agent_name(alias);
    crate::questions::ask(
        route,
        asker,
        &format!("seat-{name}"),
        crate::questions::SEAT,
        &approval_text(&route.project_id, &name),
        &["Approve".to_string(), "Decline".to_string()],
        None,
    )
}

/// Whether the master approved seating `alias` as a Member on its card, from the dashboard
/// or the phone (ADR 0039, 9 Dec 2026). Every machine checks the answer itself; a master
/// signed level for the name, when there is one, still comes first.
#[must_use]
pub fn approved(route: &ProjectRoute, alias: &str) -> bool {
    let name = canonical_agent_name(alias);
    crate::questions::approved(
        route,
        &format!("seat-{name}"),
        &approval_text(&route.project_id, &name),
        "Approve",
    )
    .is_some()
}

/// The names on the roster under [`SEAT_ROLE`], canonical.
#[must_use]
pub fn names(route: &ProjectRoute) -> Vec<String> {
    let mut agents = crate::read_agent_roster(&route.communications).unwrap_or_default();
    agents.extend(route.agents.iter().cloned());
    agents
        .into_iter()
        .filter(|a| a.role == SEAT_ROLE)
        .map(|a| canonical_agent_name(&a.name))
        .collect()
}

#[must_use]
pub fn is_seat(route: &ProjectRoute, name: &str) -> bool {
    names(route).contains(&canonical_agent_name(name))
}

/// This seat's charter, if it has one. The seat's own, never a worker's.
#[must_use]
pub fn charter(route: &ProjectRoute, seat: &str) -> Option<Charter> {
    let charter: Charter =
        serde_json::from_slice(&fs::read(charter_path(route, seat)).ok()?).ok()?;
    (canonical_agent_name(&charter.seat) == canonical_agent_name(seat)).then_some(charter)
}

/// The charter check on filing. A seat may file an order for itself (a report, an ask) at
/// any time. It may hand an order to another name only when its charter says `may_assign`;
/// with no charter on disk it may not. Anything not filed by a seat is not this check's
/// business.
///
/// # Errors
/// The seat hands work to another name and its charter does not allow that.
pub fn check_filing(route: &ProjectRoute, order: &Order) -> Result<()> {
    let issuer = canonical_agent_name(&order.issued_by);
    if !is_seat(route, &issuer) {
        return Ok(());
    }
    let Some(to) = order.assigned_to.as_deref().map(canonical_agent_name) else {
        return Ok(());
    };
    if to == issuer || charter(route, &issuer).is_some_and(|c| c.may_assign) {
        return Ok(());
    }
    bail!(
        "seat '{issuer}' may not hand work to '{to}': its charter does not allow it. A seat \
         files its own reports and asks; make it with --may-assign to let it address others"
    )
}

/// Whom an open order is for, among seats: `Some(seat)` when only that seat may take it.
///
/// An order addressed to a seat is the seat's. So is one a seat filed with no address: a
/// report or an ask the seat will track itself. To get fleet work done a seat addresses a
/// machine (`--to`).
///
/// Except a request (`ask:`, `vps:`, `refused:`): those are for the project's head, which
/// answers one by claiming it. Held for the seat, no head could end it, and Hone's went
/// unanswered from the moment its seat was approved (5 Dec).
#[must_use]
pub fn held_for_seat(order: &Order, assignee: Option<&str>, seats: &[String]) -> Option<String> {
    let who = match assignee {
        Some(a) => canonical_agent_name(a),
        None if is_request(order) => return None,
        None => canonical_agent_name(&order.issued_by),
    };
    seats.contains(&who).then_some(who)
}

/// The prefixes the head's intake ends (Charon: answered, routed, rejected or a tap).
fn is_request(order: &Order) -> bool {
    let text = crate::work::task_text(order)
        .trim_start()
        .to_ascii_lowercase();
    ["ask:", "vps:", "refused:"]
        .iter()
        .any(|p| text.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Order, TaskResult};
    use chrono::Utc;

    fn route(dir: &std::path::Path) -> ProjectRoute {
        let workspace = dir.join("project");
        let attachment = workspace.join(".ferryman");
        let communications = attachment.join("ferryman");
        fs::create_dir_all(&communications).unwrap();
        ProjectRoute {
            project_id: "alpha".into(),
            workspace,
            attachment,
            communications,
            shared_remote: String::new(),
            git_remote: String::new(),
            git_visibility: "private".into(),
            agents: Vec::new(),
        }
    }

    /// What went wrong: a chat session filed a report and a worker claimed it seconds later.
    /// A seat files a report; no worker is offered it; the seat claims and submits it.
    #[test]
    fn a_seats_report_is_never_offered_to_a_worker_and_the_seat_can_finish_it() {
        let dir = tempfile::tempdir().unwrap();
        crate::licensing::use_machine_state_dir_per_thread(dir.path().join("state"));
        let mut route = route(dir.path());
        let worker = AgentIdentity::load_or_create("worker-a", &route.attachment).unwrap();
        crate::register_agent(
            &route,
            &AgentRoute {
                name: "worker-a".into(),
                role: "worker".into(),
                capabilities: Vec::new(),
                public_key: Some(worker.public_key_hex()),
                encryption_key: None,
            },
        )
        .unwrap();
        let seat = create(
            &route,
            "reports-chat",
            "Reports for the chat session.",
            false,
        )
        .unwrap();
        let roster = crate::read_agent_roster(&route.communications).unwrap();
        route.agents = roster.clone();
        assert!(
            roster
                .iter()
                .any(|a| a.name == "reports-chat" && a.role == SEAT_ROLE)
        );
        assert_eq!(
            charter(&route, "reports-chat").unwrap().text,
            "Reports for the chat session."
        );
        assert!(
            charter(&route, "worker-a").is_none(),
            "a worker has no seat charter"
        );

        let mut order = Order {
            id: "o-report".into(),
            project_id: "alpha".into(),
            issued_by: "reports-chat".into(),
            assigned_to: None,
            created_at: Utc::now(),
            payload: serde_json::json!({ "task": "report: the thing broke" }),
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
        seat.sign_order(&mut order);
        crate::issue_order(&route, &order).unwrap();

        // The worker never sees it, and neither does a worker named for the machine segment.
        assert!(crate::work_for(&route, "worker-a").unwrap().is_empty());
        assert!(crate::work_for(&route, "other-worker").unwrap().is_empty());
        // An order addressed to the seat is the seat's too.
        let mut addressed = order.clone();
        addressed.id = "o-to-seat".into();
        addressed.issued_by = "worker-a".into();
        addressed.assigned_to = Some("reports-chat".into());
        addressed.signature = None;
        worker.sign_order(&mut addressed);
        crate::issue_order(&route, &addressed).unwrap();
        assert!(crate::work_for(&route, "worker-a").unwrap().is_empty());

        // Nor can a worker claim it by id (the CLI and MCP claim path both come here).
        assert!(crate::claim_order(&route, "o-report", "worker-a").is_err());
        assert!(crate::claim_order(&route, "o-report", "other-worker").is_err());

        // The seat sees both, claims its report and submits it.
        let mine = crate::work_for(&route, "reports-chat").unwrap();
        assert_eq!(mine.len(), 2);
        crate::claim_order(&route, "o-report", "reports-chat").unwrap();
        let mut result = TaskResult {
            order_id: "o-report".into(),
            agent: "reports-chat".into(),
            revision: 1,
            submitted_at: Utc::now(),
            payload: serde_json::json!({ "text": "done" }),
            signed_by: None,
            signature: None,
        };
        seat.sign_result(&mut result);
        crate::submit_result(&route, &result).unwrap();
        let task = crate::read_task(&route, "o-report").unwrap();
        assert!(matches!(task.state(), crate::TaskState::Done));
    }

    fn order(id: &str, issuer: &str, to: Option<&str>) -> Order {
        Order {
            id: id.into(),
            project_id: "alpha".into(),
            issued_by: issuer.into(),
            assigned_to: to.map(Into::into),
            created_at: Utc::now(),
            payload: serde_json::json!({ "task": "x" }),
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
    fn a_seats_request_is_for_the_head_and_its_report_stays_its_own() {
        let seats = vec!["hone-chat".to_string()];
        let mut ask = order("o-ask", "hone-chat", None);
        ask.payload = serde_json::json!({ "task": "ask: [hone] upgrade the nodes" });
        assert_eq!(held_for_seat(&ask, None, &seats), None);
        let report = order("o-report", "hone-chat", None);
        assert_eq!(
            held_for_seat(&report, None, &seats),
            Some("hone-chat".into())
        );
        // Addressed to the seat, it is the seat's whatever it says.
        assert_eq!(
            held_for_seat(&ask, Some("hone-chat"), &seats),
            Some("hone-chat".into())
        );
    }

    /// What went wrong: a seat's charter was written but never checked. A seat may file its
    /// own reports; it may hand work to another name only when its charter says so, and a
    /// seat whose charter is missing may not.
    #[test]
    fn a_seat_hands_work_to_others_only_when_its_charter_allows_it() {
        let dir = tempfile::tempdir().unwrap();
        crate::licensing::use_machine_state_dir_per_thread(dir.path().join("state"));
        let mut route = route(dir.path());
        create(&route, "reporter", "Reports.", false).unwrap();
        create(&route, "planner", "Hands out work.", true).unwrap();
        route.agents = crate::read_agent_roster(&route.communications).unwrap();

        assert!(check_filing(&route, &order("o1", "reporter", None)).is_ok());
        assert!(check_filing(&route, &order("o2", "reporter", Some("reporter"))).is_ok());
        assert!(check_filing(&route, &order("o3", "reporter", Some("worker-a"))).is_err());
        assert!(check_filing(&route, &order("o4", "planner", Some("worker-a"))).is_ok());
        // A worker is not a seat: this check does not apply to it.
        assert!(check_filing(&route, &order("o5", "worker-a", Some("reporter"))).is_ok());

        // No charter on disk: fail closed.
        fs::remove_file(charter_path(&route, "planner")).unwrap();
        assert!(check_filing(&route, &order("o6", "planner", Some("worker-a"))).is_err());
    }
}
