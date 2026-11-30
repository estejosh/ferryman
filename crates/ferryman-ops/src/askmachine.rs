//! A read-only question one machine's agent asks another's worker through the channel.
//!
//! The asker signs a message whose `payload_reference` is [`ASK`] and whose payload is
//! `{"q": "where twerp"}`. The addressed worker answers it in its ordinary poll, with no
//! model, as a signed message of kind [`ANSWER`] carrying `{"re": <ask id>, "text": ...}`.
//!
//! Three questions exist and no others: `where <name>`, `repo <name>`, `doing`. Each only
//! reads. An answer never holds a secret: the forge token is named by an environment
//! variable in the operator's config and used, never echoed, and every line of an answer
//! passes the caller's secret check (the MCP server's own guard) before it leaves. Nothing here names a machine, a
//! path, a provider or a person; all of that comes from the root's `ferry.toml` and the
//! channel.

use crate::{Progress, agent::AgentConfig, rootconfig::RootConfig};
use anyhow::{Result, bail};
use chrono::Utc;
use ferryman_channel::{
    Acknowledgement, AgentIdentity, Message, ProjectRoute, SignatureCheck, TaskState, ferry::Root,
};
use serde_json::{Value, json};
use std::time::Duration;

/// `payload_reference` of a question.
pub const ASK: &str = "application/vnd.ferryman.ask+json";
/// `payload_reference` of an answer.
pub const ANSWER: &str = "application/vnd.ferryman.answer+json";

const MAX_ANSWER: usize = 1500;
const MAX_HITS: usize = 10;
const MAX_DEPTH: usize = 3;
// ponytail: a plain bounded walk; an index would find more but a question must stay cheap.
const MAX_VISITED: usize = 5000;
const SKIP: [&str; 3] = [".git", "node_modules", "target"];

#[derive(Debug, PartialEq, Eq)]
pub enum Question {
    Where(String),
    Repo(String),
    Doing,
}

/// Parse a question. Anything that is not exactly one of the three is refused, which is
/// what keeps this read-only.
///
/// # Errors
/// An unknown verb, a missing or unsafe name, or extra words.
pub fn parse(text: &str) -> Result<Question> {
    let mut words = text.split_whitespace();
    let verb = words.next().unwrap_or_default().to_ascii_lowercase();
    let arg = words.next();
    if words.next().is_some() {
        bail!("too many words; the questions are: where <name>, repo <name>, doing");
    }
    let name = |arg: Option<&str>| -> Result<String> {
        match arg {
            Some(n) if n.len() <= 64 && ferryman_channel::is_safe_component(n) => Ok(n.to_owned()),
            _ => bail!("'{verb}' needs one name (letters, digits, '.', '-', '_')"),
        }
    };
    match verb.as_str() {
        "where" => Ok(Question::Where(name(arg)?)),
        "repo" => Ok(Question::Repo(name(arg)?)),
        "doing" if arg.is_none() => Ok(Question::Doing),
        _ => bail!("the questions are: where <name>, repo <name>, doing"),
    }
}

/// Ferryman's own map of `name`, then a bounded search of the root for a folder called it.
#[must_use]
pub fn where_is(root: &Root, name: &str) -> String {
    let mut lines = Vec::new();
    for entry in root.read().projects {
        let id = entry.project_id.as_str();
        if id.eq_ignore_ascii_case(name)
            || id
                .strip_suffix("-ferryman")
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        {
            let repo = entry
                .repo
                .as_ref()
                .map_or("(none here)".into(), |p| p.display().to_string());
            lines.push(format!(
                "project {id}: repo {repo}, channel {}",
                entry.channel.display()
            ));
        }
    }
    let mut queue = vec![(root.path.clone(), 0usize)];
    let (mut seen, mut hits) = (0, Vec::new());
    while let Some((dir, depth)) = queue.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_VISITED || hits.len() >= MAX_HITS {
                queue.clear();
                break;
            }
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if file_name.eq_ignore_ascii_case(name) && (kind.is_dir() || kind.is_symlink()) {
                hits.push(entry.path().display().to_string());
            }
            if kind.is_dir() && depth < MAX_DEPTH && !SKIP.contains(&file_name.as_str()) {
                queue.push((entry.path(), depth + 1));
            }
        }
    }
    lines.extend(hits.into_iter().map(|p| format!("found {p}")));
    if lines.is_empty() {
        format!(
            "'{name}' is not in the map and no folder of that name is within {MAX_DEPTH} levels of the root"
        )
    } else {
        lines.join("\n")
    }
}

