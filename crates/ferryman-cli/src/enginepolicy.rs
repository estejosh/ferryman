//! `ferry engines policy`: see, recommend, accept and set the engine policy - which
//! engines do a project's background work, in what order, never which, and on which
//! machines. See [`ferryman_channel::policy`].
//!
//! Setting it takes the master's signature, exactly as `ferry improve on` does, and the
//! signed file travels with the channel to every machine.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use chrono::Utc;
use ferryman_channel::policy::{self, Effort, NeverScope, Policy, Role, TeamOptions};
use serde_json::{Value, json};

use super::{
    ImproveProject, improve_project, mastered_signer, mastered_targets, signing_identity_in,
};

/// One command line is parsed once; the variants differ in size only because `set` has a
/// flag for each part of the policy.
#[allow(clippy::large_enum_variant)]
#[derive(clap::Subcommand, Clone)]
pub(crate) enum PolicyCommand {
    /// The policy in force for a project, who signed it, and how it falls on the fleet
    /// now: each role's engines in order, and every blocked engine with the reason.
    Show {
        #[command(flatten)]
        which: ImproveProject,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// What auto would choose from the engines the fleet published - local and free
    /// first, subscriptions never - with one reason per choice. Nothing is signed.
    Recommend {
        #[command(flatten)]
        which: ImproveProject,
        #[arg(long)]
        json: bool,
    },
    /// Sign the recommendation as the project's policy. `--all`: every project you are
    /// master of, each recommended from its own channel.
    Accept {
        #[command(flatten)]
        which: ImproveProject,
    },
    /// The team preset - plan on high, build on medium, swarm the cheap work - proposed
    /// from the engines the fleet published, with one reason per choice. Nothing is
    /// signed unless you add `--accept`.
    ///
    /// A large judge plans and reviews at high effort; mid-size engines build at medium,
    /// three at once; the smallest do chores at low effort, four at once; the adversary
    /// is a large judge of another model family than the top builder. Subscriptions stay
    /// out of background work unless you name the role in `--allow-subscriptions-for`, and
    /// then only an engine with a `weekly_requests` cap is used.
    ///
    ///   ferry engines policy team myproject --allow-subscriptions-for build,chore --width build=4
    ///   ferry engines policy team --all --accept
    Team {
        #[command(flatten)]
        which: ImproveProject,
        /// Roles whose background work may use a capped subscription: plan, build,
        /// review, chore or adversary, comma-separated.
        #[arg(long, value_name = "ROLES", value_delimiter = ',')]
        allow_subscriptions_for: Vec<String>,
        /// Orders at once for a role, instead of the preset's: `build=3`; repeat.
        #[arg(long, value_name = "ROLE=N")]
        width: Vec<String>,
        /// Effort for a role, instead of the preset's: `build=medium` (low, medium or
        /// high); repeat.
        #[arg(long, value_name = "ROLE=LEVEL")]
        effort: Vec<String>,
        /// Sign the proposal as the project's policy.
        #[arg(long)]
        accept: bool,
        #[arg(long)]
        json: bool,
    },
    /// Change the policy, signed as the project's master. Only what you name changes.
    ///
    /// Without `--role`, `--prefer` sets the order for every role (plan, build, review,
    /// chore). A selector is an engine name (`nemotron`), a model glob
    /// (`nvidia/nemotron*`), a paid class (`paid:free-tier`) or a host
    /// (`host:deepseek.com`). `--where any` lets any worker run it again.
    ///
    ///   ferry engines policy set --improve nemotron --review deepseek --never claude --where grouchly --all
    Set {
        #[command(flatten)]
        which: ImproveProject,
        /// The simple choice: what improves (plans and builds) first.
        #[arg(long, value_name = "SELECTOR")]
        improve: Option<String>,
        /// The simple choice: what reviews first - the first of the two keys every
        /// improvement needs before it can go live.
        #[arg(long, value_name = "SELECTOR")]
        review: Option<String>,
        /// plan, build, review, chore or adversary; repeat for several. Default: the first
        /// four (the adversary is chosen on its own).
        #[arg(long = "role", value_name = "ROLE")]
        roles: Vec<String>,
        /// Most preferred first; repeat. Replaces the role's list.
        #[arg(long = "prefer", value_name = "SELECTOR")]
        prefer: Vec<String>,
        /// Never for background work; repeat. Replaces the never list.
        #[arg(long = "never", value_name = "SELECTOR")]
        never: Vec<String>,
        /// Agents or machines that may run self-improve; repeat. Replaces the list.
        #[arg(long = "where", value_name = "AGENT_OR_MACHINE")]
        machines: Vec<String>,
        /// Dollars a week the fleet may spend on each role named by `--role`.
        #[arg(long, value_name = "USD")]
        cap_usd: Option<f64>,
        /// Keep subscriptions out of background work (the default), or allow them.
        #[arg(long, value_name = "true|false")]
        protect_subscriptions: Option<bool>,
        /// `background` (the default): never leaves a person's own orders alone.
        /// `all`: it applies to them too.
        #[arg(long, value_name = "background|all")]
        never_applies_to: Option<String>,
        /// `none` (the default): you merge every approved improvement. `low-risk`: fm
        /// merges docs-, tests- and dependency-bump-only improvements on its own, and only
        /// after both keys - the review engine's and yours.
        #[arg(long, value_name = "none|low-risk", value_parser = policy::AutoMerge::parse)]
        auto_merge: Option<policy::AutoMerge>,
        /// What the adversary's findings do: `off`, `advisory` (the default: shown beside
        /// the review keys, never in the way) or `blocking` (a Block stops the contract
        /// lock and the engine key until you sign an override). Which engine challenges is
        /// `--role adversary --prefer <engine>`.
        ///
        ///   ferry engines policy set --role adversary --prefer deepseek --adversary blocking
        ///
        /// The adversary's terms - this, `--role adversary --prefer`, `--role adversary
        /// --cap-usd`, `--adversary-agents` and `--adversary-never` - are the master's
        /// alone: they are signed into their own file (ADVERSARY_POLICY) and need the
        /// master's own key, never a delegate's.
        #[arg(long, value_name = "off|advisory|blocking", value_parser = policy::AdversaryMode::parse)]
        adversary: Option<policy::AdversaryMode>,
        /// The agents whose word counts as an adversary's; repeat. Replaces the list;
        /// `any` clears it. With none named, any member whose signed engine inventory
        /// lists an engine the adversary may use counts.
        #[arg(long = "adversary-agents", value_name = "AGENT")]
        adversary_agents: Vec<String>,
        /// Selectors the adversary never uses; repeat. Replaces the list; `none` clears
        /// it. The engine policy's `--never` does not apply to the adversary.
        #[arg(long = "adversary-never", value_name = "SELECTOR")]
        adversary_never: Vec<String>,
        /// How hard a role thinks: `build=medium`, `plan=high`, `chore=low`; repeat. The
        /// engine's `{effort}` argument, `effort_args` or reasoning field gets it.
        #[arg(long, value_name = "ROLE=LEVEL")]
        effort: Vec<String>,
        /// The most orders of a role claimed at once across the fleet: `build=3`; repeat.
        /// `build=none` removes the cap.
        #[arg(long, value_name = "ROLE=N")]
        width: Vec<String>,
        /// Roles whose background work may use a subscription - only one with a
        /// `weekly_requests` cap, comma-separated; `none` clears the list.
        ///
        ///   ferry engines policy set --allow-subscriptions-for build,chore
        #[arg(long, value_name = "ROLES", value_delimiter = ',')]
        allow_subscriptions_for: Vec<String>,
        /// How background work picks an engine: `smart` (the default: the cheapest engine
        /// whose chance of getting the work right clears the kind's threshold) or `ordered`
        /// (the prefer lists, exactly as before the router). See `ferry route simulate`.
        ///
        /// Signed as a v2-only field: a machine on v0.5.17 still verifies the file and keeps
        /// ordering.
        #[arg(long, value_name = "smart|ordered", value_parser = policy::Routing::parse)]
        routing: Option<policy::Routing>,
        /// The success probability that counts as sufficient for a kind of work:
        /// `docs=0.7`, `code_change=0.85`; repeat. `none` clears them all. Smart routing
        /// only; a kind left out uses 0.75.
        #[arg(long, value_name = "KIND=P")]
        threshold: Vec<String>,
        /// A tie-break weight for engines that cost the same: `nvidia*=3`,
        /// `claude-sonnet*=2`; repeat. Higher goes first; it never beats a cheaper
        /// sufficient engine. `none` clears them all.
        ///
        ///   ferry engines policy set --bias 'nvidia*=3' --bias 'claude-sonnet*=2'
        #[arg(long, value_name = "SELECTOR=WEIGHT")]
        bias: Vec<String>,
        /// Sign nothing: file a card that proposes exactly this change, for the master to
        /// approve on the phone or the dashboard (ADR 0039). With `--all`, one card in each
        /// project the fleet's master masters. Takes `--role`/`--prefer`,
        /// `--protect-subscriptions` and `--allow-subscriptions-for`.
        ///
        ///   ferry engines policy set --all --allow-subscriptions-for plan,build,review,chore --ask
        #[arg(long)]
        ask: bool,
        /// With `--ask`: the agent that files the card, when this machine's own name has no
        /// key in the project (Charon, say). The card still signs nothing; only the master's
        /// approval changes the policy. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", requires = "ask")]
        agent: Option<String>,
    },
    /// Go back to auto, signed.
    Clear {
        #[command(flatten)]
        which: ImproveProject,
    },
}

/// Every project `which` means, as (id, channel, attachment).
fn projects(which: &ImproveProject) -> Result<Vec<(String, PathBuf, PathBuf)>> {
    if which.all {
        mastered_targets(None, None)
    } else {
        Ok(vec![improve_project(which)?])
    }
}

/// What the fleet published into this channel, and who is online in it.
fn fleet(channel: &Path) -> Vec<policy::Candidate> {
    ferryman_channel::route_for(channel)
        .map(|route| policy::fleet(&route, Utc::now()))
        .unwrap_or_default()
}

/// The recommendation for the project in `channel`.
pub(crate) fn recommendation(channel: &Path) -> policy::Recommendation {
    match ferryman_channel::route_for(channel) {
        Ok(route) => policy::recommend_for(&route, Utc::now()),
        Err(_) => policy::recommend(&[], &[]),
    }
}

/// The team preset for the project in `channel`.
pub(crate) fn team_proposal(channel: &Path, options: &TeamOptions) -> policy::Recommendation {
    match ferryman_channel::route_for(channel) {
        Ok(route) => policy::team_for(&route, Utc::now(), options),
        Err(_) => policy::team(&[], &[], options),
    }
}

/// `--allow-subscriptions-for build,chore`: the roles, or `Some([])` for `none`. `None`
/// when the flag is absent.
fn parse_roles(flag: &str, values: &[String]) -> Result<Option<Vec<Role>>> {
    if values.is_empty() {
        return Ok(None);
    }
    let mut roles: Vec<Role> = Vec::new();
    for value in values {
        let value = value.trim();
        if value.eq_ignore_ascii_case("none") {
            continue;
        }
        let role = Role::parse(value).map_err(|error| anyhow::anyhow!("{flag}: {error}"))?;
        if !roles.contains(&role) {
            roles.push(role);
        }
    }
    roles.sort();
    Ok(Some(roles))
}

/// `build=medium`, `plan=high`: role and value, split once at `=`.
fn pairs<'a>(flag: &str, values: &'a [String]) -> Result<Vec<(Role, &'a str)>> {
    values
        .iter()
        .map(|value| {
            let (role, setting) = value
                .split_once('=')
                .ok_or_else(|| anyhow::anyhow!("{flag} wants ROLE=VALUE, not '{value}'"))?;
            let role =
                Role::parse(role.trim()).map_err(|error| anyhow::anyhow!("{flag}: {error}"))?;
            Ok((role, setting.trim()))
        })
        .collect()
}

