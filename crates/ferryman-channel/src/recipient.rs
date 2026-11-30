//! Where an order addressed `--to <name>` goes.
//!
//! The name is an agent, or a machine. A machine resolves to the agent whose worker serves
//! this project there, read from the signed presence records. When nothing serves there, the
//! order is refused and the refusal says what is missing, so an order is never signed for a
//! name nobody answers to. Machine names come from the channel's own records; nothing here
//! names a machine.

use anyhow::{Result, bail};
use chrono::{DateTime, Duration, Utc};

use crate::receipts::{self, PRESENCE_ABSENT_AFTER_SECS, Presence};
use crate::{ProjectRoute, SignatureCheck, addressed_to, canonical_agent_name, master};

/// Who an order addressed to a name is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipient {
    /// The agent the order is assigned to, and signed into the order.
    pub agent: String,
    /// The machine the name stood for, when it named a machine rather than an agent.
    pub machine: Option<String>,
}

/// Resolve `to` for an order issued at `now`.
///
/// In order: an exact agent name; a machine that has reported in this channel; then a name
/// part that `addressed_to` already accepts (`beastly` for `ichabod-beastly-swarm`). A
/// retired agent is refused on every route.
///
/// # Errors
/// Nothing answers to `to`, or the machine it names has no worker serving this project
/// there. The message says which, and why.
pub fn resolve(route: &ProjectRoute, to: &str, now: DateTime<Utc>) -> Result<Recipient> {
    let name = canonical_agent_name(to);
    if let Some(agent) = route
        .agents
        .iter()
        .find(|a| canonical_agent_name(&a.name) == name)
    {
        refuse_if_retired(route, &agent.name)?;
        return Ok(Recipient {
            agent: agent.name.clone(),
            machine: None,
        });
    }
    let presence = receipts::list_presence(route)?;
    let reported: Vec<&(Presence, SignatureCheck)> = presence
        .iter()
        .filter(|(p, _)| canonical_agent_name(&p.machine) == name)
        .collect();
    if !reported.is_empty() {
        return serving_worker(route, &name, &reported, now);
    }
    if let Some(agent) = route.agents.iter().find(|a| addressed_to(&name, &a.name)) {
        refuse_if_retired(route, &agent.name)?;
        return Ok(Recipient {
            agent: name,
            machine: None,
        });
    }
    bail!(
        "nobody called '{to}' is on this project, and no machine by that name has reported in \
         this channel. For a machine, a worker must be running for this project there, with the \
         repository attached and the channel carried"
    )
}

fn refuse_if_retired(route: &ProjectRoute, agent: &str) -> Result<()> {
    if master::is_explicitly_revoked(route, agent)? {
        bail!(
            "{agent} is retired on this project: an order cannot be addressed to a retired identity"
        );
    }
    Ok(())
}

/// The newest verified, live worker from `machine`, or the reason there is none.
fn serving_worker(
    route: &ProjectRoute,
    machine: &str,
    reported: &[&(Presence, SignatureCheck)],
    now: DateTime<Utc>,
) -> Result<Recipient> {
    let limit = Duration::seconds(PRESENCE_ABSENT_AFTER_SECS);
    // `list_presence` is newest first, so the first match of each kind is the newest.
    let mut stale: Option<&Presence> = None;
    let mut retired = false;
    for (presence, check) in reported {
        if *check != SignatureCheck::Valid {
            continue;
        }
        if master::is_explicitly_revoked(route, &presence.agent)? {
            retired = true;
            continue;
        }
        let age = now.signed_duration_since(presence.seen_at);
        if age <= limit {
            return Ok(Recipient {
                agent: canonical_agent_name(&presence.agent),
                machine: Some(machine.to_string()),
            });
        }
        stale.get_or_insert(presence);
    }
    let why = match (stale, retired) {
        (Some(p), _) => format!(
            "no worker is running for this project on {machine}: {} last reported {} ago",
            p.agent,
            receipts::short_age(now.signed_duration_since(p.seen_at))
        ),
        (None, true) => format!("every agent that served this project on {machine} is retired"),
        (None, false) => {
            format!("nothing from {machine} verifies as a worker report for this project")
        }
    };
    bail!("no agent serves this project on {machine}: {why}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentIdentity, AgentRoute, route_for};
    use chrono::Duration;
    use std::fs;

    fn roster_entry(identity: &AgentIdentity, role: &str) -> AgentRoute {
        AgentRoute {
            name: identity.name().to_string(),
            role: role.into(),
            capabilities: Vec::new(),
            public_key: Some(identity.public_key_hex()),
            encryption_key: None,
        }
    }

    /// `--to <machine>` used to issue an order no worker answered. Now a machine resolves to
    /// the worker serving this project there, and with none it refuses and says why.
    #[test]
    fn a_machine_resolves_to_its_live_worker_and_refuses_otherwise() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("project");
        let attachment = workspace.join(".ferryman");
        let communications = attachment.join("ferryman");
        fs::create_dir_all(&communications).unwrap();
        let path = |p: &std::path::Path| p.display().to_string().replace('\\', "/");
        fs::write(
            attachment.join("bridge.toml"),
            format!(
                "project = \"demo\"\nworkspace = \"{}\"\nattachment = \"{}\"\ncommunications = \"{}\"\nshared_remote = \"demo-ferryman\"\ngit_remote = \"\"\ngit_visibility = \"private\"\n",
                path(&workspace),
                path(&attachment),
                path(&communications)
            ),
        )
        .unwrap();
        let mut route = route_for(&workspace).unwrap();
        let fang = AgentIdentity::from_seed("fang", [1; 32]);
        let nebra = AgentIdentity::from_seed("nebra", [2; 32]);
        let operator = AgentIdentity::from_seed("operator", [3; 32]);
        route.agents = vec![
            roster_entry(&fang, "worker"),
            roster_entry(&nebra, "worker"),
            roster_entry(&operator, "operator"),
        ];
        crate::master::initialize_master(&route, &operator, "operator").unwrap();
        let now = Utc::now();
        crate::receipts::refresh_presence(&route, &fang, "beastly", "0.6.4", None, false, now)
            .unwrap();
        // nebra was last seen on grouchly two hours ago: its worker is not running.
        crate::receipts::refresh_presence(
            &route,
            &nebra,
            "grouchly",
            "0.6.4",
            None,
            false,
            now - Duration::hours(2),
        )
        .unwrap();

        let served = resolve(&route, "beastly", now).unwrap();
        assert_eq!(served.agent, "fang");
        assert_eq!(served.machine.as_deref(), Some("beastly"));

        let stale = resolve(&route, "grouchly", now).unwrap_err().to_string();
        assert!(stale.contains("no worker is running"), "{stale}");
        assert!(stale.contains("nebra"), "{stale}");

        let unknown = resolve(&route, "mars", now).unwrap_err().to_string();
        assert!(unknown.contains("nobody called 'mars'"), "{unknown}");

        assert_eq!(resolve(&route, "fang", now).unwrap().machine, None);

        crate::master::revoke_member(&route, &operator, "fang", "retired").unwrap();
        let retired = resolve(&route, "fang", now).unwrap_err().to_string();
        assert!(retired.contains("retired"), "{retired}");
        let gone = resolve(&route, "beastly", now).unwrap_err().to_string();
        assert!(gone.contains("retired"), "{gone}");
    }
}
