//! Wishes: "this should be built into <project>", saved where the head can see it.
//!
//! Every inbound path the comms layer carries (`ferry channel send`, MCP `ferry_talk` and
//! answers to `ferry_ask_human`, the Telegram bridge, the mail lane, dashboard chat,
//! `ferry wish`) hands what a person said to [`capture`]. That is the one place that
//! decides whether it was a request to build something, so no agent has to remember to
//! file an order. See `docs/WISHES.md`.
//!
//! A match becomes a signed draft order tagged [`TAG`]. It is held back from workers by a
//! dependency that never completes ([`HOLD`]); the head resolves it with [`resolve`], either
//! promoting it to a real order or declining it with a reason the person sees.

use std::{fs, path::PathBuf};

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{AgentIdentity, Order, ProjectRoute};

/// The tag a wish carries in `payload.tags`.
pub const TAG: &str = "wish";
/// A draft depends on this, which no order ever has, so a worker is never offered it.
pub const HOLD: &str = "wish-undecided";

/// What counts as a wish. Read from `wishes.toml` in the channel; every field is optional.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    /// Firm phrases. `<project>` stands for the project's name: a message that matches one
    /// and names a project we serve is a wish, no questions asked.
    pub phrases: Vec<String>,
    /// Soft phrases: probably a wish, not certainly. A judge decides, or the person is asked.
    pub hints: Vec<String>,
    /// The explicit form: `/wish [<project>] <text>`.
    pub command: String,
    /// Words that answer a question yes or no.
    pub yes: Vec<String>,
    pub no: Vec<String>,
    /// People allowed to file wishes besides the project's master and its operators.
    pub operators: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        let list = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect();
        Self {
            phrases: list(&[
                "build this into <project>",
                "should be built into <project>",
                "this should be in <project>",
            ]),
            hints: list(&["should be built in", "we should build", "would be nice if"]),
            command: "/wish".into(),
            yes: list(&["yes", "y", "yep", "file it", "do it"]),
            no: list(&["no", "n", "nope", "don't", "dont"]),
            operators: Vec::new(),
        }
    }
}

impl Config {
    /// `wishes.toml` in the channel, or the defaults when there is none or it does not parse.
    #[must_use]
    pub fn load(route: &ProjectRoute) -> Self {
        fs::read_to_string(route.communications.join("wishes.toml"))
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }
}

/// Something a person said, and where.
pub struct Inbound<'a> {
    /// The path it came in on: `channel`, `mcp`, `telegram`, `mail`, `dashboard`, `cli`, `answer`.
    pub via: &'a str,
    pub who: &'a str,
    pub text: &'a str,
    /// The conversation it belongs to, so a question is asked and answered in one place.
    pub thread: &'a str,
    /// The path already proved `who` is an operator (the Telegram approver's id, say).
    pub verified_operator: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Not a wish. Nothing was filed and nothing needs saying.
    NoMatch,
    Filed {
        id: String,
        project: String,
    },
    /// Unsure: say this in the same thread. Nothing is filed until the person answers.
    Ask(String),
    /// A "no" to our question: nothing filed, and the person is told so.
    NotFiled,
    Refused(String),
}

impl Outcome {
    /// What to say back in the thread, if anything.
    #[must_use]
    pub fn reply(&self) -> Option<String> {
        match self {
            Self::NoMatch => None,
            Self::Filed { id, project } => Some(format!(
                "Saved as a wish for {project}: order {id}. The head will turn it into work or tell you why not."
            )),
            Self::Ask(text) | Self::Refused(text) => Some(text.clone()),
            Self::NotFiled => Some("Okay, not filed.".into()),
        }
    }

    #[must_use]
    pub fn filed(&self) -> bool {
        matches!(self, Self::Filed { .. })
    }
}

enum Found<'a> {
    Firm(&'a ProjectRoute, String),
    Soft,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    quote: String,
    thread: String,
    via: String,
    at: DateTime<Utc>,
}