fn parse_efforts(values: &[String]) -> Result<BTreeMap<Role, Effort>> {
    pairs("--effort", values)?
        .into_iter()
        .map(|(role, level)| {
            Effort::parse(level)
                .map(|effort| (role, effort))
                .map_err(|error| anyhow::anyhow!("--effort {}: {error}", role.as_str()))
        })
        .collect()
}

/// `build=3` is a cap; `build=none` is `None`, no cap.
fn parse_widths(values: &[String]) -> Result<BTreeMap<Role, Option<u8>>> {
    pairs("--width", values)?
        .into_iter()
        .map(|(role, width)| {
            if matches!(width.to_ascii_lowercase().as_str(), "none" | "unlimited") {
                return Ok((role, None));
            }
            match width.parse::<u8>() {
                Ok(0) => bail!(
                    "--width {}=0 would stop the role; use a number from 1, or none for no cap",
                    role.as_str()
                ),
                Ok(width) => Ok((role, Some(width))),
                Err(_) => bail!(
                    "--width {} wants a number from 1 to 255, or none, not '{width}'",
                    role.as_str()
                ),
            }
        })
        .collect()
}

/// `--threshold docs=0.7 --threshold code_change=0.85`, or `none`. None when the flag was
/// not given; an empty map for `none`, which clears what is signed.
fn parse_thresholds(values: &[String]) -> Result<Option<BTreeMap<String, f64>>> {
    if values.is_empty() {
        return Ok(None);
    }
    if values.iter().any(|v| v.trim().eq_ignore_ascii_case("none")) {
        return Ok(Some(BTreeMap::new()));
    }
    let mut out = BTreeMap::new();
    for value in values {
        let Some((kind, p)) = value.split_once('=') else {
            bail!("--threshold wants KIND=P, like docs=0.7, not '{value}'");
        };
        let kind = ferryman_channel::work::WorkKind::parse(kind.trim())?;
        let p: f64 = p
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("--threshold {}: '{p}' is not a number", kind.as_str()))?;
        if !(p > 0.0 && p <= 1.0) {
            bail!(
                "--threshold {}={p}: a success probability above 0 and at most 1",
                kind.as_str()
            );
        }
        out.insert(kind.as_str().to_string(), p);
    }
    Ok(Some(out))
}

