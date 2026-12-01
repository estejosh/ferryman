//! The key steward (ADR 0034, section 1): the head's worker keeps each admitted agent's
//! steward lease current, and takes it away when a tripwire fires.
//!
//! The pass runs only where this machine's agent is the project's declared master; anywhere
//! else [`run`] returns at once. Each agent has one lease, `steward-<agent>`, renewed in place.
//! Revocations are the only thing that reaches Josh (one notice each). Forgejo deploy keys
//! are ADR 0034 section 3 and are not touched here.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration as StdDuration, Instant};

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;

use crate::lease::{self, GrantStatus, LeaseToken};
use crate::notices::{self, Level, Notice};
use crate::receipts::{self, Presence};
use crate::{
    AgentIdentity, AgentRoute, ProjectRoute, SignatureCheck, adversary, canonical_agent_name,
    is_safe_component, key_changes, ledger, master,
};

const HOUR: i64 = 3600;
/// A heartbeat younger than this counts the agent as present (the issue and renew rows).
const FRESH_SECS: i64 = 24 * HOUR;
/// A heartbeat older than this lets the lease lapse, and is ledgered once.
const LAPSE_SECS: i64 = 72 * HOUR;
/// A live lease with less left than this is renewed.
const RENEW_BELOW_SECS: i64 = 6 * HOUR;
/// The length of a steward lease when it is issued or renewed.
const LEASE_SECS: i64 = 26 * HOUR;
const WEEK_SECS: i64 = 7 * 24 * HOUR;
/// Tripwire reasons (ADR 0034, section 1), carried into the revocation and its notice.
const BAD_SIGNATURE: &str = "its signed presence does not verify against the roster key";
const KEY_CHANGED: &str = "a different key is presented under its pinned name";
/// Ledger kind for a would-be denial. Read by [`status`].
pub const WOULD_DENY: &str = "grant-would-deny";
/// ponytail: one would-deny line per (project, agent, role) per hour, kept in memory. A
/// restart writes one more, which is acceptable; a per-day file would be the upgrade.
const WOULD_DENY_EVERY_SECS: u64 = 3600;
static WOULD_DENY_SEEN: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The steward lease id for one agent.
#[must_use]
pub fn lease_id(agent: &str) -> String {
    format!("steward-{agent}")
}

/// The scope each role's steward lease carries, named as in `docs/SCOPE_PROFILES.md`. Built in
/// until the role profiles (`examples/roles/*.roles.toml`) are in the repo; an unknown role
/// gets no lease.
#[must_use]
pub fn scope_for(role: &str) -> Vec<String> {
    let worker = ["tasks:read", "tasks:take", "tasks:submit"];
    let member = [worker.as_slice(), &["tasks:create", "tasks:review"]].concat();
    let orchestrator = [member.as_slice(), &["tasks:cancel", "agents:assign"]].concat();
    let scope = match role.to_ascii_lowercase().as_str() {
        "worker" => worker.to_vec(),
        "member" => member,
        "orchestrator" => orchestrator,
        _ => Vec::new(),
    };
    scope.into_iter().map(str::to_owned).collect()
}

/// Whether a lease would carry a paid key (directive v19: `*_PAID` needs Josh's yes). Never
/// issued, whatever a role file says.
#[must_use]
pub fn names_paid_key(scope: &[String], resource: Option<&str>) -> bool {
    scope
        .iter()
        .map(String::as_str)
        .chain(resource)
        .any(|item| item.to_ascii_uppercase().contains("_PAID"))
}

/// What one pass did. Each list holds agent names.
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct Pass {
    pub issued: Vec<String>,
    pub renewed: Vec<String>,
    pub lapsed: Vec<String>,
    pub revoked: Vec<String>,
    /// Refused, with the reason (a paid key in scope).
    pub refused: Vec<String>,
    /// Attempts that failed, with the reason. The pass carries on past them.
    pub errors: Vec<String>,
}

