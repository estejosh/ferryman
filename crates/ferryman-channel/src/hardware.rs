//! Hardware actions are tier 2 (q190, SYSTEMDIRECTIVES v26).
//!
//! On 3 Dec a worker re-ran a finished Heltec flash order and switched USB ports off with
//! root rights; both boards dropped off. An order that flashes a board, switches power or
//! runs as root is therefore never started on an agent's word alone: the worker holds it
//! and puts it to the master as one tap on "Needs your approval", with a dry-run line that
//! says what would run, where, and which words made it hardware. Approve and it runs;
//! any other answer and it stays held.
//!
//! The master's own orders are not held: issuing one is the approval.

use anyhow::Result;

use crate::{AgentIdentity, Order, ProjectRoute, questions};

/// Words that, as whole words, make an order hardware.
const WORDS: &[&str] = &[
    "flashing", "reflash", "esptool", "avrdude", "picotool", "uhubctl", "sudo", "pkexec", "tuya",
    "heltec",
];

/// Phrases that do.
// ponytail: a keyword list, not a classifier. A miss is a hardware order that runs without
// a tap; add the word here when one turns up.
const PHRASES: &[&str] = &[
    "flash the ",
    "flash firmware",
    "firmware flash",
    "dfu-util",
    "usb power",
    "usb port",
    "power cycle",
    "power-cycle",
    "smart plug",
    "as root",
    "with root",
    "root rights",
    "dd if=",
    "/dev/tty",
    "/dev/sd",
];

/// What the order says, lowercased: its title and task, or the whole payload.
fn text(order: &Order) -> String {
    let parts: Vec<&str> = ["title", "task"]
        .iter()
        .filter_map(|key| order.payload.get(*key).and_then(|v| v.as_str()))
        .collect();
    if parts.is_empty() {
        order.payload.to_string().to_lowercase()
    } else {
        parts.join("\n").to_lowercase()
    }
}

/// The words and phrases that make `order` a hardware action, empty when it is not one.
#[must_use]
pub fn matched(order: &Order) -> Vec<&'static str> {
    let text = text(order);
    // Josh, 12 Dec: "merge Forgejo PR 218" reached him as a hardware card because the PR's
    // description quoted `sudo steward-ctl`. Merging or reviewing a pull request runs nothing
    // on a machine; the hardware it describes gets its own order when it is done.
    let first = text.lines().next().unwrap_or("");
    if first.contains("merge") && (first.contains(" pr ") || first.contains("pull request")) {
        return Vec::new();
    }
    let tokens: std::collections::HashSet<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    WORDS
        .iter()
        .filter(|word| tokens.contains(**word))
        .chain(PHRASES.iter().filter(|phrase| text.contains(**phrase)))
        .copied()
        .collect()
}

/// The question id of an order's tap.
#[must_use]
pub fn question_id(order_id: &str) -> String {
    format!("hw-{order_id}")
}

/// Whether `order` needs the master's tap before it runs: a hardware action not issued by
/// the master.
fn needs_tap(route: &ProjectRoute, order: &Order) -> bool {
    let issued_by_master = crate::master::read_master(route)
        .ok()
        .flatten()
        .is_some_and(|m| m.master.eq_ignore_ascii_case(&order.issued_by));
    !issued_by_master && !matched(order).is_empty()
}

/// The dry-run line: what would run, where, and why it is hardware.
#[must_use]
pub fn dry_run(order: &Order) -> String {
    format!(
        "Dry run: order {} would run on {} and touch hardware ({}). Nothing runs until you approve.",
        order.id,
        order
            .assigned_to
            .as_deref()
            .unwrap_or("whichever worker claims it"),
        matched(order).join(", ")
    )
}

/// Why a worker must not start `order` yet, when it must not: a hardware action the master
/// has not approved. Reads only; [`ask`] files the tap.
#[must_use]
pub fn hold_reason(route: &ProjectRoute, order: &Order) -> Option<String> {
    if !needs_tap(route, order) {
        return None;
    }
    let answer = questions::read(route, &question_id(&order.id))
        .and_then(|q| questions::answer_to(route, &q));
    match answer {
        Some(a) if a.answer.eq_ignore_ascii_case("approve") => None,
        Some(a) => Some(format!(
            "hardware action (tier 2): the master answered '{}', so it does not run",
            a.answer
        )),
        None => Some(
            "hardware action (tier 2): waiting for the master's tap on Needs your approval"
                .to_string(),
        ),
    }
}