/// `--bias 'nvidia*=3'`, or `none`: a selector and a weight. Same shape as thresholds.
fn parse_biases(values: &[String]) -> Result<Option<BTreeMap<String, f64>>> {
    if values.is_empty() {
        return Ok(None);
    }
    if values.iter().any(|v| v.trim().eq_ignore_ascii_case("none")) {
        return Ok(Some(BTreeMap::new()));
    }
    let mut out = BTreeMap::new();
    for value in values {
        let Some((selector, weight)) = value.rsplit_once('=') else {
            bail!("--bias wants SELECTOR=WEIGHT, like 'nvidia*=3', not '{value}'");
        };
        let selector = selector.trim();
        if selector.is_empty() {
            bail!("--bias '{value}' names no engine");
        }
        let weight: f64 = weight
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("--bias {selector}: '{weight}' is not a number"))?;
        if !weight.is_finite() {
            bail!("--bias {selector}: the weight must be a finite number");
        }
        out.insert(selector.to_string(), weight);
    }
    Ok(Some(out))
}

/// What `ferry engines policy team` was asked for, as [`TeamOptions`].
fn team_options(
    subscription_roles: &[String],
    width: &[String],
    effort: &[String],
) -> Result<TeamOptions> {
    let mut widths = BTreeMap::new();
    for (role, width) in parse_widths(width)? {
        match width {
            Some(width) => widths.insert(role, width),
            None => bail!(
                "--width {}=none: the team preset always caps a role; set it afterwards with \
                 `ferry engines policy set --width {}=none`",
                role.as_str(),
                role.as_str()
            ),
        };
    }
    Ok(TeamOptions {
        subscription_roles: parse_roles("--allow-subscriptions-for", subscription_roles)?
            .unwrap_or_default(),
        width: widths,
        effort: parse_efforts(effort)?,
    })
}