fn pending_path(route: &ProjectRoute, who: &str) -> PathBuf {
    let safe: String = who
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    route
        .communications
        .join("wishes-asked")
        .join(format!("{}.json", safe.to_ascii_lowercase()))
}

fn norm(text: &str) -> String {
    text.trim()
        .trim_end_matches(['.', '!'])
        .to_ascii_lowercase()
}

fn project_word(text: &str) -> String {
    text.trim_start()
        .chars()
        .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        .collect()
}

fn serves<'a>(routes: &'a [ProjectRoute], name: &str) -> Option<&'a ProjectRoute> {
    routes
        .iter()
        .find(|r| !name.is_empty() && r.project_id.eq_ignore_ascii_case(name))
}

fn detect<'a>(cfg: &Config, routes: &'a [ProjectRoute], text: &str) -> Option<Found<'a>> {
    let trimmed = text.trim();
    if let Some(rest) = trimmed
        .strip_prefix(cfg.command.as_str())
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        let rest = rest.trim();
        return Some(match serves(routes, &project_word(rest)) {
            Some(route) => Found::Firm(route, rest.to_string()),
            None => Found::Firm(&routes[0], rest.to_string()),
        });
    }
    let lower = trimmed.to_ascii_lowercase();
    for phrase in &cfg.phrases {
        let phrase = phrase.to_ascii_lowercase();
        let Some((pre, post)) = phrase.split_once("<project>") else {
            continue;
        };
        // Every position the phrase's prefix occurs at (an empty prefix matches each char
        // boundary), so a phrase that starts with <project> cannot loop forever.
        for (at, _) in lower.match_indices(pre) {
            let start = at + pre.len();
            let word = project_word(&lower[start..]);
            let after = lower[start + word.len()..].trim_start();
            if let Some(route) = serves(routes, &word)
                && after.starts_with(post.trim())
            {
                return Some(Found::Firm(route, trimmed.to_string()));
            }
        }
    }
    cfg.hints
        .iter()
        .any(|hint| lower.contains(&hint.to_ascii_lowercase()))
        .then_some(Found::Soft)
}

fn is_operator(route: &ProjectRoute, cfg: &Config, inbound: &Inbound) -> bool {
    inbound.verified_operator
        || crate::people(route).contains(&inbound.who.to_ascii_lowercase())
        || cfg
            .operators
            .iter()
            .any(|name| name.eq_ignore_ascii_case(inbound.who))
}

/// A cheap judge for soft matches: `Some(true)` file, `Some(false)` drop, `None` unsure.
pub type Judge = dyn Fn(&str) -> Option<bool>;

