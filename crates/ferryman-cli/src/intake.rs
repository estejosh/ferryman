//! Join intake: a project the fleet does not have yet asks to join, and Ferryman decides.
//!
//! Joining is self-serve: an app that names a new project files a request here instead of
//! being turned away. The head answers each request with exactly one outcome: accepted and
//! put in line (the requester is told its place), or rejected with the reason and what would
//! fix it (the requester fixes it and asks again). Nothing is left waiting: a request still
//! undecided at its deadline is escalated, again each deadline after, until it is answered.
//!
//! Records live in `<root>/fleet/intake/<project>.json`, one per project, synced fleet-wide.
//! The head hears of each request, and of each escalation, as an order in the `ferryman`
//! project. Requests never travel as chat messages.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};
use clap::Subcommand;
use ferryman_channel::{AgentIdentity, ProjectRoute};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// How long the head has to answer before a request is escalated.
pub const DEADLINE_HOURS: i64 = 24;
/// The project whose head decides.
pub const HEAD_PROJECT: &str = "ferryman";

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Waiting,
    Accepted,
    Rejected,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Request {
    pub project: String,
    pub by: String,
    pub about: String,
    pub asked_at: DateTime<Utc>,
    /// When an undecided request is next escalated.
    pub due: DateTime<Utc>,
    pub state: State,
    #[serde(default)]
    pub escalations: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<DateTime<Utc>>,
}

/// `<root>/fleet/intake` on this machine, if it has a ferry root.
#[must_use]
pub fn root_dir() -> Option<PathBuf> {
    ferryman_channel::ferry::find_root().map(|root| root.fleet_dir().join("intake"))
}

fn path(dir: &Path, project: &str) -> Result<PathBuf> {
    if !ferryman_channel::is_safe_component(project) {
        bail!("a project name is letters, digits, '.', '-' and '_'");
    }
    Ok(dir.join(format!("{project}.json")))
}