/// One agent's steward state, as `ferry channel steward status` and the dashboard show it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AgentSteward {
    pub agent: String,
    pub role: String,
    pub admitted: bool,
    /// `none`, `live`, `expired`, `revoked` or `invalid`.
    pub lease: &'static str,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_heartbeat: Option<DateTime<Utc>>,
    pub would_denies_7d: usize,
}

fn lease_label(status: Option<GrantStatus>) -> &'static str {
    match status {
        None => "none",
        Some(GrantStatus::Active) => "live",
        Some(GrantStatus::Expired) => "expired",
        Some(GrantStatus::Revoked) => "revoked",
        Some(GrantStatus::Invalid) => "invalid",
    }
}

fn presence_of<'a>(
    presence: &'a [(Presence, SignatureCheck)],
    agent: &str,
) -> Option<&'a (Presence, SignatureCheck)> {
    presence
        .iter()
        .find(|(p, _)| canonical_agent_name(&p.agent) == agent)
}

fn lapse_recorded(route: &ProjectRoute, agent: &str, since: DateTime<Utc>) -> Result<bool> {
    Ok(ledger::read_ledger(route)?.entries.iter().any(|entry| {
        entry.kind == "grant-lapse"
            && entry.reference.as_deref() == Some(agent)
            && entry.created_at >= since
    }))
}

fn tell_revoked(dir: Option<&Path>, agent: &str, reason: &str, now: DateTime<Utc>) -> Result<()> {
    let Some(dir) = dir else {
        return Ok(());
    };
    notices::submit(
        dir,
        &Notice {
            source: "steward".into(),
            subject: format!("revoked {agent}"),
            state: "revoked".into(),
            level: Level::Act,
            text: format!(
                "Revoked {agent}'s steward lease: {reason}. Its access under the steward lease \
                 has ended."
            ),
            at: now,
        },
    )?;
    Ok(())
}

/// One pass of the key steward for one project (ADR 0034, section 1). `me` is this machine's
/// agent; the pass does nothing unless it is the declared master. `notice_dir` is where a
/// revocation's one notice goes (`None` sends nothing).
///
/// # Errors
/// The master, roster, presence or ledger could not be read. A single agent's failed issue or
/// renewal is reported in [`Pass::errors`] and does not stop the rest.
pub fn run(
    route: &ProjectRoute,
    me: &AgentIdentity,
    now: DateTime<Utc>,
    notice_dir: Option<&Path>,
) -> Result<Pass> {
    let mut pass = Pass::default();
    let me_name = canonical_agent_name(me.name());
    let declared = master::read_master(route)?;
    if !declared.is_some_and(|d| canonical_agent_name(&d.master) == me_name) {
        return Ok(pass);
    }
    let admitted = master::admitted_at(&route.communications, &route.agents);
    let presence = receipts::list_presence(route)?;
    // The tripwires read once per pass: a pinned name showing a different key, and an
    // unanswered adversary Block on a hand-in from the last week.
    // ponytail: a week bounds what an old Block can do at rollout; per-lease tracking if
    // a Block older than that ever needs to count.
    let mut trips: BTreeMap<String, String> = key_changes(&route.communications)?
        .into_iter()
        .map(|(name, _)| (canonical_agent_name(&name), KEY_CHANGED.to_owned()))
        .collect();
    for (name, why) in adversary::blocked_builders(route, now - Duration::seconds(WEEK_SECS)) {
        trips.entry(name).or_insert(why);
    }
    for agent in &route.agents {
        let name = canonical_agent_name(&agent.name);
        if name == me_name || !is_safe_component(&name) {
            continue;
        }
        pass_for_agent(
            route, me, now, notice_dir, &admitted, &presence, &trips, agent, &name, &mut pass,
        )?;
    }
    Ok(pass)
}