/// Decide what a person's words mean and, if they are a wish, file it.
///
/// `routes[0]` is the project the message was sent in; the others are projects a wish may
/// name. `judge` may settle a soft match: `Some(true)` files it, `Some(false)` drops it,
/// `None` asks the person. It never files silently and never drops a match silently.
pub fn capture(
    routes: &[ProjectRoute],
    signer: Option<&AgentIdentity>,
    inbound: &Inbound,
    judge: Option<&Judge>,
) -> Result<Outcome> {
    let Some(home) = routes.first() else {
        return Ok(Outcome::NoMatch);
    };
    let cfg = Config::load(home);
    let text = inbound.text.trim();

    // An answer to a question we asked this person in this thread.
    let asked = pending_path(home, inbound.who);
    if let Some(pending) = fs::read(&asked)
        .ok()
        .and_then(|b| serde_json::from_slice::<Pending>(&b).ok())
        .filter(|p| p.thread == inbound.thread)
    {
        let answer = norm(text);
        let said = |words: &[String]| words.iter().any(|w| norm(w) == answer);
        if said(&cfg.yes) || said(&cfg.no) {
            let _ = fs::remove_file(&asked);
            if said(&cfg.no) {
                return Ok(Outcome::NotFiled);
            }
            return file(
                home,
                signer,
                inbound.who,
                &pending.via,
                &pending.thread,
                &pending.quote,
            );
        }
    }

    let Some(found) = detect(&cfg, routes, text) else {
        return Ok(Outcome::NoMatch);
    };
    let target = match &found {
        Found::Firm(route, _) => route,
        Found::Soft => home,
    };
    if !is_operator(target, &cfg, inbound) {
        return Ok(Outcome::Refused(format!(
            "{} is not an operator of {}, so this was not filed as a wish.",
            inbound.who, target.project_id
        )));
    }
    match found {
        Found::Firm(route, body) => {
            if body.is_empty() {
                return Ok(Outcome::Refused(format!(
                    "Say what to build: {} [project] <what you want>",
                    cfg.command
                )));
            }
            file(
                route,
                signer,
                inbound.who,
                inbound.via,
                inbound.thread,
                text,
            )
        }
        Found::Soft => match judge.and_then(|j| j(text)) {
            Some(true) => file(home, signer, inbound.who, inbound.via, inbound.thread, text),
            // The judge read it as chatter: say so, so the person is never dropped silently.
            Some(false) => Ok(Outcome::NotFiled),
            None => {
                let pending = Pending {
                    quote: text.to_string(),
                    thread: inbound.thread.to_string(),
                    via: inbound.via.to_string(),
                    at: Utc::now(),
                };
                crate::write_task_file(&asked, &pending)?;
                Ok(Outcome::Ask(format!(
                    "Is that something to build into {}? Reply yes and I will file it as a wish, or no to leave it.",
                    home.project_id
                )))
            }
        },
    }
}

/// [`capture`] for one project, as a reply: what to say back in the thread, if anything.
///
/// Best effort by design: a failure here must never lose the message itself, so an error
/// is logged and the caller carries on.
#[must_use]
pub fn reply_for(
    route: &ProjectRoute,
    signer: Option<&AgentIdentity>,
    inbound: &Inbound,
) -> Option<String> {
    match capture(std::slice::from_ref(route), signer, inbound, None) {
        Ok(outcome) => outcome.reply(),
        Err(error) => {
            eprintln!("wish: could not capture ({}): {error:#}", inbound.via);
            None
        }
    }
}

fn file(
    route: &ProjectRoute,
    signer: Option<&AgentIdentity>,
    who: &str,
    via: &str,
    thread: &str,
    quote: &str,
) -> Result<Outcome> {
    let id = format!("wish-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let at = Utc::now();
    let mut order = Order {
        id: id.clone(),
        project_id: route.project_id.clone(),
        issued_by: signer.map_or_else(|| who.to_string(), |s| s.name().to_string()),
        assigned_to: None,
        created_at: at,
        payload: json!({
            "tags": [TAG],
            "task": format!("Wish from {who}: {quote}"),
            "wish": { "quote": quote, "who": who, "via": via, "thread": thread,
                      "at": at.to_rfc3339(), "project": route.project_id },
        }),
        requires_review: false,
        requires_approval: false,
        depends_on: vec![HOLD.into()],
        signed_by: None,
        signature: None,
        result_contract: None,
        interface: None,
        touches: Vec::new(),
        needs: None,
        allow_overlap: false,
        priority: None,
    };
    if let Some(identity) = signer {
        identity.sign_order(&mut order);
    }
    crate::issue_order(route, &order)?;
    if let Some(identity) = signer {
        let _ = crate::ledger::append_ledger_entry(
            route,
            identity,
            "order",
            identity.name(),
            &format!("filed wish {id} from {who} via {via}"),
            Some(&id),
        );
    }
    Ok(Outcome::Filed {
        id,
        project: route.project_id.clone(),
    })
}

/// A wish the head has not yet decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wish {
    pub id: String,
    pub who: String,
    pub quote: String,
    pub via: String,
    pub at: DateTime<Utc>,
}