pub fn read(dir: &Path, project: &str) -> Result<Option<Request>> {
    let path = path(dir, project)?;
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(
            serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn write(dir: &Path, request: &Request) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = path(dir, &request.project)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(request)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn list(dir: &Path) -> Vec<Request> {
    let mut all: Vec<Request> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|text| serde_json::from_str(&text).ok())
        .collect();
    all.sort_by_key(|r| r.asked_at);
    all
}

/// File a request, or return the one already open. A rejected request is filed afresh
/// when `about` is given (the fix); without it the rejection stands. `Ok(None)` means there
/// is nothing to file: no request yet and no `about` to file it with.
pub fn file(
    dir: &Path,
    project: &str,
    by: &str,
    about: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(Option<Request>, bool)> {
    let about = about.map(str::trim).filter(|a| !a.is_empty());
    let existing = read(dir, project)?;
    let resubmit = matches!(&existing, Some(r) if r.state == State::Rejected) && about.is_some();
    if existing.is_some() && !resubmit {
        return Ok((existing, false));
    }
    let Some(about) = about else {
        return Ok((None, false));
    };
    let request = Request {
        project: project.to_string(),
        by: by.to_string(),
        about: about.chars().take(1500).collect(),
        asked_at: now,
        due: now + Duration::hours(DEADLINE_HOURS),
        state: State::Waiting,
        escalations: 0,
        reason: None,
        fix: None,
        decided_by: None,
        decided_at: None,
    };
    write(dir, &request)?;
    Ok((Some(request), true))
}

/// The head's answer. A rejection must say why and what would fix it.
pub fn decide(
    dir: &Path,
    project: &str,
    accept: bool,
    reason: Option<&str>,
    fix: Option<&str>,
    by: &str,
    now: DateTime<Utc>,
) -> Result<Request> {
    let Some(mut request) = read(dir, project)? else {
        bail!("no join request for '{project}'");
    };
    let reason = reason.map(str::trim).filter(|s| !s.is_empty());
    let fix = fix.map(str::trim).filter(|s| !s.is_empty());
    if !accept && (reason.is_none() || fix.is_none()) {
        bail!("a rejection says why (--reason) and what would fix it (--fix)");
    }
    request.state = if accept {
        State::Accepted
    } else {
        State::Rejected
    };
    request.reason = reason.map(String::from);
    request.fix = fix.map(String::from);
    request.decided_by = Some(by.to_string());
    request.decided_at = Some(now);
    write(dir, &request)?;
    Ok(request)
}

/// An accepted request's place in line, 1-based, among accepted projects not set up yet.
pub fn place(dir: &Path, project: &str, existing: &[String]) -> Option<(usize, usize)> {
    let mut line: Vec<Request> = list(dir)
        .into_iter()
        .filter(|r| r.state == State::Accepted && !existing.contains(&r.project))
        .collect();
    line.sort_by_key(|r| r.decided_at);
    let at = line.iter().position(|r| r.project == project)?;
    Some((at + 1, line.len()))
}

/// Escalate every undecided request past its deadline, and push its deadline on. Returns
/// those escalated; each is told to the head as an order by the caller.
pub fn sweep(dir: &Path, now: DateTime<Utc>) -> Vec<Request> {
    let mut escalated = Vec::new();
    for mut request in list(dir) {
        if request.state == State::Waiting && request.due <= now {
            request.escalations += 1;
            request.due = now + Duration::hours(DEADLINE_HOURS);
            if write(dir, &request).is_ok() {
                escalated.push(request);
            }
        }
    }
    escalated
}

/// Tell the head: an order in the `ferryman` project. The id is fixed per request and
/// escalation, so two machines sweeping the same request file one order, not two.
///
/// Only with a key: an order with no signature shows on the dashboard as a record that
/// does not verify (4 Dec: `ferry intake list` on a machine with no agent key there filed
/// one in the requester's name). A machine without a key leaves it to one that has one.
pub fn notify_head(
    route: &ProjectRoute,
    signer: Option<&AgentIdentity>,
    request: &Request,
) -> Result<String> {
    let Some(signer) = signer else {
        bail!(
            "no agent key here to sign the order to the head; a machine that has one will send it"
        );
    };
    let project = &request.project;
    let (id, title) = match request.escalations {
        0 => (
            format!("join-{project}-{}", request.asked_at.timestamp_millis()),
            format!("Join request: '{project}' wants to work through Ferryman"),
        ),
        n => (
            format!(
                "join-{project}-{}-late{n}",
                request.asked_at.timestamp_millis()
            ),
            format!(
                "OVERDUE ({n}x): join request '{project}' has no answer{}",
                if n > 1 { ", Josh decides" } else { "" }
            ),
        ),
    };
    let task = format!(
        "{title}\n\nFrom {}. What it is: {}\n\nAnswer by {}: `ferry intake accept {project}` (puts it in line), or \
         `ferry intake reject {project} --reason \"...\" --fix \"...\"`. No request is left unanswered; \
         an undecided one is escalated every {DEADLINE_HOURS}h.",
        request.by,
        request.about,
        request.due.format("%Y-%m-%d %H:%M UTC"),
    );
    let mut order = ferryman_channel::Order {
        id: id.clone(),
        project_id: route.project_id.clone(),
        issued_by: signer.name().to_string(),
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
    };
    signer.sign_order(&mut order);
    ferryman_channel::issue_order(route, &order)?;
    Ok(id)
}

/// Sweep and tell the head of each escalation: only where the head's project is, so no
/// request is escalated without the head hearing of it.
pub fn sweep_and_notify(
    dir: &Path,
    head: &ProjectRoute,
    signer: Option<&AgentIdentity>,
) -> Vec<String> {
    let mut problems = Vec::new();
    // Escalating moves the deadline on; without a key to tell the head, that would push a
    // request on unheard. Leave it for the worker that holds a key.
    if signer.is_none() {
        return problems;
    }
    for request in sweep(dir, Utc::now()) {
        if let Err(e) = notify_head(head, signer, &request)
            && !format!("{e:#}").contains("already exists")
        {
            problems.push(format!(
                "intake: telling the head about '{}': {e:#}",
                request.project
            ));
        }
    }
    problems
}

/// What the requester is told, for every state.
#[must_use]
pub fn answer(request: &Request, place: Option<(usize, usize)>) -> (String, serde_json::Value) {
    let project = &request.project;
    let text = match request.state {
        State::Waiting => format!(
            "Your request to join as '{project}' is with Ferryman. It will be accepted and put in line, or \
             turned down with the reason and what would fix it, by {} (if not, it is escalated). Ask again \
             with ferry_join project={project}. Do not post this work into another project.",
            request.due.format("%Y-%m-%d %H:%M UTC")
        ),
        State::Accepted => match place {
            Some((at, of)) => format!(
                "'{project}' is accepted and in line: place {at} of {of}. Once it is set up, \
                 ferry_join project={project} seats you."
            ),
            None => format!(
                "'{project}' is accepted. ferry_join project={project} seats you once it is set up."
            ),
        },
        State::Rejected => format!(
            "'{project}' was turned down: {}. To fix: {}. Then ask again: ferry_join project={project} about=\"...\".",
            request.reason.as_deref().unwrap_or("no reason given"),
            request.fix.as_deref().unwrap_or("ask the head"),
        ),
    };
    let data = json!({
        "project": project,
        "join_request": request.state,
        "place": place.map(|(at, _)| at),
        "in_line": place.map(|(_, of)| of),
        "due": request.due,
        "reason": request.reason,
        "fix": request.fix,
    });
    (text, data)
}

#[derive(Subcommand, Debug, Clone)]
pub enum IntakeCommand {
    /// Every join request and its state; escalates any past its deadline.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Accept a request and put it in line.
    Accept {
        project: String,
        #[arg(long, default_value = "head")]
        by: String,
    },
    /// Turn a request down: say why and what would fix it.
    Reject {
        project: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        fix: String,
        #[arg(long, default_value = "head")]
        by: String,
    },
}

/// The identities one seat enrols: every keyed roster entry except the master, which is the
/// head's roster (live workers, the head, and the connector that asked). The second value
/// names the requester when it has no key on that roster, so it cannot be seated yet.
pub fn seat_identities(
    roster: &[ferryman_channel::AgentRoute],
    master: &str,
    requester: Option<&str>,
) -> (Vec<ferryman_ops::fleet::Identity>, Option<String>) {
    let identities = roster
        .iter()
        .filter(|a| !a.name.eq_ignore_ascii_case(master))
        .filter_map(|a| {
            let key = a
                .public_key
                .clone()
                .filter(|k| ferryman_ops::fleet::is_public_key(k))?;
            Some((a.name.clone(), "worker".to_owned(), key))
        })
        .collect();
    let missing = requester.filter(|who| {
        !roster.iter().any(|a| {
            a.name.eq_ignore_ascii_case(who)
                && a.public_key
                    .as_deref()
                    .is_some_and(ferryman_ops::fleet::is_public_key)
        })
    });
    (identities, missing.map(str::to_owned))
}

/// File the card that asks the master to seat `requester` as a Member of the set-up
/// `project`: the exact action, approved on the phone or the dashboard (ADR 0039). Asked by
/// this machine's agent in that project. Returns the card's id when it is there.
fn ask_seat(route: &ProjectRoute, requester: &str) -> Result<String> {
    let me = ferryman_ops::identity::machine_name()?;
    let Some(identity) = AgentIdentity::load_existing(&me, &route.attachment)? else {
        bail!("{me} has no key in {}", route.project_id);
    };
    ferryman_channel::seat::ask_approval(route, &identity, requester)?;
    Ok(format!(
        "seat-{}",
        ferryman_channel::canonical_agent_name(requester)
    ))
}

/// Once the project is set up (in the ferry root), seat it. First, always, a card for the
/// master: seat the requester as a Member, approved on the phone or the dashboard. Then,
/// only where the master's key is at hand (unlocked here, or a person at this terminal),
/// ONE master signing: every identity on the head's roster (the fleet's live workers, the
/// head, and the connector that asked) goes on its roster with the master's grant, and it
/// joins the fleet focus. Not set up yet: nothing to seat, and no signing is asked for.
fn seat(project: &str, requester: Option<&str>) -> Result<()> {
    use ferryman_ops::fleet;
    let Some(root) = ferryman_channel::ferry::find_root() else {
        return Ok(());
    };
    let Some(head) = root
        .read()
        .projects
        .into_iter()
        .find(|e| e.project_id == HEAD_PROJECT)
    else {
        return Ok(());
    };
    let Some(entry) = root
        .read()
        .projects
        .into_iter()
        .find(|e| e.project_id == project)
    else {
        println!(
            "not set up yet: run `ferry enable`, then `ferry intake accept {project}` again to seat it"
        );
        return Ok(());
    };
    if let Some(requester) = requester {
        match entry
            .route(&root)
            .and_then(|(route, _)| ask_seat(&route, requester))
        {
            Ok(id) => println!(
                "  card {id}: \"{}\" - approve it on the phone or the dashboard",
                ferryman_channel::seat::approval_text(project, requester)
            ),
            Err(why) => println!("  no seat card filed for {requester}: {why:#}"),
        }
    }
    {
        use std::io::IsTerminal;
        if crate::held_operator().is_none() && !std::io::stdin().is_terminal() {
            println!(
                "  the master's key is not here: the seat waits for that card, and the fleet's                  workers are enrolled the next time this runs where the key is"
            );
            return Ok(());
        }
    }
    let master = fleet::dominant_master(&root).context("no master to sign with")?;
    let roster = ferryman_channel::read_agent_roster(&head.channel)?;
    let (identities, missing) = seat_identities(&roster, &master, requester);
    if let Some(name) = missing {
        println!(
            "  {name}: no public key on the head's roster, so it is not seated; it seats when it is on the roster"
        );
    }
    let home = head.channel.clone();
    let mut signer = crate::bulk_signer(&root);
    let seated = fleet::seat_project(
        &root,
        project,
        &identities,
        &master,
        Some((&home, HEAD_PROJECT)),
        &mut signer,
    )?;
    for (name, outcome) in &seated.enrolled {
        println!("  {name}: {outcome:?}");
    }
    match seated.focus {
        Some(Ok(_)) => println!("  focus: '{project}' pinned"),
        Some(Err(why)) => println!("  focus: not set - {why}"),
        None => {}
    }
    Ok(())
}

pub fn command(command: IntakeCommand) -> Result<()> {
    let Some(dir) = root_dir() else {
        bail!("no ferry root on this machine");
    };
    match command {
        IntakeCommand::List { json } => {
            let head = crate::mcp_agent::root_routes()
                .into_iter()
                .find(|r| r.project_id == HEAD_PROJECT);
            if let Some(head) = &head {
                let signer = ferryman_ops::identity::machine_name().ok().and_then(|me| {
                    AgentIdentity::load_existing(&me, &head.attachment)
                        .ok()
                        .flatten()
                });
                for problem in sweep_and_notify(&dir, head, signer.as_ref()) {
                    eprintln!("{problem}");
                }
            }
            let all = list(&dir);
            if json {
                println!("{}", serde_json::to_string_pretty(&all)?);
            } else if all.is_empty() {
                println!("no join requests");
            } else {
                for r in all {
                    println!(
                        "{:<20} {:<9} by {:<16} due {}  {}",
                        r.project,
                        format!("{:?}", r.state).to_lowercase(),
                        r.by,
                        r.due.format("%Y-%m-%d %H:%M"),
                        crate::mcp_agent::short(&r.about, 60)
                    );
                }
            }
        }
        IntakeCommand::Accept { project, by } => {
            decide(&dir, &project, true, None, None, &by, Utc::now())?;
            println!(
                "accepted '{project}': it is in line; set it up with `ferry enable` and seat its app"
            );
            let requester = read(&dir, &project)?.map(|request| request.by);
            seat(&project, requester.as_deref())?;
        }
        IntakeCommand::Reject {
            project,
            reason,
            fix,
            by,
        } => {
            decide(
                &dir,
                &project,
                false,
                Some(&reason),
                Some(&fix),
                &by,
                Utc::now(),
            )?;
            println!("rejected '{project}'; the requester sees the reason and the fix");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(hours: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap() + Duration::hours(hours)
    }

    #[test]
    fn without_a_key_nothing_is_escalated_and_no_unsigned_order_is_filed() {
        let dir = tempfile::tempdir().unwrap();
        file(dir.path(), "late", "app", Some("a shop"), at(-100)).unwrap();
        let head = ProjectRoute {
            project_id: "ferryman".into(),
            workspace: dir.path().join("ferryman"),
            attachment: dir.path().join("ferryman"),
            communications: dir.path().join("comms"),
            shared_remote: String::new(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        assert!(sweep_and_notify(dir.path(), &head, None).is_empty());
        let request = read(dir.path(), "late").unwrap().unwrap();
        assert_eq!(
            request.escalations, 0,
            "a sweep with no key must not move the deadline on"
        );
        assert!(notify_head(&head, None, &request).is_err());
    }

    /// Accepting a join files the master's seat card for the requester, the exact action,
    /// so the phone or the dashboard can approve it with no master key at this machine.
    #[test]
    fn accepting_a_join_files_the_seat_card() {
        let dir = tempfile::tempdir().unwrap();
        let communications = dir.path().join("comms");
        std::fs::create_dir_all(&communications).unwrap();
        let mut route = ProjectRoute {
            project_id: "prism".into(),
            workspace: dir.path().join("prism"),
            attachment: dir.path().join("attachment"),
            communications,
            shared_remote: String::new(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        let josh = AgentIdentity::from_seed("josh", [1; 32]);
        let me = ferryman_ops::identity::machine_name().unwrap();
        let machine = AgentIdentity::load_or_create(&me, &route.attachment).unwrap();
        for identity in [&josh, &machine] {
            let agent = ferryman_channel::AgentRoute {
                name: identity.name().into(),
                role: "operator".into(),
                capabilities: Vec::new(),
                public_key: Some(identity.public_key_hex()),
                encryption_key: None,
            };
            ferryman_channel::register_agent(&route, &agent).unwrap();
            route.agents.push(agent);
        }
        ferryman_channel::master::initialize_master(&route, &josh, "josh").unwrap();

        let id = ask_seat(&route, "prism-chat").unwrap();
        assert_eq!(id, "seat-prism-chat");
        let card = ferryman_channel::questions::read(&route, &id).unwrap();
        assert_eq!(card.kind, ferryman_channel::questions::SEAT);
        assert_eq!(card.text, "Seat prism-chat as a Member of prism.");
        assert_eq!(card.options, ["Approve", "Decline"]);
    }

    #[test]
    fn nothing_is_filed_without_saying_what_the_project_is() {
        let dir = tempfile::tempdir().unwrap();
        let (request, filed) = file(dir.path(), "shelfstable", "app", None, at(0)).unwrap();
        assert!(request.is_none() && !filed);
        assert!(list(dir.path()).is_empty());
    }

    #[test]
    fn accepted_requests_are_put_in_line_in_the_order_they_were_accepted() {
        let dir = tempfile::tempdir().unwrap();
        for p in ["a", "b", "c"] {
            file(dir.path(), p, "app", Some("a shop"), at(0)).unwrap();
        }
        decide(dir.path(), "b", true, None, None, "head", at(1)).unwrap();
        decide(dir.path(), "a", true, None, None, "head", at(2)).unwrap();
        assert_eq!(place(dir.path(), "b", &[]), Some((1, 2)));
        assert_eq!(place(dir.path(), "a", &[]), Some((2, 2)));
        // Once b is set up it leaves the line.
        assert_eq!(place(dir.path(), "a", &["b".into()]), Some((1, 1)));
        let (text, _) = answer(&read(dir.path(), "a").unwrap().unwrap(), Some((1, 1)));
        assert!(text.contains("place 1 of 1"), "{text}");
        // A second join does not file it again.
        let (_, filed) = file(dir.path(), "a", "app", Some("again"), at(3)).unwrap();
        assert!(!filed);
    }

    #[test]
    fn a_rejection_says_why_and_how_to_fix_it_and_can_be_resubmitted() {
        let dir = tempfile::tempdir().unwrap();
        file(dir.path(), "shelfstable", "app", Some("art"), at(0)).unwrap();
        assert!(
            decide(
                dir.path(),
                "shelfstable",
                false,
                Some("vague"),
                None,
                "head",
                at(1)
            )
            .is_err()
        );
        decide(
            dir.path(),
            "shelfstable",
            false,
            Some("no repo named"),
            Some("say where its code lives"),
            "head",
            at(1),
        )
        .unwrap();
        let rejected = read(dir.path(), "shelfstable").unwrap().unwrap();
        let (text, _) = answer(&rejected, None);
        assert!(
            text.contains("no repo named") && text.contains("say where its code lives"),
            "{text}"
        );
        // Asking again without a fix keeps the rejection; with one, it is filed afresh.
        let (still, filed) = file(dir.path(), "shelfstable", "app", None, at(2)).unwrap();
        assert!(!filed && still.unwrap().state == State::Rejected);
        let (again, filed) = file(
            dir.path(),
            "shelfstable",
            "app",
            Some("art; code in X:\\ferry\\repos\\shelfstable"),
            at(2),
        )
        .unwrap();
        assert!(filed && again.unwrap().state == State::Waiting);
    }

    #[test]
    fn an_undecided_request_is_escalated_at_its_deadline_and_again_after() {
        let dir = tempfile::tempdir().unwrap();
        file(dir.path(), "shelfstable", "app", Some("art"), at(0)).unwrap();
        assert!(sweep(dir.path(), at(DEADLINE_HOURS - 1)).is_empty());
        let first = sweep(dir.path(), at(DEADLINE_HOURS));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].escalations, 1);
        // Not again until the next deadline.
        assert!(sweep(dir.path(), at(DEADLINE_HOURS + 1)).is_empty());
        assert_eq!(sweep(dir.path(), at(2 * DEADLINE_HOURS))[0].escalations, 2);
        // A decided request is never escalated.
        decide(
            dir.path(),
            "shelfstable",
            true,
            None,
            None,
            "head",
            at(2 * DEADLINE_HOURS),
        )
        .unwrap();
        assert!(sweep(dir.path(), at(10 * DEADLINE_HOURS)).is_empty());
    }
}

#[cfg(test)]
mod seat_tests {
    use super::*;
    use ferryman_channel::AgentRoute;

    fn agent(name: &str, key: Option<&str>) -> AgentRoute {
        AgentRoute {
            name: name.into(),
            role: "worker".into(),
            capabilities: Vec::new(),
            public_key: key.map(str::to_owned),
            encryption_key: None,
        }
    }

    const KEY: &str = "ab00000000000000000000000000000000000000000000000000000000000001";

    #[test]
    fn the_seat_covers_keyed_roster_entries_minus_the_master_and_names_an_unkeyed_connector() {
        let roster = vec![
            agent("josh", Some(KEY)),
            agent("ichabod", Some(KEY)),
            agent("ash", None),
            agent("connector", Some(KEY)),
        ];
        let (ids, missing) = seat_identities(&roster, "josh", Some("connector"));
        let names: Vec<&str> = ids.iter().map(|(n, _, _)| n.as_str()).collect();
        assert_eq!(names, ["ichabod", "connector"]);
        assert_eq!(missing, None);

        let (_, missing) = seat_identities(&roster, "josh", Some("newcomer"));
        assert_eq!(missing.as_deref(), Some("newcomer"));
    }
}