/// Put a hardware order to the master as one tap, once. True when it was asked now.
///
/// # Errors
/// The question cannot be written.
pub fn ask(route: &ProjectRoute, identity: &AgentIdentity, order: &Order) -> Result<bool> {
    if !needs_tap(route, order) {
        return Ok(false);
    }
    let title = crate::register::order_title(order);
    // Rule 317: what happens, why it matters, what No does. No ids or jargon.
    let text = format!(
        "A job wants to change a machine directly ({}): {title}. This can knock a device off \
         the network, so it waits for you. Approve: it runs. Decline: it does not run.",
        matched(order).join(", ")
    );
    questions::ask(
        route,
        identity,
        &question_id(&order.id),
        "ask",
        &text,
        &["approve".into(), "reject".into(), "send back".into()],
        Some(&order.id),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentRoute;
    use serde_json::json;

    fn person(name: &str, seed: u8) -> AgentIdentity {
        AgentIdentity::from_seed(name, [seed; 32])
    }

    fn order(task: &str, by: &AgentIdentity) -> Order {
        let mut order = Order {
            id: "o-1".into(),
            project_id: "demo".into(),
            issued_by: by.name().into(),
            assigned_to: Some("thinkspeakeasy".into()),
            created_at: chrono::Utc::now(),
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
        by.sign_order(&mut order);
        order
    }

    #[test]
    fn hardware_words_are_matched_and_ordinary_work_is_not() {
        let crane = person("crane", 2);
        assert_eq!(
            matched(&order("Flash the Heltec board with esptool", &crane)),
            vec!["esptool", "heltec", "flash the "]
        );
        assert_eq!(
            matched(&order("Turn off USB power with uhubctl", &crane)),
            vec!["uhubctl", "usb power"]
        );
        for plain in [
            "Install flash-attn on the 3090",
            "Write the report for the repo root",
            "Fix the sudoku solver",
        ] {
            assert!(matched(&order(plain, &crane)).is_empty(), "{plain}");
        }
    }

    #[test]
    fn a_hardware_order_waits_for_the_masters_approve_and_the_masters_own_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let josh = person("josh", 1);
        let crane = person("crane", 2);
        let communications = dir.path().join("demo-ferryman");
        std::fs::create_dir_all(&communications).unwrap();
        let mut route = ProjectRoute {
            project_id: "demo".into(),
            workspace: dir.path().join("demo"),
            attachment: dir.path().join("attachment"),
            communications,
            shared_remote: String::new(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        for (who, role) in [(&josh, "operator"), (&crane, "worker")] {
            let agent = AgentRoute {
                name: who.name().into(),
                role: role.into(),
                capabilities: Vec::new(),
                public_key: Some(who.public_key_hex()),
                encryption_key: None,
            };
            crate::register_agent(&route, &agent).unwrap();
            route.agents.push(agent);
        }
        crate::master::initialize_master(&route, &josh, josh.name()).unwrap();

        let flash = order("Reflash the Heltec boards", &crane);
        let held = hold_reason(&route, &flash).expect("held until the master taps");
        assert!(held.contains("tier 2"), "{held}");
        assert!(ask(&route, &crane, &flash).unwrap(), "asked once");
        assert!(!ask(&route, &crane, &flash).unwrap(), "and only once");
        let question = questions::read(&route, "hw-o-1").unwrap();
        assert!(
            question
                .text
                .contains("A job wants to change a machine directly")
                && !question.text.contains("o-1")
        );
        let merge = order(
            "merge Forgejo PR 218\nIt explains how to file `sudo steward-ctl ask`",
            &crane,
        );
        assert!(matched(&merge).is_empty(), "a merge runs no hardware");
        assert!(
            hold_reason(&route, &flash).is_some(),
            "still held before the answer"
        );

        questions::answer(&route, "hw-o-1", "approve", "josh", &josh).unwrap();
        assert_eq!(hold_reason(&route, &flash), None, "approved, so it runs");

        let own = order("Reflash the Heltec boards", &josh);
        assert_eq!(hold_reason(&route, &own), None, "the master's own order");
        assert!(!ask(&route, &josh, &own).unwrap());
    }
}