fn resolved_path(route: &ProjectRoute, id: &str) -> PathBuf {
    crate::task_dir(route, id).join("wish.resolved.json")
}

fn wish_of(order: &Order) -> Option<Wish> {
    let tagged = order.payload["tags"]
        .as_array()?
        .iter()
        .any(|t| t.as_str() == Some(TAG));
    let w = order.payload.get("wish")?;
    let text = |key: &str| w[key].as_str().unwrap_or_default().to_string();
    tagged.then(|| Wish {
        id: order.id.clone(),
        who: text("who"),
        quote: text("quote"),
        via: text("via"),
        at: order.created_at,
    })
}

/// Wishes nobody has decided yet, oldest first.
#[must_use]
pub fn pending(route: &ProjectRoute) -> Vec<Wish> {
    crate::list_tasks(route)
        .unwrap_or_default()
        .iter()
        .filter_map(|task| wish_of(&task.order))
        .filter(|wish| !resolved_path(route, &wish.id).exists())
        .collect()
}

/// What the head decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Turned into this real order.
    Promoted(String),
    /// Not doing it, and why.
    Declined(String),
}

#[derive(Serialize)]
struct Resolution<'a> {
    wish_id: &'a str,
    by: &'a str,
    at: DateTime<Utc>,
    decision: &'a str,
    detail: &'a str,
    signature: String,
}

/// Record the head's decision, and tell the person who asked. A decline needs a reason.
pub fn resolve(
    route: &ProjectRoute,
    wish_id: &str,
    decision: &Decision,
    by: &AgentIdentity,
) -> Result<()> {
    let Some(wish) = pending(route).into_iter().find(|w| w.id == wish_id) else {
        bail!("no undecided wish {wish_id} in {}", route.project_id);
    };
    let (kind, detail) = match decision {
        Decision::Promoted(order) if !order.trim().is_empty() => ("promoted", order.as_str()),
        Decision::Declined(reason) if !reason.trim().is_empty() => ("declined", reason.as_str()),
        _ => bail!("a decision needs an order id (promote) or a reason (decline)"),
    };
    let at = Utc::now();
    let signature = by.sign_bytes(
        format!(
            "ferryman-wish-v1\n{wish_id}\n{kind}\n{detail}\n{}",
            at.to_rfc3339()
        )
        .as_bytes(),
    );
    crate::write_task_file(
        &resolved_path(route, wish_id),
        &Resolution {
            wish_id,
            by: by.name(),
            at,
            decision: kind,
            detail,
            signature,
        },
    )?;
    // Best effort: the person may not be on this channel's roster.
    let text = match decision {
        Decision::Promoted(order) => format!("Your wish {wish_id} became order {order}."),
        Decision::Declined(reason) => format!("Your wish {wish_id} was declined: {reason}"),
    };
    let mut message = crate::Message::new(
        route.project_id.clone(),
        by.name().to_string(),
        wish.who,
        "text/plain",
        json!({ "text": text }),
        false,
        None,
    );
    by.sign(&mut message);
    let _ = crate::system_delivery_engine().send(route, &message);
    Ok(())
}

/// Say a reply back to the person in their own thread, as the project. Best effort: the
/// wish is already filed or refused, so a failed delivery loses nothing.
pub fn say_back(route: &ProjectRoute, signer: &AgentIdentity, to: &str, reply: &str) {
    let mut note = crate::Message::new(
        route.project_id.clone(),
        signer.name().to_string(),
        to.to_string(),
        "text/plain",
        json!({ "text": reply }),
        false,
        None,
    );
    signer.sign(&mut note);
    let _ = crate::system_delivery_engine().send(route, &note);
}