/// Whether `name` exists on the forge the operator configured, asked with the token the
/// config names.
pub async fn repo_exists(config: &RootConfig, name: &str) -> String {
    let (Some(api), Some(owner), Some(var)) = (
        &config.forge_api,
        &config.forge_owner,
        &config.forge_token_env,
    ) else {
        return "this machine has no [forge] api_url, owner and token_env in its ferry.toml".into();
    };
    let Ok(token) = std::env::var(var) else {
        return format!("the read token variable {var} is not set here");
    };
    let url = format!("{}/repos/{owner}/{name}", api.trim_end_matches('/'));
    let sent = reqwest::Client::new()
        .get(&url)
        .bearer_auth(token)
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    match sent {
        Err(error) => format!("the forge could not be reached: {}", error.without_url()),
        Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => {
            format!("{owner}/{name}: not found")
        }
        Ok(r) if r.status().is_success() => {
            let body: Value = r.json().await.unwrap_or_default();
            format!(
                "{owner}/{name}: exists, default branch {}, updated {}",
                body["default_branch"].as_str().unwrap_or("?"),
                body["updated_at"].as_str().unwrap_or("?")
            )
        }
        Ok(r) => format!(
            "the forge answered {} (the read token may be refused)",
            r.status()
        ),
    }
}

/// What this worker holds, its last 20 log lines, and its engines.
#[must_use]
pub fn doing(route: &ProjectRoute, config: &AgentConfig) -> String {
    let mut out = vec![format!("worker {} on {}", config.agent, route.project_id)];
    if let Some(why) = crate::governor::paused() {
        out.push(format!("paused: {why}"));
    }
    let held: Vec<String> = ferryman_channel::list_tasks(route)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| {
            matches!(t.state(),
                TaskState::Claimed { by } | TaskState::Stale { by, .. }
                    if by.eq_ignore_ascii_case(&config.agent))
        })
        .map(|t| t.order.id)
        .collect();
    out.push(format!(
        "holding: {}",
        if held.is_empty() {
            "nothing".into()
        } else {
            held.join(", ")
        }
    ));
    let ledger = crate::engines::Ledger::load(&config.agent);
    let specs = crate::engines::effective_specs(&config.engines, &ledger);
    let engines: Vec<String> = crate::engines::reports(&specs, &ledger, Utc::now())
        .into_iter()
        .map(|e| format!("{} {}", e.name, e.state))
        .collect();
    out.push(format!("engines: {}", engines.join(", ")));
    out.push("log:".into());
    out.extend(
        crate::runlog::tail(20)
            .into_iter()
            .map(|l| format!("  {l}")),
    );
    out.join("\n")
}

async fn answer(
    question: &Question,
    root: Option<&Root>,
    route: &ProjectRoute,
    config: &AgentConfig,
) -> String {
    let no_root = "this machine has no Ferryman root".to_owned();
    match question {
        Question::Where(name) => root.map_or(no_root, |r| where_is(r, name)),
        Question::Repo(name) => match root {
            Some(r) => repo_exists(&RootConfig::load(r), name).await,
            None => no_root,
        },
        Question::Doing => doing(route, config),
    }
}