#[allow(clippy::too_many_arguments)]
fn pass_for_agent(
    route: &ProjectRoute,
    me: &AgentIdentity,
    now: DateTime<Utc>,
    notice_dir: Option<&Path>,
    admitted: &BTreeSet<String>,
    presence: &[(Presence, SignatureCheck)],
    trips: &BTreeMap<String, String>,
    agent: &AgentRoute,
    name: &str,
    pass: &mut Pass,
) -> Result<()> {
    let seen = presence_of(presence, name);
    let heartbeat = seen.map(|(p, _)| p.seen_at);
    let tripped = if seen.is_some_and(|(_, check)| matches!(check, SignatureCheck::Invalid)) {
        Some(BAD_SIGNATURE)
    } else {
        trips.get(name).map(String::as_str)
    };
    let id = lease_id(name);
    let token = lease::read_grant(route, name, &id)?;
    let status = match &token {
        Some(t) => Some(lease::grant_status(route, t)?),
        None => None,
    };

    // Tripwire: revoke a live lease at once; never issue to a tripped agent.
    if let Some(reason) = tripped {
        if status == Some(GrantStatus::Active) {
            lease::revoke_grant(route, me, name, &id, Some(reason))?;
            tell_revoked(notice_dir, name, reason, now)?;
            pass.revoked.push(name.to_owned());
        }
        return Ok(());
    }

    let age = heartbeat.map(|h| now - h);
    let fresh = age.is_some_and(|a| a < Duration::seconds(FRESH_SECS));
    let stale = age.is_none_or(|a| a > Duration::seconds(LAPSE_SECS));

    // Lapse: stop renewing, and ledger it once per lease. The lease ends by itself.
    if let Some(t) = &token
        && stale
        && matches!(status, Some(GrantStatus::Active | GrantStatus::Expired))
        && !lapse_recorded(route, name, t.issued_at)?
    {
        ledger::append_ledger_entry(
            route,
            me,
            "grant-lapse",
            me.name(),
            &format!("{name} not seen for 72 hours; steward lease {id} is no longer renewed"),
            Some(name),
        )?;
        pass.lapsed.push(name.to_owned());
    }

    if !fresh || !admitted.contains(name) {
        return Ok(());
    }
    let renew_below = Duration::seconds(RENEW_BELOW_SECS);
    let lease_ttl = Duration::seconds(LEASE_SECS);
    match status {
        Some(GrantStatus::Revoked | GrantStatus::Invalid) => {}
        Some(GrantStatus::Active)
            if token
                .as_ref()
                .is_some_and(|t| t.expires_at - now >= renew_below) => {}
        Some(GrantStatus::Active) => match lease::renew_grant(route, me, name, &id, lease_ttl) {
            Ok(_) => pass.renewed.push(name.to_owned()),
            Err(error) => pass.errors.push(format!("{name}: renew: {error:#}")),
        },
        Some(GrantStatus::Expired) | None => {
            issue(route, me, agent, name, &id, lease_ttl, pass);
        }
    }
    Ok(())
}

fn issue(
    route: &ProjectRoute,
    me: &AgentIdentity,
    agent: &AgentRoute,
    name: &str,
    id: &str,
    ttl: Duration,
    pass: &mut Pass,
) {
    let scope = scope_for(&agent.role);
    if scope.is_empty() {
        // No role profile means no lease: nothing to say on every pass.
        return;
    }
    if names_paid_key(&scope, None) {
        pass.refused.push(format!(
            "{name}: scope names a paid key (*_PAID); needs Josh's yes"
        ));
        return;
    }
    match lease::issue_grant_as(route, me, name, id, scope, None, ttl) {
        Ok(_) => pass.issued.push(name.to_owned()),
        Err(error) => pass.errors.push(format!("{name}: issue: {error:#}")),
    }
}