/// The first line of a wish, for a list.
#[must_use]
pub fn summary(wish: &Wish) -> Value {
    json!({ "id": wish.id, "who": wish.who, "said": wish.quote, "via": wish.via })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentRoute;

    struct Fleet {
        _dir: tempfile::TempDir,
        route: ProjectRoute,
        alice: AgentIdentity,
    }

    fn fleet() -> Fleet {
        let dir = tempfile::tempdir().unwrap();
        crate::licensing::use_machine_state_dir_per_thread(dir.path().join("state"));
        let channel = dir.path().join("comms").join("proj-ferryman");
        fs::create_dir_all(&channel).unwrap();
        let alice = AgentIdentity::from_seed("alice", [7u8; 32]);
        let mut route = ProjectRoute {
            project_id: "proj".into(),
            workspace: dir.path().join("proj"),
            attachment: dir.path().join("attachment"),
            communications: channel,
            shared_remote: "proj-ferryman".into(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        for (name, seed) in [("alice", 7u8), ("bob", 8u8)] {
            let id = AgentIdentity::from_seed(name, [seed; 32]);
            let agent = AgentRoute {
                name: name.into(),
                role: "worker".into(),
                capabilities: Vec::new(),
                public_key: Some(id.public_key_hex()),
                encryption_key: None,
            };
            crate::register_agent(&route, &agent).unwrap();
            route.agents.push(agent);
        }
        crate::master::initialize_master(&route, &alice, "alice").unwrap();
        Fleet {
            _dir: dir,
            route,
            alice,
        }
    }

    fn say(f: &Fleet, via: &str, who: &str, text: &str) -> Outcome {
        let inbound = Inbound {
            via,
            who,
            text,
            thread: "t1",
            verified_operator: false,
        };
        capture(
            std::slice::from_ref(&f.route),
            Some(&f.alice),
            &inbound,
            None,
        )
        .unwrap()
    }

    #[test]
    fn build_this_into_a_project_files_a_signed_draft_order() {
        let f = fleet();
        for via in ["cli", "charon"] {
            let text = format!("Build this into proj: dark mode ({via})");
            let Outcome::Filed { id, project } = say(&f, via, "alice", &text) else {
                panic!("{via} did not file");
            };
            assert_eq!(project, "proj");
            let task = crate::read_task(&f.route, &id).unwrap();
            assert_eq!(task.order.payload["wish"]["quote"], text, "verbatim");
            assert_eq!(task.order.payload["wish"]["who"], "alice");
            assert_eq!(task.order.payload["wish"]["via"], via);
            assert_eq!(task.order.payload["wish"]["thread"], "t1");
            assert!(task.order.signature.is_some());
            assert!(!crate::dependencies_satisfied(&f.route, &task.order).unwrap());
        }
        assert_eq!(pending(&f.route).len(), 2);
    }

    #[test]
    fn the_reply_carries_the_order_id() {
        let f = fleet();
        let out = say(&f, "channel", "alice", "this should be in proj");
        let Outcome::Filed { id, .. } = &out else {
            panic!("{out:?}")
        };
        assert!(out.reply().unwrap().contains(id));
    }

    #[test]
    fn an_explicit_wish_command_files_and_may_name_the_project() {
        let f = fleet();
        assert!(say(&f, "channel", "alice", "/wish proj a faster build").filed());
        assert!(say(&f, "channel", "alice", "/wish something with no project").filed());
        assert!(matches!(
            say(&f, "channel", "alice", "/wish"),
            Outcome::Refused(_)
        ));
    }

    #[test]
    fn a_message_that_is_no_wish_files_nothing() {
        let f = fleet();
        assert_eq!(
            say(&f, "channel", "alice", "lunch at noon?"),
            Outcome::NoMatch
        );
        // A phrase naming a project we do not serve is somebody else's sentence.
        assert_eq!(
            say(&f, "channel", "alice", "this should be in the garage"),
            Outcome::NoMatch
        );
        assert!(pending(&f.route).is_empty());
    }

    #[test]
    fn an_ambiguous_message_asks_once_then_files_on_yes_or_drops_on_no() {
        let f = fleet();
        let out = say(&f, "channel", "alice", "we should build a retry button");
        assert!(matches!(out, Outcome::Ask(_)), "{out:?}");
        assert!(pending(&f.route).is_empty(), "nothing filed yet");
        assert!(say(&f, "channel", "alice", "yes").filed());
        assert_eq!(pending(&f.route).len(), 1);
        assert_eq!(
            pending(&f.route)[0].quote,
            "we should build a retry button",
            "the question's words are quoted, not the yes"
        );
        say(&f, "channel", "alice", "would be nice if it was blue");
        assert_eq!(say(&f, "channel", "alice", "no"), Outcome::NotFiled);
        assert_eq!(pending(&f.route).len(), 1);
        // The judge settles it without asking.
        let inbound = Inbound {
            via: "channel",
            who: "alice",
            text: "would be nice if x",
            thread: "t2",
            verified_operator: false,
        };
        let yes = |_: &str| Some(true);
        let out = capture(
            std::slice::from_ref(&f.route),
            Some(&f.alice),
            &inbound,
            Some(&yes),
        )
        .unwrap();
        assert!(out.filed());
        // A judge that reads it as chatter still says so; nothing is dropped silently.
        let no = |_: &str| Some(false);
        let out = capture(
            std::slice::from_ref(&f.route),
            Some(&f.alice),
            &Inbound {
                via: "channel",
                who: "alice",
                text: "would be nice if x",
                thread: "t3",
                verified_operator: false,
            },
            Some(&no),
        )
        .unwrap();
        assert_eq!(out, Outcome::NotFiled);
    }

    #[test]
    fn a_wish_from_a_non_operator_is_refused() {
        let f = fleet();
        let out = say(&f, "channel", "bob", "build this into proj");
        assert!(matches!(out, Outcome::Refused(_)), "{out:?}");
        assert_eq!(say(&f, "channel", "bob", "hello"), Outcome::NoMatch);
        assert!(pending(&f.route).is_empty());
    }

    #[test]
    fn phrases_and_operators_come_from_config() {
        let f = fleet();
        fs::write(
            f.route.communications.join("wishes.toml"),
            "phrases = [\"please add to <project>\"]\noperators = [\"bob\"]\n",
        )
        .unwrap();
        assert!(say(&f, "channel", "bob", "Please add to proj a login page").filed());
        assert_eq!(
            say(&f, "channel", "bob", "build this into proj"),
            Outcome::NoMatch
        );
    }

    #[test]
    fn a_phrase_that_starts_with_the_project_name_matches_and_terminates() {
        let f = fleet();
        fs::write(
            f.route.communications.join("wishes.toml"),
            "phrases = [\"<project> should be built\"]\n",
        )
        .unwrap();
        assert!(say(&f, "channel", "alice", "proj should be built soon").filed());
        assert_eq!(
            say(&f, "channel", "alice", "lunch should be built"),
            Outcome::NoMatch
        );
    }

    #[test]
    fn the_head_promotes_or_declines_and_the_wish_leaves_the_queue() {
        let f = fleet();
        let Outcome::Filed { id: a, .. } = say(&f, "channel", "alice", "build this into proj")
        else {
            panic!()
        };
        let Outcome::Filed { id: b, .. } = say(&f, "channel", "alice", "this should be in proj")
        else {
            panic!()
        };
        assert!(resolve(&f.route, &a, &Decision::Declined(" ".into()), &f.alice).is_err());
        resolve(
            &f.route,
            &a,
            &Decision::Declined("out of scope".into()),
            &f.alice,
        )
        .unwrap();
        resolve(
            &f.route,
            &b,
            &Decision::Promoted("order-9".into()),
            &f.alice,
        )
        .unwrap();
        assert!(pending(&f.route).is_empty());
        assert!(resolve(&f.route, &a, &Decision::Declined("again".into()), &f.alice).is_err());
    }
}
