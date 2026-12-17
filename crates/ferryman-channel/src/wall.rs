//! Projects whose work must never mix with another's.
//!
//! Josh, 16 Dec (371): "some client work cannot have joint knowledge, we should avoid mixing
//! those agents". A walled project is worked by a process of its own, one order at a time
//! (`ferry agent lane`); the worker that serves everything else never opens its orders.
//!
//! A project is walled when its channel holds a [`WALLED`] file or an
//! [`ONLY_AGENTS`](crate::ONLY_AGENTS) file, or its checkout is under the root's `law` folder.
//! Any one is enough, so a missing file errs towards the wall wherever another sign remains.

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::{Order, ProjectRoute};

/// The marker file in a channel. It syncs, so it walls the project on every machine, also
/// where the checkout is not under `law`.
pub const WALLED: &str = "WALLED";

/// The folder under the ferry root that holds client projects.
const CLIENTS: &str = "law";

/// The client folder `path` is in: `X:\ferry\law\acme\repo` gives `acme`.
fn client_of(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    parts.windows(3).find_map(|three| {
        let client: String = three[2]
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        (three[0].to_ascii_lowercase().ends_with("ferry")
            && three[1].eq_ignore_ascii_case(CLIENTS)
            && !client.is_empty()
            && !client.starts_with('_'))
        .then_some(client)
    })
}

fn in_client_folder(path: &Path) -> bool {
    client_of(&path.to_string_lossy()).is_some()
}

/// Whether the channel folder itself says it is walled.
#[must_use]
pub fn walled_channel(channel: &Path) -> bool {
    channel.join(WALLED).exists() || channel.join(crate::ONLY_AGENTS).exists()
}

/// Whether this project's work is kept apart from every other project's.
#[must_use]
pub fn walled(route: &ProjectRoute) -> bool {
    walled_channel(&route.communications)
        || in_client_folder(&route.workspace)
        || in_client_folder(&route.attachment)
}

/// Put the marker in the channel of a project walled by where its checkout is, so the other
/// machines know too.
pub fn mark(route: &ProjectRoute) {
    let marker = route.communications.join(WALLED);
    if walled(route) && !marker.exists() {
        let _ = fs::write(
            marker,
            "Client work: its own process, never mixed with another project.\n",
        );
    }
}

/// Whether `agent` is kept for one or more closed channels, and this is not one of them: its
/// line in some channel's `ONLY_AGENTS` says `# only here`. The plain list says who may work
/// a channel; the note says the agent takes nothing elsewhere but what is given to it by name.
#[must_use]
pub fn kept_elsewhere(route: &ProjectRoute, agent: &str) -> bool {
    let wanted = crate::canonical_agent_name(agent);
    let Some(channels) = route
        .communications
        .parent()
        .and_then(|dir| fs::read_dir(dir).ok())
    else {
        return false;
    };
    channels.flatten().any(|channel| {
        channel.path() != route.communications
            && fs::read_to_string(channel.path().join(crate::ONLY_AGENTS)).is_ok_and(|text| {
                text.lines().any(|line| {
                    line.split_once('#').is_some_and(|(name, note)| {
                        crate::canonical_agent_name(name.trim()) == wanted
                            && note.to_lowercase().contains("only here")
                    })
                })
            })
    })
}

/// Why an open project's order is not started: it sends the agent into a client's folder.
#[must_use]
pub fn hold_reason(route: &ProjectRoute, order: &Order) -> Option<String> {
    if walled(route) {
        return None;
    }
    let task = order.payload.get("task").and_then(Value::as_str)?;
    task.split(|c: char| c.is_whitespace() || "`'\"()[]<>,;".contains(c))
        .find_map(client_of)
        .map(|_| {
            "it names a client's folder, and client work is only done in that client's own \
             project; issue it there"
                .to_string()
        })
}

/// What every agent is told about the wall, in front of its prompt.
#[must_use]
pub fn notice(route: &ProjectRoute) -> &'static str {
    if walled(route) {
        "CLIENT WALL: this is a walled project. Work only in its own folders. Use nothing from \
         any other project, and put nothing about this one anywhere else."
    } else {
        "CLIENT WALL: never open, search or copy from a client's project: anything under the \
         ferry root's `law` folder, or a channel or repository marked WALLED or ONLY_AGENTS."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_names_the_client_folder_it_is_in() {
        assert_eq!(
            client_of(r"X:\ferry\law\acme\repo").as_deref(),
            Some("acme")
        );
        assert_eq!(client_of("/mnt/x/ferry/law/acme").as_deref(), Some("acme"));
        assert_eq!(client_of(r"X:\ferry\law\_shared\a.md"), None);
        assert_eq!(client_of(r"X:\ferry\creative\law\x"), None);
        assert_eq!(client_of(r"X:\ferry\law"), None);
    }
}