/// Record that a claim was refused under `audit` (ADR 0034, section 2). The work goes on.
/// One line per (project, agent, role) per hour, from this process.
///
/// Returns whether a line was written.
///
/// # Errors
/// The ledger could not be written.
pub fn note_would_deny(
    route: &ProjectRoute,
    signer: &AgentIdentity,
    agent: &str,
    role: &str,
    reason: &str,
) -> Result<bool> {
    let key = format!("{}|{agent}|{role}", route.project_id);
    {
        let mut seen = WOULD_DENY_SEEN
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if seen
            .get(&key)
            .is_some_and(|at| at.elapsed() < StdDuration::from_secs(WOULD_DENY_EVERY_SECS))
        {
            return Ok(false);
        }
        seen.insert(key, Instant::now());
    }
    ledger::append_ledger_entry(
        route,
        signer,
        WOULD_DENY,
        agent,
        &format!("scope '{role}' missing: {reason}"),
        Some("work-claim"),
    )?;
    Ok(true)
}

/// Every roster agent's steward state, read only. Nothing is issued, renewed or revoked.
///
/// # Errors
/// The roster, presence, leases or ledger could not be read.
pub fn status(route: &ProjectRoute, now: DateTime<Utc>) -> Result<Vec<AgentSteward>> {
    let admitted = master::admitted_at(&route.communications, &route.agents);
    let presence = receipts::list_presence(route)?;
    let log = ledger::read_ledger(route)?;
    let week_ago = now - Duration::seconds(WEEK_SECS);
    let mut rows = Vec::new();
    for agent in &route.agents {
        let name = canonical_agent_name(&agent.name);
        if !is_safe_component(&name) {
            continue;
        }
        let token: Option<LeaseToken> = lease::read_grant(route, &name, &lease_id(&name))?;
        let status = match &token {
            Some(t) => Some(lease::grant_status(route, t)?),
            None => None,
        };
        let would_denies_7d = log
            .entries
            .iter()
            .filter(|e| {
                e.kind == WOULD_DENY
                    && canonical_agent_name(&e.actor) == name
                    && e.created_at >= week_ago
            })
            .count();
        rows.push(AgentSteward {
            admitted: admitted.contains(&name),
            lease: lease_label(status),
            expires_at: token.as_ref().map(|t| t.expires_at),
            last_heartbeat: presence_of(&presence, &name).map(|(p, _)| p.seen_at),
            would_denies_7d,
            agent: name,
            role: agent.role.clone(),
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::master::{grant_member, initialize_master};
    use std::fs;

    fn fixture(dir: &Path) -> (ProjectRoute, AgentIdentity, AgentIdentity) {
        let workspace = dir.join("project");
        let attachment = workspace.join(".ferryman");
        let communications = attachment.join("ferryman");
        let mut route = ProjectRoute {
            project_id: "hone".into(),
            workspace,
            attachment,
            communications,
            shared_remote: "hone-ferryman".into(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        fs::create_dir_all(&route.communications).unwrap();
        let ada = AgentIdentity::from_seed("ada", [7u8; 32]);
        let bob = AgentIdentity::from_seed("bob", [8u8; 32]);
        let entry = |id: &AgentIdentity, role: &str| AgentRoute {
            name: id.name().to_owned(),
            role: role.into(),
            capabilities: Vec::new(),
            public_key: Some(id.public_key_hex()),
            encryption_key: None,
        };
        route.agents = vec![entry(&ada, "orchestrator"), entry(&bob, "worker")];
        initialize_master(&route, &ada, "ada").unwrap();
        grant_member(
            &route,
            &ada,
            "bob",
            &bob.public_key_hex(),
            vec!["hone".into()],
            vec!["worker".into()],
            vec!["code".into()],
        )
        .unwrap();
        (route, ada, bob)
    }

    fn beat(route: &ProjectRoute, who: &AgentIdentity, at: DateTime<Utc>) {
        receipts::refresh_presence(route, who, "bob-box", "0.6.4", None, false, at).unwrap();
    }

    fn lease_of(route: &ProjectRoute, name: &str) -> Option<LeaseToken> {
        lease::read_grant(route, name, &lease_id(name)).unwrap()
    }

    fn ledger_kinds(route: &ProjectRoute, kind: &str) -> usize {
        ledger::read_ledger(route)
            .unwrap()
            .entries
            .iter()
            .filter(|e| e.kind == kind)
            .count()
    }

    fn near(a: DateTime<Utc>, b: DateTime<Utc>) -> bool {
        (a - b).num_seconds().abs() < 120
    }

    #[test]
    fn issues_a_lease_to_an_admitted_agent_seen_within_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let (route, ada, bob) = fixture(dir.path());
        let now = Utc::now();
        beat(&route, &bob, now - Duration::hours(1));
        let pass = run(&route, &ada, now, None).unwrap();
        assert_eq!(pass.issued, vec!["bob"]);
        let token = lease_of(&route, "bob").expect("lease written");
        assert_eq!(token.grant_id.as_deref(), Some("steward-bob"));
        assert!(near(
            token.expires_at,
            Utc::now() + Duration::seconds(LEASE_SECS)
        ));
        assert_eq!(token.scope, scope_for("worker"));
        assert_eq!(ledger_kinds(&route, "grant"), 1);
        // A second pass finds a live lease with time left and does nothing.
        let again = run(&route, &ada, now, None).unwrap();
        assert_eq!(again, Pass::default());
    }

    #[test]
    fn an_agent_the_master_has_not_admitted_gets_no_lease() {
        let dir = tempfile::tempdir().unwrap();
        let (mut route, ada, _bob) = fixture(dir.path());
        let carol = AgentIdentity::from_seed("carol", [9u8; 32]);
        route.agents.push(AgentRoute {
            name: "carol".into(),
            role: "worker".into(),
            capabilities: Vec::new(),
            public_key: Some(carol.public_key_hex()),
            encryption_key: None,
        });
        let now = Utc::now();
        beat(&route, &carol, now);
        assert!(run(&route, &ada, now, None).unwrap().issued.is_empty());
        assert!(lease_of(&route, "carol").is_none());
    }

    #[test]
    fn a_heartbeat_older_than_a_day_gets_no_new_lease() {
        let dir = tempfile::tempdir().unwrap();
        let (route, ada, bob) = fixture(dir.path());
        let now = Utc::now();
        beat(&route, &bob, now - Duration::hours(30));
        let pass = run(&route, &ada, now, None).unwrap();
        assert!(pass.issued.is_empty());
        assert_eq!(ledger_kinds(&route, WOULD_DENY), 0);
        assert!(lease_of(&route, "bob").is_none());
    }

    #[test]
    fn renews_a_lease_with_under_six_hours_left() {
        let dir = tempfile::tempdir().unwrap();
        let (route, ada, bob) = fixture(dir.path());
        let now = Utc::now();
        beat(&route, &bob, now);
        lease::issue_grant_as(
            &route,
            &ada,
            "bob",
            "steward-bob",
            scope_for("worker"),
            None,
            Duration::hours(2),
        )
        .unwrap();
        let pass = run(&route, &ada, now, None).unwrap();
        assert_eq!(pass.renewed, vec!["bob"]);
        assert!(near(
            lease_of(&route, "bob").unwrap().expires_at,
            Utc::now() + Duration::seconds(LEASE_SECS)
        ));
        assert_eq!(ledger_kinds(&route, "grant-renew"), 1);
    }

    #[test]
    fn leaves_a_lease_with_time_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (route, ada, bob) = fixture(dir.path());
        let now = Utc::now();
        beat(&route, &bob, now);
        let before = lease::issue_grant_as(
            &route,
            &ada,
            "bob",
            "steward-bob",
            scope_for("worker"),
            None,
            Duration::hours(20),
        )
        .unwrap();
        let pass = run(&route, &ada, now, None).unwrap();
        assert!(pass.renewed.is_empty());
        assert_eq!(
            lease_of(&route, "bob").unwrap().expires_at,
            before.expires_at
        );
    }

    #[test]
    fn a_lease_lapses_after_72_hours_unseen_and_is_ledgered_once() {
        let dir = tempfile::tempdir().unwrap();
        let (route, ada, bob) = fixture(dir.path());
        let now = Utc::now();
        beat(&route, &bob, now - Duration::hours(80));
        lease::issue_grant_as(
            &route,
            &ada,
            "bob",
            "steward-bob",
            scope_for("worker"),
            None,
            Duration::hours(26),
        )
        .unwrap();
        let first = run(&route, &ada, now, None).unwrap();
        assert_eq!(first.lapsed, vec!["bob"]);
        assert!(first.renewed.is_empty(), "a lapsed agent is not renewed");
        assert_eq!(
            run(&route, &ada, now, None).unwrap().lapsed,
            Vec::<String>::new()
        );
        assert_eq!(ledger_kinds(&route, "grant-lapse"), 1);
    }

    #[test]
    fn a_tripwire_revokes_a_live_lease_and_tells_josh_once() {
        let dir = tempfile::tempdir().unwrap();
        let (route, ada, bob) = fixture(dir.path());
        let notices_dir = dir.path().join("notices");
        let now = Utc::now();
        beat(&route, &bob, now);
        run(&route, &ada, now, Some(&notices_dir)).unwrap();
        assert!(lease_of(&route, "bob").is_some());
        // Tamper with bob's presence so its signature no longer verifies.
        let file = route.communications.join("presence").join("bob.json");
        fs::write(
            &file,
            fs::read_to_string(&file)
                .unwrap()
                .replace("bob-box", "evil-box"),
        )
        .unwrap();

        let first = run(&route, &ada, now, Some(&notices_dir)).unwrap();
        assert_eq!(first.revoked, vec!["bob"]);
        assert_eq!(
            lease::grant_status(&route, &lease_of(&route, "bob").unwrap()).unwrap(),
            GrantStatus::Revoked
        );
        assert_eq!(fs::read_dir(notices_dir.join("inbox")).unwrap().count(), 1);
        // Nothing live to revoke now, so no second revocation and no second notice.
        assert!(
            run(&route, &ada, now, Some(&notices_dir))
                .unwrap()
                .revoked
                .is_empty()
        );
        assert_eq!(fs::read_dir(notices_dir.join("inbox")).unwrap().count(), 1);
    }

    fn notice_texts(dir: &Path) -> Vec<String> {
        fs::read_dir(dir.join("inbox"))
            .unwrap()
            .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
            .collect()
    }

    fn revocation_reason(route: &ProjectRoute) -> String {
        ledger::read_ledger(route)
            .unwrap()
            .entries
            .iter()
            .find(|e| e.kind == "grant-revoke")
            .map(|e| e.summary.clone())
            .unwrap_or_default()
    }

    #[test]
    fn a_different_key_under_a_pinned_name_revokes_the_lease() {
        let dir = tempfile::tempdir().unwrap();
        let (route, ada, bob) = fixture(dir.path());
        let notices_dir = dir.path().join("notices");
        for agent in &route.agents {
            crate::register_agent(&route, agent).unwrap();
        }
        // First sight pins bob's key.
        crate::read_agent_roster(&route.communications).unwrap();
        let now = Utc::now();
        beat(&route, &bob, now);
        assert_eq!(
            run(&route, &ada, now, Some(&notices_dir)).unwrap().issued,
            vec!["bob"]
        );

        // Someone publishes another key under bob's name.
        let forger = AgentIdentity::from_seed("bob", [42u8; 32]);
        let mut forged = route
            .agents
            .iter()
            .find(|a| a.name == "bob")
            .unwrap()
            .clone();
        forged.public_key = Some(forger.public_key_hex());
        crate::register_agent(&route, &forged).unwrap();

        let pass = run(&route, &ada, now, Some(&notices_dir)).unwrap();
        assert_eq!(pass.revoked, vec!["bob"]);
        assert_eq!(
            lease::grant_status(&route, &lease_of(&route, "bob").unwrap()).unwrap(),
            GrantStatus::Revoked
        );
        let texts = notice_texts(&notices_dir);
        assert_eq!(texts.len(), 1);
        assert!(texts[0].contains(KEY_CHANGED), "{texts:?}");
        assert!(revocation_reason(&route).contains(KEY_CHANGED));
    }

    #[test]
    fn an_adversary_block_on_a_hand_in_revokes_the_lease() {
        use crate::adversary::{self, AdversaryFinding, Trigger, Verdict};
        use crate::receipts::EngineReport;
        let dir = tempfile::tempdir().unwrap();
        let (mut route, ada, bob) = fixture(dir.path());
        let notices_dir = dir.path().join("notices");
        let carol = AgentIdentity::from_seed("carol", [9u8; 32]);
        route.agents.push(AgentRoute {
            name: "carol".into(),
            role: "worker".into(),
            capabilities: Vec::new(),
            public_key: Some(carol.public_key_hex()),
            encryption_key: None,
        });
        for agent in &route.agents {
            crate::register_agent(&route, agent).unwrap();
        }
        let engine = EngineReport {
            name: "deepseek".into(),
            kind: "http".into(),
            model: None,
            tier: "judge".into(),
            paid: "prepaid".into(),
            state: "up".into(),
            until: None,
            reason: None,
            latency_ms: None,
            balance: None,
            checked_at: None,
            trust: None,
            billing: None,
            class: None,
            capabilities: None,
            proof: None,
        };
        receipts::refresh_engines(
            &route,
            &carol,
            "grouchly",
            "0.0.0",
            vec![engine],
            Utc::now(),
        )
        .unwrap();

        // bob hands in t-1 r1.
        let mut order = crate::Order {
            id: "t-1".into(),
            project_id: "hone".into(),
            issued_by: "ada".into(),
            assigned_to: None,
            created_at: Utc::now(),
            payload: serde_json::json!({ "task": "t-1 work" }),
            requires_review: true,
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
        ada.sign_order(&mut order);
        crate::issue_order(&route, &order).unwrap();
        let mut result = crate::TaskResult {
            order_id: "t-1".into(),
            agent: "bob".into(),
            revision: 1,
            submitted_at: Utc::now(),
            payload: serde_json::json!({ "output": "done", "engine": "qwen" }),
            signed_by: None,
            signature: None,
        };
        bob.sign_result(&mut result);
        crate::submit_result(&route, &result).unwrap();

        let now = Utc::now();
        beat(&route, &bob, now);
        assert_eq!(
            run(&route, &ada, now, Some(&notices_dir)).unwrap().issued,
            vec!["bob"]
        );

        // carol's adversary blocks it.
        adversary::record(
            &route,
            &carol,
            AdversaryFinding {
                order_id: "t-1".into(),
                revision: 1,
                trigger: Trigger::PreDone,
                subject: "t-1".into(),
                engine: "deepseek".into(),
                model: None,
                machine: "grouchly".into(),
                same_engine: false,
                verdict: Verdict::Block,
                findings: Vec::new(),
                created_at: Utc::now(),
                result_digest: String::new(),
                signed_by: String::new(),
                signature: String::new(),
            },
        )
        .unwrap();

        let pass = run(&route, &ada, Utc::now(), Some(&notices_dir)).unwrap();
        assert_eq!(pass.revoked, vec!["bob"]);
        let texts = notice_texts(&notices_dir);
        assert_eq!(texts.len(), 1);
        assert!(
            texts[0].contains("adversary blocked its hand-in t-1 r1"),
            "{texts:?}"
        );
        assert!(revocation_reason(&route).contains("adversary blocked"));
    }

    #[test]
    fn a_tripped_agent_without_a_lease_is_not_issued_one() {
        let dir = tempfile::tempdir().unwrap();
        let (route, ada, bob) = fixture(dir.path());
        let now = Utc::now();
        beat(&route, &bob, now);
        let file = route.communications.join("presence").join("bob.json");
        fs::write(
            &file,
            fs::read_to_string(&file)
                .unwrap()
                .replace("bob-box", "evil-box"),
        )
        .unwrap();
        assert!(run(&route, &ada, now, None).unwrap().issued.is_empty());
        assert!(lease_of(&route, "bob").is_none());
    }

    #[test]
    fn a_revoked_lease_is_not_issued_again() {
        let dir = tempfile::tempdir().unwrap();
        let (route, ada, bob) = fixture(dir.path());
        let now = Utc::now();
        beat(&route, &bob, now);
        lease::issue_grant_as(
            &route,
            &ada,
            "bob",
            "steward-bob",
            scope_for("worker"),
            None,
            Duration::hours(26),
        )
        .unwrap();
        lease::revoke_grant(&route, &ada, "bob", "steward-bob", None).unwrap();
        assert!(run(&route, &ada, now, None).unwrap().issued.is_empty());
        assert_eq!(
            lease::grant_status(&route, &lease_of(&route, "bob").unwrap()).unwrap(),
            GrantStatus::Revoked
        );
    }

    #[test]
    fn a_paid_key_is_never_put_in_scope() {
        assert!(names_paid_key(
            &["secrets:use:DEEPSEEK_API_KEY_PAID".into()],
            None
        ));
        assert!(names_paid_key(&[], Some("deepseek_api_key_paid")));
        assert!(!names_paid_key(&scope_for("orchestrator"), None));
        assert!(!names_paid_key(&[], Some("GEMINI_API_KEY")));
    }

    #[test]
    fn a_machine_that_is_not_the_master_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (route, _ada, bob) = fixture(dir.path());
        let now = Utc::now();
        beat(&route, &bob, now);
        let pass = run(&route, &bob, now, None).unwrap();
        assert_eq!(pass, Pass::default());
        assert!(lease_of(&route, "bob").is_none());
        assert!(
            !route
                .communications
                .join("grants")
                .join("bob.steward-bob.json")
                .exists()
        );
    }

    #[test]
    fn audit_writes_a_would_deny_once_an_hour_and_the_work_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let (route, ada, _bob) = fixture(dir.path());
        assert!(note_would_deny(&route, &ada, "bob", "worker", "revoked").unwrap());
        assert!(!note_would_deny(&route, &ada, "bob", "worker", "revoked").unwrap());
        let log = ledger::read_ledger(&route).unwrap();
        let entry = log.entries.iter().find(|e| e.kind == WOULD_DENY).unwrap();
        assert_eq!(entry.actor, "bob");
        assert_eq!(entry.reference.as_deref(), Some("work-claim"));
        let rows = status(&route, Utc::now()).unwrap();
        let row = rows.iter().find(|r| r.agent == "bob").unwrap();
        assert_eq!(row.would_denies_7d, 1);
    }

    #[test]
    fn status_reads_each_agent_without_changing_anything() {
        let dir = tempfile::tempdir().unwrap();
        let (route, ada, bob) = fixture(dir.path());
        let now = Utc::now();
        beat(&route, &bob, now);
        let rows = status(&route, now).unwrap();
        let row = rows.iter().find(|r| r.agent == "bob").unwrap();
        assert!(row.admitted);
        assert_eq!(row.lease, "none");
        assert!(row.last_heartbeat.is_some());
        assert!(lease_of(&route, "bob").is_none(), "status must not issue");
        run(&route, &ada, now, None).unwrap();
        let row = status(&route, now)
            .unwrap()
            .into_iter()
            .find(|r| r.agent == "bob")
            .unwrap();
        assert_eq!(row.lease, "live");
    }

    #[test]
    fn audit_is_read_from_bridge_toml() {
        let dir = tempfile::tempdir().unwrap();
        let (route, _ada, _bob) = fixture(dir.path());
        fs::write(
            route.attachment.join("bridge.toml"),
            "project = \"hone\"\ngrants = \"audit\"\n",
        )
        .unwrap();
        assert_eq!(route.grant_mode(), crate::GrantMode::Audit);
        assert!(route.requires_grants());
    }
}