/// The options as the flags that make them, to print under a proposal.
fn options_flags(options: &TeamOptions) -> String {
    let mut flags = String::new();
    if !options.subscription_roles.is_empty() {
        flags.push_str(&format!(
            " --allow-subscriptions-for {}",
            options
                .subscription_roles
                .iter()
                .map(|role| role.as_str())
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    for (role, width) in &options.width {
        flags.push_str(&format!(" --width {}={width}", role.as_str()));
    }
    for (role, effort) in &options.effort {
        flags.push_str(&format!(" --effort {}={}", role.as_str(), effort.as_str()));
    }
    flags
}

/// The options for one project: the roles opened to a capped subscription are the ones the
/// policy in force has, unless the person named some (`--allow-subscriptions-for`).
fn keeping_roles(
    options: &TeamOptions,
    explicit: bool,
    channel: &Path,
    project: &str,
) -> TeamOptions {
    let mut options = options.clone();
    if !explicit {
        options.subscription_roles = policy::effective(channel, project).0.subscription_roles;
    }
    options
}

/// The team preset for one project as it would be signed: laid over the policy in force,
/// so the master's `never`, caps, auto-merge, adversary mode and `where` stay.
fn team_signed(
    channel: &Path,
    project: &str,
    options: &TeamOptions,
    explicit: bool,
) -> policy::Recommendation {
    let options = keeping_roles(options, explicit, channel, project);
    let mut proposal = team_proposal(channel, &options);
    let in_force = policy::effective(channel, project).0;
    proposal.policy = policy::apply_team(&in_force, &proposal.policy);
    proposal
}

/// `ferry engines policy team`: show the proposal for each project; with `accept`, sign it.
fn team(
    which: &ImproveProject,
    options: &TeamOptions,
    explicit: bool,
    accept: bool,
    as_json: bool,
) -> Result<()> {
    if accept && as_json {
        bail!(
            "--accept and --json do not combine: read the proposal, then accept it without --json"
        );
    }
    let mut out: Vec<Value> = Vec::new();
    for (project, channel, _) in projects(which)? {
        let proposal = team_signed(&channel, &project, options, explicit);
        let warnings = policy::subscription_warnings(&proposal.policy, &fleet(&channel));
        if as_json {
            out.push(json!({
                "project": project,
                "policy": proposal.policy,
                "reasons": proposal.reasons,
                "warnings": warnings,
            }));
            continue;
        }
        println!(
            "{project}: team preset{}",
            if accept { "" } else { " (proposal)" }
        );
        for line in proposal.policy.describe() {
            println!("  {line}");
        }
        println!("  why:");
        for reason in &proposal.reasons {
            println!("    - {reason}");
        }
        for warning in &warnings {
            println!("  warning: {warning}");
        }
        if !accept {
            println!(
                "  accept it: ferry engines policy team {project} --accept{}",
                options_flags(options)
            );
        }
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    }
    if accept {
        let options = options.clone();
        sign_each(
            which,
            "set to the team preset",
            move |project, channel, _| {
                Ok(Some(
                    team_signed(channel, project, &options, explicit).policy,
                ))
            },
        )?;
    }
    Ok(())
}

pub(crate) async fn command(command: PolicyCommand) -> Result<()> {
    match command {
        PolicyCommand::Show { which, json } => show(&which, json),
        PolicyCommand::Recommend { which, json } => {
            recommend(&which, json)?;
            if !json {
                suggest_omniroute(&which).await;
            }
            Ok(())
        }
        PolicyCommand::Accept { which } => {
            sign_each(&which, "accepted", |_, channel, current| {
                // Laid over the policy in force: accepting engine preferences keeps the
                // master's `never`, caps, auto-merge and adversary mode.
                Ok(Some(policy::apply_recommendation(
                    &current,
                    &recommendation(channel).policy,
                )))
            })
        }
        PolicyCommand::Team {
            which,
            allow_subscriptions_for,
            width,
            effort,
            accept,
            json,
        } => {
            let options = team_options(&allow_subscriptions_for, &width, &effort)?;
            team(
                &which,
                &options,
                !allow_subscriptions_for.is_empty(),
                accept,
                json,
            )
        }
        PolicyCommand::Set {
            which,
            improve,
            review,
            roles,
            prefer,
            never,
            machines,
            cap_usd,
            protect_subscriptions,
            never_applies_to,
            auto_merge,
            adversary,
            adversary_agents,
            adversary_never,
            effort,
            width,
            allow_subscriptions_for,
            routing,
            threshold,
            bias,
            ask,
            agent,
        } => {
            if ask {
                let others = improve.is_some()
                    || review.is_some()
                    || !never.is_empty()
                    || !machines.is_empty()
                    || cap_usd.is_some()
                    || never_applies_to.is_some()
                    || auto_merge.is_some()
                    || adversary.is_some()
                    || !adversary_agents.is_empty()
                    || !adversary_never.is_empty()
                    || !effort.is_empty()
                    || !width.is_empty()
                    || routing.is_some()
                    || !threshold.is_empty()
                    || !bias.is_empty();
                if others {
                    bail!(
                        "a card proposes --role/--prefer, --protect-subscriptions and                          --allow-subscriptions-for; sign the rest as the master"
                    );
                }
                let mut change = policy::PolicyChange {
                    protect_subscriptions,
                    subscription_roles: parse_roles(
                        "--allow-subscriptions-for",
                        &allow_subscriptions_for,
                    )?,
                    ..policy::PolicyChange::default()
                };
                if !prefer.is_empty() {
                    let roles: Vec<Role> = if roles.is_empty() {
                        Role::BUILDING.to_vec()
                    } else {
                        roles
                            .iter()
                            .map(|role| Role::parse(role))
                            .collect::<Result<_>>()?
                    };
                    for role in roles {
                        change
                            .prefer
                            .insert(role.as_str().to_string(), prefer.clone());
                    }
                }
                return ask_cards(&which, &change, agent.as_deref());
            }
            let efforts = parse_efforts(&effort)?;
            let widths = parse_widths(&width)?;
            let thresholds = parse_thresholds(&threshold)?;
            let biases = parse_biases(&bias)?;
            let subscription_roles =
                parse_roles("--allow-subscriptions-for", &allow_subscriptions_for)?;
            // The adversary is never a default: `--prefer deepseek` with no `--role` sets
            // the four roles that build and judge, and leaves who challenges them alone.
            let roles: Vec<Role> = if roles.is_empty() {
                Role::BUILDING.to_vec()
            } else {
                roles
                    .iter()
                    .map(|role| Role::parse(role))
                    .collect::<Result<_>>()?
            };
            let scope = never_applies_to
                .as_deref()
                .map(|scope| match scope.trim().to_ascii_lowercase().as_str() {
                    "background" => Ok(NeverScope::Background),
                    "all" => Ok(NeverScope::All),
                    other => bail!("--never-applies-to is background or all, not '{other}'"),
                })
                .transpose()?;
            if improve.is_none()
                && review.is_none()
                && prefer.is_empty()
                && never.is_empty()
                && machines.is_empty()
                && cap_usd.is_none()
                && protect_subscriptions.is_none()
                && scope.is_none()
                && auto_merge.is_none()
                && adversary.is_none()
                && adversary_agents.is_empty()
                && adversary_never.is_empty()
                && efforts.is_empty()
                && widths.is_empty()
                && subscription_roles.is_none()
                && routing.is_none()
                && thresholds.is_none()
                && biases.is_none()
            {
                bail!(
                    "nothing to set: name --improve, --review, --prefer, --never, --where, \
                     --cap-usd, --protect-subscriptions, --never-applies-to, --auto-merge, \
                     --adversary, --adversary-agents, --adversary-never, --effort, --width, \
                     --allow-subscriptions-for, --routing, --threshold or --bias"
                );
            }
            sign_each(&which, "set", |_, _, mut current| {
                if let Some(selector) = &improve {
                    current.set_improvement_engine(selector);
                }
                if let Some(selector) = &review {
                    current.set_review_engine(selector);
                }
                for role in &roles {
                    if !prefer.is_empty() {
                        current
                            .prefer
                            .insert(role.as_str().to_string(), prefer.clone());
                    }
                    if let Some(cap) = cap_usd {
                        current.caps_usd.insert(role.as_str().to_string(), cap);
                    }
                }
                if !never.is_empty() {
                    current.never.clone_from(&never);
                }
                if !machines.is_empty() {
                    current.machines = if machines.iter().any(|m| m.eq_ignore_ascii_case("any")) {
                        Vec::new()
                    } else {
                        machines.clone()
                    };
                }
                if let Some(protect) = protect_subscriptions {
                    current.protect_subscriptions = protect;
                }
                if let Some(scope) = scope {
                    current.never_applies_to = scope;
                }
                if let Some(mode) = auto_merge {
                    current.auto_merge = mode;
                }
                if let Some(mode) = adversary {
                    current.adversary = mode;
                }
                if !adversary_agents.is_empty() {
                    current.adversary_agents = if adversary_agents
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case("any"))
                    {
                        Vec::new()
                    } else {
                        adversary_agents.clone()
                    };
                }
                if !adversary_never.is_empty() {
                    current.adversary_never = if adversary_never
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case("none"))
                    {
                        Vec::new()
                    } else {
                        adversary_never.clone()
                    };
                }
                current.effort.extend(efforts.clone());
                for (role, width) in &widths {
                    match width {
                        Some(width) => current.width.insert(*role, *width),
                        None => current.width.remove(role),
                    };
                }
                if let Some(roles) = &subscription_roles {
                    current.subscription_roles.clone_from(roles);
                }
                if let Some(mode) = routing {
                    current.routing = mode;
                }
                if let Some(thresholds) = &thresholds {
                    // `none` is an empty map: it clears them. Otherwise each one is set
                    // beside the others already signed.
                    if thresholds.is_empty() {
                        current.thresholds.clear();
                    } else {
                        current.thresholds.extend(thresholds.clone());
                    }
                }
                if let Some(biases) = &biases {
                    if biases.is_empty() {
                        current.bias.clear();
                    } else {
                        current.bias.extend(biases.clone());
                    }
                }
                Ok(Some(current))
            })
        }
        PolicyCommand::Clear { which } => {
            // The adversary's terms are their own file and stay as signed.
            sign_each(&which, "cleared - back to auto", |_, _, _| Ok(None))
        }
    }
}

/// File a card proposing exactly `change` in each project `which` means (`--all`: every
/// project the fleet's master masters), asked by this machine's agent. Signs nothing.
fn ask_cards(
    which: &ImproveProject,
    change: &policy::PolicyChange,
    agent: Option<&str>,
) -> Result<()> {
    change.check()?;
    let master = ferryman_channel::ferry::find_root()
        .and_then(|root| ferryman_ops::fleet::dominant_master(&root));
    let me = match agent {
        Some(name) => name.to_string(),
        None => ferryman_ops::identity::machine_name()?,
    };
    let mut filed = 0;
    for (project, channel, attachment) in projects(which)? {
        // A channel-only stand-in: the channel folder holds no checkout settings, so
        // `route_for` on it fails, and a card needs only the channel and the roster.
        let route = ferryman_channel::route_for(&channel).unwrap_or_else(|_| {
            ferryman_channel::ProjectRoute {
                project_id: project.clone(),
                workspace: channel.clone(),
                attachment: attachment.clone(),
                communications: channel.clone(),
                shared_remote: String::new(),
                git_remote: String::new(),
                git_visibility: String::new(),
                agents: ferryman_channel::read_agent_roster(&channel).unwrap_or_default(),
            }
        });
        let masters = ferryman_channel::master::read_master(&route)
            .ok()
            .flatten()
            .map(|declared| declared.master);
        if which.all && (masters.is_none() || masters != master) {
            continue;
        }
        let Some(identity) = ferryman_channel::AgentIdentity::load_existing(&me, &attachment)?
        else {
            println!("  {project}: skipped - {me} has no key in this project");
            continue;
        };
        match policy::ask_change(&route, &identity, change) {
            Ok((id, true)) => {
                filed += 1;
                println!("  {project}: card {id} filed");
            }
            Ok((id, false)) => println!("  {project}: card {id} was already filed"),
            Err(error) => println!("  {project}: skipped - {error:#}"),
        }
    }
    println!(
        "{filed} card(s) filed: \"{}\". Approving one, on the phone or the dashboard,          changes exactly that in its project.",
        change.describe()
    );
    Ok(())
}

/// Sign `change` of each project's current policy as its master. `None` is auto.
fn sign_each(
    which: &ImproveProject,
    verb: &str,
    change: impl Fn(&str, &Path, Policy) -> Result<Option<Policy>>,
) -> Result<()> {
    let mut me: Option<String> = None;
    let mut changed = 0;
    for (project, channel, attachment) in projects(which)? {
        let signer = if which.all {
            mastered_signer(&channel, &attachment, me.as_deref())
        } else {
            match ferryman_channel::ferry::master_of(&channel)? {
                Some(master) => {
                    signing_identity_in(&attachment, &master).map(|identity| (master, identity))
                }
                None => bail!(
                    "{project} has no master, and only its master sets the engine policy.\n\
                     \n\
                     Claim every project that has none:  ferry root master"
                ),
            }
        };
        let (master, identity) = match signer {
            Ok(signer) => signer,
            Err(error) if which.all => {
                println!("  {project}: skipped - {error:#}");
                continue;
            }
            Err(error) => return Err(error),
        };
        me.get_or_insert(master.clone());
        // The policy in force as a whole - the engine policy with the master's adversary
        // terms laid over it - so a change to one part does not reset the other.
        let current = policy::effective(&channel, &project).0;
        let next = change(&project, &channel, current)?;
        match policy::set_policy(&channel, &project, next, &identity) {
            Ok(true) => {
                changed += 1;
                println!("  {project}: engine policy {verb}, signed by {master}");
            }
            Ok(false) => println!("  {project}: already so"),
            Err(error) if which.all => println!("  {project}: skipped - {error:#}"),
            Err(error) => return Err(error),
        }
    }
    println!(
        "engine policy {verb} in {changed} project(s); every machine that syncs a channel \
         follows it"
    );
    Ok(())
}

fn show(which: &ImproveProject, as_json: bool) -> Result<()> {
    let mut out: Vec<Value> = Vec::new();
    for (project, channel, _) in all_or_one(which)? {
        let (policy, setting) = policy::effective(&channel, &project);
        let adversary = policy::adversary_setting(&channel, &project);
        let engines = fleet(&channel);
        let mixed = ferryman_channel::route_for(&channel)
            .ok()
            .and_then(|route| policy::mixed_fleet_warning(&route));
        if as_json {
            out.push(json!({
                "project": project,
                "auto": setting.as_ref().is_none_or(|s| s.policy.is_none()),
                "set_by": setting.as_ref().map(policy::PolicySetting::set_by),
                "set_at": setting.as_ref().map(|s| s.set_at),
                "adversary_set_by": adversary.as_ref().map(|s| s.signed_by.clone()),
                "adversary_set_at": adversary.as_ref().map(|s| s.set_at),
                "policy": policy,
                "effective": policy::view(&policy, &engines),
                "warnings": policy::subscription_warnings(&policy, &engines),
                "mixed_fleet_warning": mixed,
            }));
            continue;
        }
        println!("{project}: {}", source(setting.as_ref()));
        for line in policy.describe() {
            println!("  {line}");
        }
        if policy.routing == policy::Routing::Smart {
            println!(
                "  routing: smart (the default) - the cheapest engine that clears the \
                 threshold for the work; `ferry route simulate` shows it"
            );
        }
        println!("  {}", adversary_source(adversary.as_ref()));
        if let Some(warning) = &mixed {
            println!("  warning: {warning}");
        }
        if engines.is_empty() {
            println!("  no worker has published its engines here yet");
        } else {
            println!("  now, over the engines the fleet published:");
            for line in policy::summary(&policy, &engines) {
                println!("    {line}");
            }
            println!("  effort, width and size class per role:");
            for line in policy::role_lines(&policy, &engines) {
                println!("    {line}");
            }
            for warning in policy::subscription_warnings(&policy, &engines) {
                println!("  warning: {warning}");
            }
        }
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    }
    Ok(())
}

/// Who set the policy in force, as a person reads it.
pub(crate) fn source(setting: Option<&policy::PolicySetting>) -> String {
    match setting {
        Some(setting) if setting.policy.is_some() => format!(
            "policy signed by {}, {} UTC",
            setting.set_by(),
            setting.set_at.format("%Y-%m-%d %H:%M")
        ),
        Some(setting) => format!("auto, chosen by {}", setting.set_by()),
        None => "auto (no policy signed; subscriptions protected)".to_string(),
    }
}

/// Who set the adversary's terms, as a person reads it.
pub(crate) fn adversary_source(setting: Option<&policy::AdversarySetting>) -> String {
    match setting {
        Some(setting) => format!(
            "adversary policy signed by {} (the master only), {} UTC",
            setting.signed_by,
            setting.set_at.format("%Y-%m-%d %H:%M")
        ),
        None => "adversary policy: none signed - advisory, auto choice, no allowlist, no cap"
            .to_string(),
    }
}

/// `--all` means every project in the ferry root here, for reading; otherwise one.
fn all_or_one(which: &ImproveProject) -> Result<Vec<(String, PathBuf, PathBuf)>> {
    projects(which)
}

fn recommend(which: &ImproveProject, as_json: bool) -> Result<()> {
    let mut out: Vec<Value> = Vec::new();
    for (project, channel, _) in all_or_one(which)? {
        let proposal = recommendation(&channel);
        if as_json {
            out.push(json!({
                "project": project,
                "policy": proposal.policy,
                "reasons": proposal.reasons,
            }));
            continue;
        }
        println!("{project}: recommended");
        for line in proposal.policy.describe() {
            println!("  {line}");
        }
        println!("  why:");
        for reason in &proposal.reasons {
            println!("    - {reason}");
        }
        println!("  accept it: ferry engines policy accept {project}");
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    }
    Ok(())
}

/// When OmniRoute answers on this machine and no engine in the fleet goes through it,
/// say so, with the agent.toml lines that add it.
async fn suggest_omniroute(which: &ImproveProject) {
    let Some(catalog) = ferryman_ops::omniroute::detect().await else {
        return;
    };
    let used = projects(which).is_ok_and(|all| {
        all.iter()
            .any(|(_, channel, _)| fleet(channel).iter().any(|engine| !engine.route.is_empty()))
    });
    if !used {
        println!("\n{}", ferryman_ops::omniroute::suggestion(&catalog));
    }
}

/// After `ferry improve on`: for the projects just switched on that have no policy of
/// their own, show what auto would choose and offer to sign it. At a terminal the
/// master is asked once; anywhere else the command to accept it is printed.
pub(crate) fn offer(signed: &[(String, PathBuf, ferryman_channel::AgentIdentity)]) {
    let without: Vec<&(String, PathBuf, ferryman_channel::AgentIdentity)> = signed
        .iter()
        .filter(|(project, channel, _)| !policy::is_set(channel, project))
        .collect();
    if without.is_empty() {
        return;
    }
    println!(
        "\n{} project(s) have no engine policy. Self-improve runs on auto until one is set: \
         local and free engines first, subscriptions never.",
        without.len()
    );
    for (project, channel, _) in &without {
        let proposal = recommendation(channel);
        println!("{project}, recommended:");
        for line in proposal.policy.describe() {
            println!("  {line}");
        }
        for reason in proposal.reasons.iter().take(8) {
            println!("  - {reason}");
        }
    }
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if !interactive {
        println!(
            "accept it with: ferry engines policy accept{}",
            if without.len() > 1 { " --all" } else { "" }
        );
        return;
    }
    print!("Sign the recommended engine policy now? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer).is_err()
        || !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    {
        println!("left on auto; 'ferry engines policy accept' signs it later");
        return;
    }
    for (project, channel, identity) in without {
        // Laid over what is in force, so signing engine preferences keeps the adversary's
        // mode, allowlist and cap the master already signed.
        let in_force = policy::effective(channel, project).0;
        match policy::set_policy(
            channel,
            project,
            Some(policy::apply_recommendation(
                &in_force,
                &recommendation(channel).policy,
            )),
            identity,
        ) {
            Ok(_) => println!("  {project}: engine policy accepted"),
            Err(error) => println!("  {project}: not signed - {error:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: PolicyCommand,
    }

    #[test]
    fn the_simple_choice_parses() {
        let cli = Cli::try_parse_from([
            "policy",
            "set",
            "--improve",
            "nemotron",
            "--review",
            "deepseek",
            "--never",
            "claude",
            "--where",
            "grouchly",
            "--auto-merge",
            "low-risk",
            "--all",
        ])
        .unwrap();
        let PolicyCommand::Set {
            improve,
            review,
            auto_merge,
            ..
        } = cli.command
        else {
            panic!("not set")
        };
        assert_eq!(improve.as_deref(), Some("nemotron"));
        assert_eq!(review.as_deref(), Some("deepseek"));
        assert_eq!(auto_merge, Some(policy::AutoMerge::LowRisk));
    }

    /// 14 Dec: neither machine's own name had a key in ferryman, so no card could be filed for
    /// Josh's phone. `--agent` names who files it; it is only for `--ask`, which signs nothing.
    #[test]
    fn a_card_can_be_filed_by_a_named_agent_and_only_a_card() {
        let cli = Cli::try_parse_from([
            "policy",
            "set",
            "ferryman",
            "--allow-subscriptions-for",
            "plan,build",
            "--ask",
            "--as",
            "charon",
        ])
        .unwrap();
        let PolicyCommand::Set { ask, agent, .. } = cli.command else {
            panic!("not set")
        };
        assert!(ask);
        assert_eq!(agent.as_deref(), Some("charon"));
        assert!(
            Cli::try_parse_from([
                "policy", "set", "ferryman", "--never", "x", "--agent", "charon"
            ])
            .is_err(),
            "--agent never signs a policy: it only files a card"
        );
    }

    /// Josh's own policy, as the docs give it, parses into what it says.
    #[test]
    fn the_documented_set_command_parses() {
        let cli = Cli::try_parse_from([
            "policy", "set", "--prefer", "nemotron", "--prefer", "deepseek", "--never", "claude",
            "--where", "grouchly", "--all",
        ])
        .unwrap();
        let PolicyCommand::Set {
            which,
            roles,
            prefer,
            never,
            machines,
            ..
        } = cli.command
        else {
            panic!("not set")
        };
        assert!(which.all);
        assert!(roles.is_empty(), "every role");
        assert_eq!(prefer, ["nemotron", "deepseek"]);
        assert_eq!(never, ["claude"]);
        assert_eq!(machines, ["grouchly"]);
        assert!(
            Cli::try_parse_from(["policy", "set", "--role", "build", "--cap-usd", "2.5"]).is_ok()
        );
        assert!(Cli::try_parse_from(["policy", "accept", "--all"]).is_ok());
        assert!(Cli::try_parse_from(["policy", "recommend", "ferryman", "--json"]).is_ok());
    }

    #[test]
    fn the_source_line_says_who_set_it_or_that_it_is_auto() {
        assert!(source(None).starts_with("auto"));
    }

    #[test]
    fn the_adversary_role_and_mode_parse_and_the_default_roles_leave_it_out() {
        let cli = Cli::try_parse_from([
            "policy",
            "set",
            "--role",
            "adversary",
            "--prefer",
            "deepseek",
            "--adversary",
            "blocking",
        ])
        .unwrap();
        let PolicyCommand::Set {
            roles,
            prefer,
            adversary,
            ..
        } = cli.command
        else {
            panic!("not set")
        };
        assert_eq!(roles, ["adversary"]);
        assert_eq!(prefer, ["deepseek"]);
        assert_eq!(adversary, Some(policy::AdversaryMode::Blocking));
        assert!(Role::parse(&roles[0]).is_ok());
        for mode in ["off", "advisory", "blocking"] {
            assert!(
                Cli::try_parse_from(["policy", "set", "--adversary", mode]).is_ok(),
                "{mode}"
            );
        }
        assert!(Cli::try_parse_from(["policy", "set", "--adversary", "sometimes"]).is_err());
        // Without --role the building roles are set; who challenges is its own choice.
        assert!(!Role::BUILDING.contains(&Role::Adversary));
    }

    #[test]
    fn the_team_command_and_the_effort_flags_parse() {
        let cli = Cli::try_parse_from([
            "policy",
            "team",
            "ferryman",
            "--allow-subscriptions-for",
            "build,chore",
            "--width",
            "build=4",
            "--effort",
            "plan=high",
            "--accept",
        ])
        .unwrap();
        let PolicyCommand::Team {
            allow_subscriptions_for,
            width,
            effort,
            accept,
            json,
            ..
        } = cli.command
        else {
            panic!("not team")
        };
        assert!(accept && !json);
        assert_eq!(allow_subscriptions_for, ["build", "chore"]);
        let options = team_options(&allow_subscriptions_for, &width, &effort).unwrap();
        assert_eq!(options.subscription_roles, [Role::Build, Role::Chore]);
        assert_eq!(options.width, BTreeMap::from([(Role::Build, 4)]));
        assert_eq!(options.effort, BTreeMap::from([(Role::Plan, Effort::High)]));
        assert_eq!(
            options_flags(&options),
            " --allow-subscriptions-for build,chore --width build=4 --effort plan=high"
        );
        assert!(Cli::try_parse_from(["policy", "team", "--all"]).is_ok());
        assert!(Cli::try_parse_from(["policy", "team", "--json"]).is_ok());

        let cli = Cli::try_parse_from([
            "policy",
            "set",
            "--effort",
            "build=medium",
            "--width",
            "chore=4",
            "--allow-subscriptions-for",
            "none",
        ])
        .unwrap();
        let PolicyCommand::Set {
            effort,
            width,
            allow_subscriptions_for,
            ..
        } = cli.command
        else {
            panic!("not set")
        };
        assert_eq!(
            parse_efforts(&effort).unwrap(),
            BTreeMap::from([(Role::Build, Effort::Medium)])
        );
        assert_eq!(
            parse_widths(&width).unwrap(),
            BTreeMap::from([(Role::Chore, Some(4))])
        );
        assert_eq!(
            parse_roles("--allow-subscriptions-for", &allow_subscriptions_for).unwrap(),
            Some(Vec::new()),
            "none clears the list"
        );
        assert_eq!(
            parse_roles("--x", &[]).unwrap(),
            None,
            "absent changes nothing"
        );
    }

    #[test]
    fn nonsense_effort_and_width_are_refused_with_a_reason() {
        let one = |value: &str| vec![value.to_string()];
        assert!(parse_efforts(&one("build")).is_err(), "no =");
        assert!(parse_efforts(&one("builder=low")).is_err(), "no such role");
        assert!(
            parse_efforts(&one("build=extreme")).is_err(),
            "no such level"
        );
        assert!(parse_widths(&one("build=0")).is_err(), "0 stops the role");
        assert!(parse_widths(&one("build=300")).is_err(), "over a byte");
        assert!(parse_widths(&one("build=many")).is_err());
        assert_eq!(
            parse_widths(&one("build=none")).unwrap(),
            BTreeMap::from([(Role::Build, None)])
        );
        assert!(
            team_options(&[], &one("build=none"), &[]).is_err(),
            "the preset always caps"
        );
        assert!(parse_roles("--x", &one("builder")).is_err());
    }

    #[test]
    fn the_routing_flags_parse_and_refuse_nonsense() {
        let one = |value: &str| vec![value.to_string()];
        let cli = Cli::try_parse_from([
            "policy",
            "set",
            "--routing",
            "ordered",
            "--threshold",
            "docs=0.7",
            "--bias",
            "nvidia*=3",
        ])
        .unwrap();
        let PolicyCommand::Set {
            routing,
            threshold,
            bias,
            ..
        } = cli.command
        else {
            panic!("not set")
        };
        assert_eq!(routing, Some(policy::Routing::Ordered));
        assert_eq!(
            parse_thresholds(&threshold).unwrap(),
            Some(BTreeMap::from([("docs".to_string(), 0.7)]))
        );
        assert_eq!(
            parse_biases(&bias).unwrap(),
            Some(BTreeMap::from([("nvidia*".to_string(), 3.0)]))
        );
        assert!(Cli::try_parse_from(["policy", "set", "--routing", "random"]).is_err());
        assert_eq!(
            parse_thresholds(&[]).unwrap(),
            None,
            "absent changes nothing"
        );
        assert_eq!(
            parse_thresholds(&one("none")).unwrap(),
            Some(BTreeMap::new()),
            "none clears"
        );
        assert!(parse_thresholds(&one("docs")).is_err(), "no =");
        assert!(
            parse_thresholds(&one("docs=0")).is_err(),
            "never sufficient"
        );
        assert!(parse_thresholds(&one("docs=1.5")).is_err(), "over 1");
        assert!(parse_thresholds(&one("docs=high")).is_err());
        assert!(
            parse_thresholds(&one("nonsense=0.5")).is_err(),
            "no such kind"
        );
        assert!(parse_biases(&one("nvidia*")).is_err(), "no =");
        assert!(parse_biases(&one("=3")).is_err(), "no selector");
        assert!(parse_biases(&one("nvidia*=lots")).is_err());
        assert_eq!(
            parse_biases(&one("none")).unwrap(),
            Some(BTreeMap::new()),
            "none clears"
        );
    }
}