/// Withhold any line the caller's secret check flags, and cap the length.
#[must_use]
pub fn clean(text: &str, looks_secret: &dyn Fn(&str) -> bool) -> String {
    let joined = text
        .lines()
        .map(|line| {
            if looks_secret(line) {
                "[line withheld: looks like a secret]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if joined.chars().count() > MAX_ANSWER {
        let head: String = joined.chars().take(MAX_ANSWER - 1).collect();
        format!("{head}…")
    } else {
        joined
    }
}

/// Answer every unanswered question addressed to this worker, delivering each answer with
/// `send` (the caller knows which transport carries the channel). Returns how many.
pub async fn serve(
    route: &ProjectRoute,
    config: &AgentConfig,
    identity: &AgentIdentity,
    root: Option<&Root>,
    send: &dyn Fn(&Message) -> Result<()>,
    looks_secret: &dyn Fn(&str) -> bool,
    report: &dyn Progress,
) -> usize {
    let Ok(messages) = ferryman_channel::list_messages(route) else {
        return 0;
    };
    let mut answered = 0;
    for m in messages.into_iter().filter(|m| {
        m.payload_reference == ASK
            && m.recipient.eq_ignore_ascii_case(&config.agent)
            && !ferryman_channel::is_acknowledged(route, &m.id)
    }) {
        // Only a signed member of this channel is answered; the rest is dropped quietly.
        let text = if ferryman_channel::verify_message(&m, &route.agents) == SignatureCheck::Valid {
            match parse(m.payload["q"].as_str().unwrap_or_default()) {
                Ok(q) => clean(&answer(&q, root, route, config).await, looks_secret),
                Err(e) => format!("refused: {e}"),
            }
        } else {
            String::new()
        };
        if !text.is_empty() {
            let mut reply = Message::new(
                route.project_id.clone(),
                config.agent.clone(),
                m.sender.clone(),
                ANSWER,
                json!({ "re": m.id, "text": text }),
                false,
                None,
            );
            identity.sign(&mut reply);
            if let Err(error) = send(&reply) {
                report.warn(&format!("could not answer {}: {error:#}", m.id));
                continue;
            }
            answered += 1;
        }
        let _ = ferryman_channel::record_acknowledgement(
            route,
            &Acknowledgement {
                message_id: m.id.clone(),
                project_id: route.project_id.clone(),
                recipient: m.recipient.clone(),
                processed_at: Utc::now(),
                idempotency_key: m.idempotency_key.clone(),
            },
        );
        report.info(&format!("answered a question from {}", m.sender));
    }
    answered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_three_read_only_questions_parse() {
        assert_eq!(
            parse("where twerp").unwrap(),
            Question::Where("twerp".into())
        );
        assert_eq!(parse("REPO twerp").unwrap(), Question::Repo("twerp".into()));
        assert_eq!(parse("doing").unwrap(), Question::Doing);
        for bad in [
            "rm -rf x",
            "where ../x",
            "where a b",
            "doing now",
            "where",
            "",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn where_finds_a_folder_by_name_under_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::create(&dir.path().join("ferry")).unwrap();
        std::fs::create_dir_all(root.path.join("repos").join("twerp")).unwrap();
        let said = where_is(&root, "twerp");
        assert!(said.contains("found") && said.contains("twerp"), "{said}");
        assert!(where_is(&root, "nope").contains("not in the map"));
    }

    #[test]
    fn clean_withholds_secret_lines_and_caps_length() {
        let looks_secret = |line: &str| line.contains("ghp_");
        let said = clean("ok line\ntoken ghp_abc123\nlast", &looks_secret);
        assert_eq!(said, "ok line\n[line withheld: looks like a secret]\nlast");
        assert!(!said.contains("ghp_"));
        let long = "x".repeat(MAX_ANSWER * 2);
        let capped = clean(&long, &|_| false);
        assert_eq!(capped.chars().count(), MAX_ANSWER);
        assert!(capped.ends_with('…'));
    }
}
