//! The custodian (ADR 0039, amendment 9 Dec 2026, card 285): this PC holds the master's key
//! and signs, with it, exactly the actions the master approved on a card, and nothing else.
//!
//! Two kinds of card, asked in the fleet home (the master masters it; a brand-new project has
//! no master to answer in):
//!
//! - [`SETUP`], id `setup-<project>`: declare the master, grant the fleet's workers, pin the
//!   focus, and delegate the phone in that project.
//! - [`RELAY_HOME`], id `relay-home-<machine>`: sign a relay key list that adds that machine
//!   as a home, with the keys it vouched for itself (`<fleet>/custody/relay-home-<m>.json`).
//!
//! An Approve counts only when [`questions::approved`] says so: the master's own key (the
//! dashboard) or the phone's under `improve`, bound to the exact words this module writes.
//! Each action is done once (the log is the record) and every one is a line in
//! `<fleet>/local/custody.log`. The held key never leaves this module: there is no function
//! that signs bytes for a caller.
//!
//! The key is kept for reboots in `<fleet>/local/custody.dpapi` (never synced), sealed under a
//! wrapping key that Windows Credential Manager keeps with DPAPI for this Windows account.
//! Elsewhere the switch is unavailable.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use ferryman_channel::ferry::Root;
use ferryman_channel::fleethome::{self, Standing, Trust};
use ferryman_channel::relay::{self, KeyList, ROLE_HOME, ROLE_PHONE, RelayKey};
use ferryman_channel::{
    AgentIdentity, AgentRoute, ProjectRoute, canonical_agent_name, delegation, questions,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Set up a project under the master. Id `setup-<project>`.
pub const SETUP: &str = "project-setup";
/// Let a machine be a relay home. Id `relay-home-<machine>`.
pub const RELAY_HOME: &str = "relay-home";
const YES: &str = "Approve";
const OPTIONS: [&str; 2] = ["Approve", "Decline"];
/// The project whose roster lists the fleet's workers and whose channel holds the focus,
/// as `ferry intake accept` uses it.
const HEAD_PROJECT: &str = "ferryman";
const PHONE_DAYS: i64 = 30;

/// What the switch page says when this PC cannot hold the key.
pub const UNAVAILABLE: &str = "This switch works on Windows only: it keeps the key with Windows' own protection for your account.";

#[must_use]
pub fn setup_id(project: &str) -> String {
    format!("setup-{project}")
}

#[must_use]
pub fn setup_text(project: &str) -> String {
    format!(
        "Set up {project} under you: you become its master, the fleet's workers may work it, \
         and your phone may answer its cards."
    )
}

#[must_use]
pub fn relay_home_id(machine: &str) -> String {
    format!("relay-home-{machine}")
}

#[must_use]
pub fn relay_home_text(machine: &str, first_home: &str) -> String {
    format!(
        "Let {machine} also carry your questions and answers to your phone. Yes: your cards keep \
         working when {first_home} is off. No: they reach you only while {first_home} is on."
    )
}

fn log_path(root: &Root) -> PathBuf {
    root.fleet_local().join("custody.log")
}

fn key_path(root: &Root) -> PathBuf {
    root.fleet_local().join("custody.dpapi")
}

fn vouch_path(root: &Root, machine: &str) -> PathBuf {
    root.fleet_dir()
        .join("custody")
        .join(format!("{}.json", relay_home_id(machine)))
}

fn key_list_path(root: &Root) -> PathBuf {
    root.fleet_dir().join(crate::relay_sync::KEY_LIST_FILE)
}

// ---------------------------------------------------------------------------------------
// Asking (signs no master signature)

/// File the `setup-<project>` card in the fleet home, asked by `asker` (this machine).
/// Returns the id and whether it was new.
///
/// # Errors
/// The project is not in this root, or the card cannot be written.
pub fn ask_setup(root: &Root, asker: &AgentIdentity, project: &str) -> Result<(String, bool)> {
    if !ferryman_channel::is_safe_component(project)
        || !root.read().projects.iter().any(|e| e.project_id == project)
    {
        bail!("'{project}' is not a project in this ferry root");
    }
    ask(root, asker, &setup_id(project), SETUP, &setup_text(project))
}

/// File the `relay-home-<machine>` card, run on that machine: `machine` signs its own relay
/// keys (its fleet key and the X25519 key `encryption_key`) beside the card, so the master's
/// Approve adds exactly the keys that machine holds.
///
/// # Errors
/// No master-signed key list yet, or a file cannot be written.
pub fn ask_relay_home(
    root: &Root,
    machine: &AgentIdentity,
    encryption_key: &str,
) -> Result<(String, bool)> {
    let name = canonical_agent_name(machine.name());
    let first = first_home(root)?;
    let doc = fleethome::sign(
        RELAY_HOME,
        &name,
        json!({ "public_key": machine.public_key_hex(), "encryption_key": encryption_key }),
        machine,
    );
    write_json(&vouch_path(root, &name), &doc)?;
    ask(
        root,
        machine,
        &relay_home_id(&name),
        RELAY_HOME,
        &relay_home_text(&name, &first),
    )
}

fn ask(
    root: &Root,
    asker: &AgentIdentity,
    id: &str,
    kind: &str,
    text: &str,
) -> Result<(String, bool)> {
    let fleet = fleethome::route(root);
    let options: Vec<String> = OPTIONS.iter().map(|o| (*o).to_string()).collect();
    let new = questions::ask(&fleet, asker, id, kind, text, &options, None)?;
    if questions::read(&fleet, id).is_none() {
        bail!(
            "the card {id} was written but does not verify: {} is not on the fleet roster",
            asker.name()
        );
    }
    Ok((id.to_string(), new))
}

/// The first home on the master-signed relay key list: the machine the relay-home card says
/// the new one will work like.
fn first_home(root: &Root) -> Result<String> {
    let list = held_key_list(root, None)?;
    list.keys
        .iter()
        .find(|k| k.role == ROLE_HOME)
        .map(|k| k.name.clone())
        .context("the relay key list has no home machine yet")
}

/// The relay key list, when the fleet's master signed it. With `master`, it must be theirs.
fn held_key_list(root: &Root, master: Option<&AgentIdentity>) -> Result<KeyList> {
    let path = key_list_path(root);
    let list: KeyList = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("no relay key list at {}", path.display()))?,
    )?;
    let fleet = fleethome::route(root);
    let named = ferryman_channel::master::read_master(&fleet)?
        .context("the fleet has no master")?
        .master;
    let key = fleet
        .agents
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(&named))
        .and_then(|a| a.public_key.clone())
        .context("the fleet master's key is not on the fleet roster")?;
    if master.is_some_and(|m| !m.name().eq_ignore_ascii_case(&named)) {
        bail!("the fleet's master is {named}");
    }
    if !relay::key_list_holds(&list, &named, &key) {
        bail!("{} is not signed by the fleet's master", path.display());
    }
    Ok(list)
}

// ---------------------------------------------------------------------------------------
// The log

/// One line of `custody.log`: one approved action and what was signed for it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Line {
    pub at: DateTime<Utc>,
    /// The project it was for (`fleet` for a relay home).
    pub project: String,
    pub question: String,
    pub action: String,
    /// `josh` or `josh via phone-josh`.
    pub answered_by: String,
    pub answered_at: DateTime<Utc>,
    /// What was signed with the master's key, or `nothing: <why>`.
    pub signed: Vec<String>,
}

/// The log's lines, oldest first.
#[must_use]
pub fn log(root: &Root) -> Vec<Line> {
    fs::read_to_string(log_path(root))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn append(root: &Root, line: &Line) -> Result<()> {
    fs::create_dir_all(root.fleet_local())?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path(root))?;
    writeln!(file, "{}", serde_json::to_string(line)?)?;
    file.sync_all()?;
    Ok(())
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    fs::rename(&tmp, path).with_context(|| format!("write {}", path.display()))
}

// ---------------------------------------------------------------------------------------
// Signing what was approved

/// `master` must be the fleet's master, by name and by the key the fleet roster holds.
fn require_fleet_master(root: &Root, master: &AgentIdentity) -> Result<ProjectRoute> {
    let fleet = fleethome::route(root);
    let named = ferryman_channel::master::read_master(&fleet)?.map(|m| m.master);
    let key = fleet
        .agents
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(master.name()))
        .and_then(|a| a.public_key.clone());
    if !named.is_some_and(|n| n.eq_ignore_ascii_case(master.name()))
        || key.as_deref() != Some(master.public_key_hex().as_str())
    {
        bail!(
            "{} is not the fleet's master on this machine",
            master.name()
        );
    }
    Ok(fleet)
}

/// One pass: every custody card in the fleet home that the master approved exactly and that
/// was not done yet is done now with `master`'s key, and logged. Returns the new log lines.
///
/// # Errors
/// `master` is not the fleet's master, or the log cannot be written.
pub fn run(root: &Root, master: &AgentIdentity) -> Result<Vec<Line>> {
    let fleet = require_fleet_master(root, master)?;
    // One custodian at a time (the tray and `ferry dashboard` may both run one).
    fs::create_dir_all(root.fleet_local())?;
    let lock = fs::File::create(root.fleet_local().join("custody.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let done = log(root);
    let mut out = Vec::new();
    for (question, _) in questions::list(&fleet) {
        let (project, text) = match question.kind.as_str() {
            SETUP => match question.id.strip_prefix("setup-") {
                Some(p) if ferryman_channel::is_safe_component(p) => (p.to_string(), setup_text(p)),
                _ => continue,
            },
            RELAY_HOME => match (question.id.strip_prefix("relay-home-"), first_home(root)) {
                (Some(m), Ok(first)) if ferryman_channel::is_safe_component(m) => {
                    (m.to_string(), relay_home_text(m, &first))
                }
                _ => continue,
            },
            _ => continue,
        };
        let Some(answer) = questions::approved(&fleet, &question.id, &text, YES) else {
            continue;
        };
        if done
            .iter()
            .any(|l| l.question == question.id && l.answered_at == answer.answered_at)
        {
            continue;
        }
        let (target, signed) = if question.kind == SETUP {
            (project.clone(), set_up(root, master, &project))
        } else {
            (
                fleethome::PROJECT.to_string(),
                add_relay_home(root, master, &project),
            )
        };
        let line = Line {
            at: Utc::now(),
            project: target,
            question: question.id.clone(),
            action: question.kind.clone(),
            answered_by: answer.from(),
            answered_at: answer.answered_at,
            signed: signed.unwrap_or_else(|e| vec![format!("nothing: {e:#}")]),
        };
        append(root, &line)?;
        out.push(line);
    }
    Ok(out)
}

/// The three steps of setting a project up: master, the fleet's workers and the focus, the
/// phone. Each is idempotent; returns what was signed.
fn set_up(root: &Root, master: &AgentIdentity, project: &str) -> Result<Vec<String>> {
    use ferryman_channel::master::Claim;
    let entry = root
        .read()
        .projects
        .into_iter()
        .find(|e| e.project_id == project)
        .with_context(|| format!("'{project}' is not in this ferry root"))?;
    let attachment = entry
        .repo
        .as_ref()
        .map(|repo| repo.join(".ferryman"))
        .filter(|a| a.is_dir())
        .or_else(|| entry.channel.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| root.path.clone());
    let mut signed = Vec::new();
    match ferryman_channel::master::claim_if_masterless(
        &entry.channel,
        project,
        &attachment,
        master,
    )? {
        Claim::Declared => signed.push(format!("{} declared master of {project}", master.name())),
        Claim::AlreadyTheirs => {}
        Claim::Other(other) => bail!("{project} is already {other}'s"),
        Claim::KeyConflict => bail!("{project} knows {} by a different key", master.name()),
    }
    // The fleet's workers, as `ferry intake accept` seats them.
    if let Some(head) = root
        .read()
        .projects
        .into_iter()
        .find(|e| e.project_id == HEAD_PROJECT)
    {
        let identities: Vec<ferryman_ops::fleet::Identity> =
            ferryman_channel::read_agent_roster(&head.channel)?
                .into_iter()
                .filter(|a| !a.name.eq_ignore_ascii_case(master.name()))
                .filter_map(|a| {
                    let key = a
                        .public_key
                        .filter(|k| ferryman_ops::fleet::is_public_key(k))?;
                    Some((a.name, "worker".to_owned(), key))
                })
                .collect();
        let mut signer = |_: &ferryman_channel::ferry::Entry, _: &str| Ok(master.clone());
        let seated = ferryman_ops::fleet::seat_project(
            root,
            project,
            &identities,
            master.name(),
            (project != HEAD_PROJECT).then_some((head.channel.as_path(), HEAD_PROJECT)),
            &mut signer,
        )?;
        for (name, outcome) in seated.enrolled {
            if let ferryman_ops::fleet::Enrolment::Added { grant: true, .. } = outcome {
                signed.push(format!("{name} may work {project}"));
            }
        }
        if let Some(Ok(true)) = seated.focus {
            signed.push(format!("{project} pinned in the fleet focus"));
        }
    }
    let (route, _) = entry.route(root)?;
    if admit_phone(root, &route, master, &phone_scopes())? {
        signed.push(format!(
            "phone-{} may answer {project}'s cards",
            master.name()
        ));
    }
    Ok(signed)
}

/// The scopes "make this phone a signer" grants (ADR 0039).
#[must_use]
pub fn phone_scopes() -> Vec<String> {
    crate::dashboard::PHONE_SCOPES
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// The master's phone on the master-signed relay key list, when there is one.
fn phone_of(root: &Root, master: &AgentIdentity) -> Option<RelayKey> {
    let list = held_key_list(root, Some(master)).ok()?;
    let name = canonical_agent_name(&format!("phone-{}", master.name()));
    list.keys
        .into_iter()
        .find(|k| k.role == ROLE_PHONE && k.name == name)
}

/// Whether the master's phone should be renewed as a signer: within a week it could no longer
/// answer (or it never could) in the fleet home or in a project that knows it. The app then
/// asks for one fingerprint, so no card is left that only the PC can answer (ADR 0039).
#[must_use]
pub fn phone_due(root: &Root, master: &AgentIdentity) -> bool {
    let Some(phone) = phone_of(root, master) else {
        return false;
    };
    let soon = Utc::now() + chrono::Duration::days(7);
    let lacks = |route: &ProjectRoute| {
        !delegation::authority(
            &route.communications,
            &route.project_id,
            master.name(),
            &phone.name,
            delegation::IMPROVE,
            soon,
        )
        .allowed()
    };
    lacks(&fleethome::route(root))
        || root
            .projects()
            .iter()
            .filter_map(|entry| entry.route(root).ok().map(|(route, _)| route))
            .filter(|route| route.agents.iter().any(|a| a.name == phone.name))
            .filter(|route| {
                ferryman_channel::ferry::master_of(&route.communications)
                    .ok()
                    .flatten()
                    .is_some_and(|m| m.eq_ignore_ascii_case(master.name()))
            })
            .any(|route| lacks(&route))
}

/// Put the master's phone on `route`'s roster and delegate it `scopes` for 30 days, unless
/// it may already answer there. Returns whether it signed.
///
/// # Errors
/// No phone on the relay key list, or a file cannot be written.
pub fn admit_phone(
    root: &Root,
    route: &ProjectRoute,
    master: &AgentIdentity,
    scopes: &[String],
) -> Result<bool> {
    let phone =
        phone_of(root, master).context("no phone is a signer yet (set one up in the app)")?;
    let now = Utc::now();
    let listed = ferryman_channel::read_agent_roster(&route.communications)?
        .iter()
        .any(|a| {
            a.name == phone.name && a.public_key.as_deref() == Some(phone.public_key.as_str())
        });
    if listed
        && delegation::authority(
            &route.communications,
            &route.project_id,
            master.name(),
            &phone.name,
            delegation::IMPROVE,
            now + chrono::Duration::days(7),
        )
        .allowed()
    {
        return Ok(false);
    }
    if !listed {
        ferryman_channel::register_agent(
            route,
            &AgentRoute {
                name: phone.name.clone(),
                role: ferryman_channel::DELEGATE_ROLE.into(),
                capabilities: Vec::new(),
                public_key: Some(phone.public_key.clone()),
                encryption_key: phone.encryption_key.clone(),
            },
        )?;
    }
    delegation::grant(
        &route.communications,
        &route.project_id,
        master,
        &phone.name,
        scopes,
        Some(now + chrono::Duration::days(PHONE_DAYS)),
    )?;
    Ok(true)
}

/// Add `machine` to the relay key list as a home, with the keys it signed for itself.
fn add_relay_home(root: &Root, master: &AgentIdentity, machine: &str) -> Result<Vec<String>> {
    let path = vouch_path(root, machine);
    let doc: fleethome::Signed = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("{machine} has not vouched for its keys"))?,
    )?;
    if doc.kind != RELAY_HOME || doc.name != machine {
        bail!("{} is not {machine}'s relay keys", path.display());
    }
    let trust = Trust::load(&root.fleet_dir());
    let by = match trust.standing(&doc, Some(machine)) {
        Ok(Standing::Machine(by)) if canonical_agent_name(&by) == machine => by,
        Ok(_) => bail!("{machine}'s keys must be signed by {machine} itself"),
        Err(why) => bail!("{machine}'s keys do not count: {why}"),
    };
    let public_key = trust
        .roster()
        .iter()
        .find(|a| canonical_agent_name(&a.name) == by)
        .and_then(|a| a.public_key.clone())
        .context("its key is not on the fleet roster")?;
    let encryption_key = doc.body["encryption_key"]
        .as_str()
        .filter(|k| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()))
        .context("its encryption key is not 32 bytes of hex")?
        .to_string();
    if doc.body["public_key"].as_str() != Some(public_key.as_str()) {
        bail!("{machine} vouched for a key the fleet roster does not hold");
    }
    let held = held_key_list(root, Some(master))?;
    let mut keys: Vec<RelayKey> = held
        .keys
        .into_iter()
        .filter(|k| k.name != machine)
        .collect();
    keys.push(RelayKey {
        name: machine.to_string(),
        public_key,
        role: ROLE_HOME.into(),
        encryption_key: Some(encryption_key),
    });
    let list = relay::sign_key_list(master, keys);
    if !relay::key_list_holds(&list, master.name(), &master.public_key_hex()) {
        bail!("the new key list would not hold");
    }
    write_json(&key_list_path(root), &list)?;
    Ok(vec![format!("relay key list with {machine} as a home")])
}

// ---------------------------------------------------------------------------------------
// The switch: the key held in this process, kept for reboots under DPAPI

static HELD: Mutex<Option<AgentIdentity>> = Mutex::new(None);

/// Whether this process holds the key.
#[must_use]
pub fn is_on() -> bool {
    HELD.lock().unwrap().is_some()
}

/// Whether this PC can hold the key at all.
#[must_use]
pub fn available() -> bool {
    cfg!(windows)
}

/// What turning the switch on did.
#[derive(Debug, Default, Serialize)]
pub struct TurnedOn {
    /// Whether the phone was delegated `improve` in the fleet home now (the one bootstrap).
    pub phone_in_fleet_home: bool,
    pub note: Option<String>,
}

/// Turn the switch on with the signed-in master's key: keep it under DPAPI, hold it, and
/// let the phone answer the fleet home's cards if it cannot yet.
///
/// # Errors
/// Not Windows, not the fleet's master, or the key cannot be kept.
pub fn turn_on(root: &Root, master: &AgentIdentity) -> Result<TurnedOn> {
    if !available() {
        bail!(UNAVAILABLE);
    }
    let fleet = require_fleet_master(root, master)?;
    let mut plain = format!("{}\n", master.name()).into_bytes();
    plain.extend_from_slice(&master.seed_bytes());
    let sealed = dpapi::protect(root, &plain)?;
    plain.fill(0);
    fs::create_dir_all(root.fleet_local())?;
    let path = key_path(root);
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, sealed)?;
    fs::rename(&tmp, &path)?;
    *HELD.lock().unwrap() = Some(master.clone());
    let mut on = TurnedOn::default();
    match admit_phone(root, &fleet, master, &[delegation::IMPROVE.to_string()]) {
        Ok(done) => on.phone_in_fleet_home = done,
        Err(error) => on.note = Some(format!("{error:#}")),
    }
    Ok(on)
}

/// Stop: delete the kept key and drop it from memory. Returns whether there was one.
///
/// # Errors
/// The file is there and cannot be deleted.
pub fn turn_off(root: &Root) -> Result<bool> {
    let was = HELD.lock().unwrap().take().is_some();
    let path = key_path(root);
    let kept = path.exists();
    if kept {
        fs::remove_file(&path)?;
    }
    dpapi::forget(root);
    Ok(was || kept)
}

/// At start: hold the kept key again, if there is one and it is still the fleet master's.
///
/// # Errors
/// The file is there but cannot be opened on this account, or is not the master's.
pub fn load(root: &Root) -> Result<bool> {
    let path = key_path(root);
    let Ok(sealed) = fs::read(&path) else {
        return Ok(false);
    };
    let mut plain = dpapi::unprotect(root, &sealed)?;
    let split = plain
        .iter()
        .position(|b| *b == b'\n')
        .context("a damaged key file")?;
    let name = String::from_utf8(plain[..split].to_vec())?;
    let seed: [u8; 32] = plain[split + 1..]
        .try_into()
        .context("a damaged key file")?;
    plain.fill(0);
    let master = AgentIdentity::from_seed(&name, seed);
    require_fleet_master(root, &master)?;
    *HELD.lock().unwrap() = Some(master);
    Ok(true)
}

/// One pass with the held key, when there is one.
///
/// # Errors
/// As [`run`].
pub fn tick(root: &Root) -> Result<Vec<Line>> {
    let held = HELD.lock().unwrap().clone();
    match held {
        Some(master) => run(root, &master),
        None => Ok(Vec::new()),
    }
}

/// Load the kept key and run a pass every 30 seconds, for the life of the dashboard.
pub fn start() {
    let Some(root) = ferryman_channel::ferry::find_root() else {
        return;
    };
    match load(&root) {
        Ok(true) => eprintln!("custody: holding the master's key for approved actions"),
        Ok(false) => {}
        Err(error) => eprintln!("custody: the kept key was not loaded: {error:#}"),
    }
    tokio::spawn(async move {
        loop {
            let root = root.clone();
            match tokio::task::spawn_blocking(move || tick(&root)).await {
                Ok(Ok(lines)) => {
                    for line in lines {
                        eprintln!(
                            "custody: {} {}: {}",
                            line.question,
                            line.answered_by,
                            line.signed.join("; ")
                        );
                    }
                }
                Ok(Err(error)) => eprintln!("custody: {error:#}"),
                Err(_) => {}
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    });
}

/// Whether a key is kept on this PC (the CLI's view; the dashboard holds it).
#[must_use]
pub fn kept(root: &Root) -> bool {
    key_path(root).is_file()
}

/// The kept key: a random wrapping key in Windows Credential Manager, which Windows
/// protects with DPAPI for this Windows account, and the seed sealed under it in
/// `custody.dpapi`. A copy of the file alone opens nothing. No `unsafe`: the workspace
/// forbids it, and `keyring` already speaks to Credential Manager.
mod dpapi {
    use anyhow::{Result, anyhow, bail};
    use chacha20poly1305::aead::{Aead, KeyInit};
    use chacha20poly1305::{XChaCha20Poly1305, XNonce};
    use ferryman_channel::ferry::Root;
    use sha2::{Digest, Sha256};

    fn entry(root: &Root) -> Result<keyring::Entry> {
        // One per ferry root, so a test root never touches the real one.
        let account = hex::encode(Sha256::digest(root.path.display().to_string().as_bytes()));
        Ok(keyring::Entry::new("ferryman-custody", &account[..16])?)
    }

    pub fn protect(root: &Root, plain: &[u8]) -> Result<Vec<u8>> {
        if !super::available() {
            bail!(super::UNAVAILABLE);
        }
        let mut key = [0u8; 32];
        rand::Rng::fill_bytes(&mut rand::rng(), &mut key);
        entry(root)?.set_secret(&key)?;
        let mut nonce = [0u8; 24];
        rand::Rng::fill_bytes(&mut rand::rng(), &mut nonce);
        let sealed = XChaCha20Poly1305::new_from_slice(&key)
            .map_err(|_| anyhow!("bad key"))?
            .encrypt(&XNonce::from(nonce), plain)
            .map_err(|_| anyhow!("could not seal the key"))?;
        key.fill(0);
        Ok([nonce.as_slice(), &sealed].concat())
    }

    pub fn unprotect(root: &Root, sealed: &[u8]) -> Result<Vec<u8>> {
        if sealed.len() < 24 {
            bail!("a damaged key file");
        }
        let mut key = entry(root)?
            .get_secret()
            .map_err(|e| anyhow!("Windows did not give back the wrapping key: {e}"))?;
        let plain = XChaCha20Poly1305::new_from_slice(&key)
            .map_err(|_| anyhow!("bad key"))?
            .decrypt(
                &XNonce::try_from(&sealed[..24]).map_err(|_| anyhow!("bad nonce"))?,
                &sealed[24..],
            )
            .map_err(|_| anyhow!("the key file does not open with this account's key"));
        key.fill(0);
        plain
    }

    pub fn forget(root: &Root) {
        if let Ok(entry) = entry(root) {
            let _ = entry.delete_credential();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferryman_channel::questions::{Answer, answer_payload, shown_hash};

    struct Fleet {
        _dir: tempfile::TempDir,
        root: Root,
        josh: AgentIdentity,
        beastly: AgentIdentity,
        phone: p256::ecdsa::SigningKey,
    }

    fn phone_key(seed: u8) -> (p256::ecdsa::SigningKey, String) {
        let key = p256::ecdsa::SigningKey::from_slice(&[seed; 32]).unwrap();
        let public = hex::encode(key.verifying_key().to_encoded_point(true).as_bytes());
        (key, public)
    }

    fn put(route: &ProjectRoute, name: &str, role: &str, key: String) {
        ferryman_channel::register_agent(
            route,
            &AgentRoute {
                name: name.into(),
                role: role.into(),
                capabilities: Vec::new(),
                public_key: Some(key),
                encryption_key: None,
            },
        )
        .unwrap();
    }

    /// A ferry root with a fleet home josh masters (beastly admitted, the phone on the relay
    /// key list and delegated there), the head project `ferryman` with one worker, and
    /// `prism`, a channel with no master.
    fn fleet() -> Fleet {
        let dir = tempfile::tempdir().unwrap();
        ferryman_channel::licensing::use_machine_state_dir_per_thread(dir.path().join("state"));
        let root = Root::create(&dir.path().join("ferry")).unwrap();
        let josh = AgentIdentity::from_seed("josh", [1; 32]);
        let beastly = AgentIdentity::from_seed("beastly", [2; 32]);
        fs::create_dir_all(root.fleet_dir()).unwrap();
        let fleet = fleethome::route(&root);
        put(&fleet, "josh", "operator", josh.public_key_hex());
        let fleet = fleethome::route(&root);
        ferryman_channel::master::initialize_master(&fleet, &josh, "josh").unwrap();
        fleethome::enrol(&root, &beastly).unwrap();
        fleethome::admit(&root, &josh, "beastly", "beastly").unwrap();

        let (phone, phone_public) = phone_key(7);
        let enc = |seed| {
            ferryman_channel::secrets::EncryptionIdentity::from_seed("x", [seed; 32])
                .public_key_hex()
        };
        let list = relay::sign_key_list(
            &josh,
            vec![
                RelayKey {
                    name: "beastly".into(),
                    public_key: beastly.public_key_hex(),
                    role: ROLE_HOME.into(),
                    encryption_key: Some(enc(3)),
                },
                RelayKey {
                    name: "phone-josh".into(),
                    public_key: phone_public,
                    role: ROLE_PHONE.into(),
                    encryption_key: Some(enc(4)),
                },
            ],
        );
        write_json(&key_list_path(&root), &list).unwrap();
        // The one bootstrap the switch does: the phone may answer the fleet home's cards.
        assert!(
            admit_phone(
                &root,
                &fleethome::route(&root),
                &josh,
                &[delegation::IMPROVE.to_string()]
            )
            .unwrap()
        );
        assert!(
            !admit_phone(
                &root,
                &fleethome::route(&root),
                &josh,
                &[delegation::IMPROVE.to_string()]
            )
            .unwrap()
        );

        let worker = AgentIdentity::from_seed("ichabod-test", [5; 32]);
        for (id, master) in [("ferryman", true), ("prism", false)] {
            let channel = root.comms_home(id);
            fs::create_dir_all(&channel).unwrap();
            let route = questions_route(&channel, id);
            if master {
                put(&route, "josh", "operator", josh.public_key_hex());
                put(&route, "ichabod-test", "worker", worker.public_key_hex());
                let route = questions_route(&channel, id);
                ferryman_channel::master::initialize_master(&route, &josh, "josh").unwrap();
            }
            root.adopt(id, &channel, None).unwrap();
        }
        Fleet {
            _dir: dir,
            root,
            josh,
            beastly,
            phone,
        }
    }

    fn questions_route(channel: &Path, id: &str) -> ProjectRoute {
        ProjectRoute {
            project_id: id.into(),
            workspace: channel.parent().unwrap().to_path_buf(),
            attachment: channel.parent().unwrap().to_path_buf(),
            communications: channel.to_path_buf(),
            shared_remote: format!("{id}-ferryman"),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: ferryman_channel::read_agent_roster(channel).unwrap_or_default(),
        }
    }

    /// Each tap a second after the last, so two answers to one id are never the same bytes.
    static LATER: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

    /// The phone's answer to the card as it stands, signed by `key` as phone-josh.
    fn tap(f: &Fleet, key: &p256::ecdsa::SigningKey, id: &str, word: &str) -> Answer {
        use p256::ecdsa::signature::Signer as _;
        let fleet = fleethome::route(&f.root);
        let question = questions::read(&fleet, id).unwrap();
        let mut answer = Answer {
            question_id: id.into(),
            project_id: fleethome::PROJECT.into(),
            answer: word.into(),
            by: "josh".into(),
            answered_at: DateTime::from_timestamp(
                Utc::now().timestamp()
                    + 1
                    + LATER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                0,
            )
            .unwrap(),
            signed_by: "phone-josh".into(),
            signature: String::new(),
            shown: Some(shown_hash(&question)),
        };
        let signature: p256::ecdsa::Signature = key.sign(answer_payload(&answer).as_bytes());
        let signature = signature.normalize_s().unwrap_or(signature);
        answer.signature = hex::encode(signature.to_der().as_bytes());
        answer
    }

    /// Put an answer in place as a peer with write access could, past the relay's checks.
    fn plant(f: &Fleet, answer: &Answer) {
        let path = f
            .root
            .fleet_dir()
            .join("questions")
            .join(format!("{}.answer.json", answer.question_id));
        fs::write(path, serde_json::to_vec(answer).unwrap()).unwrap();
    }

    fn prism_master(f: &Fleet) -> Option<String> {
        ferryman_channel::ferry::master_of(&f.root.comms_home("prism")).unwrap()
    }

    #[test]
    fn a_phone_approved_setup_makes_the_master_the_grants_and_the_phone_and_is_logged_once() {
        let f = fleet();
        let (id, new) = ask_setup(&f.root, &f.beastly, "prism").unwrap();
        assert!(new && id == "setup-prism");
        // Not answered: nothing.
        assert!(run(&f.root, &f.josh).unwrap().is_empty());
        assert_eq!(prism_master(&f), None);

        // The phone's Approve, filed as the relay sync files it.
        let fleet = fleethome::route(&f.root);
        assert_eq!(
            questions::accept_signed(&fleet, &tap(&f, &f.phone, &id, "Approve")).unwrap(),
            questions::Accepted::Filed
        );
        let lines = run(&f.root, &f.josh).unwrap();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].answered_by, "josh via phone-josh");
        assert_eq!(lines[0].project, "prism");
        assert_eq!(prism_master(&f).as_deref(), Some("josh"));
        let prism = questions_route(&f.root.comms_home("prism"), "prism");
        assert!(
            ferryman_channel::master::member_grants(&prism)
                .unwrap()
                .iter()
                .any(|(g, c)| g.grantee == "ichabod-test"
                    && *c == ferryman_channel::SignatureCheck::Valid),
            "the fleet's worker may work prism"
        );
        assert!(
            delegation::authority(
                &prism.communications,
                "prism",
                "josh",
                "phone-josh",
                delegation::IMPROVE,
                Utc::now()
            )
            .allowed(),
            "the phone may answer prism's cards"
        );
        let signed = &lines[0].signed;
        assert!(
            signed.iter().any(|s| s.contains("declared master")),
            "{signed:?}"
        );
        assert!(
            signed.iter().any(|s| s.contains("ichabod-test")),
            "{signed:?}"
        );
        assert!(
            signed.iter().any(|s| s.contains("phone-josh")),
            "{signed:?}"
        );
        // Logged, and done once.
        assert_eq!(log(&f.root), lines);
        assert!(run(&f.root, &f.josh).unwrap().is_empty());
        assert_eq!(log(&f.root).len(), 1);
    }

    #[test]
    fn altered_words_another_key_a_decline_or_no_answer_sign_nothing() {
        let f = fleet();
        let fleet = fleethome::route(&f.root);
        let options = vec!["Approve".to_string(), "Decline".to_string()];
        // The id says prism, the words say something else.
        questions::ask(
            &fleet,
            &f.beastly,
            "setup-prism",
            SETUP,
            "Set up prism, and also hand over the relay.",
            &options,
            None,
        )
        .unwrap();
        plant(&f, &tap(&f, &f.phone, "setup-prism", "Approve"));
        assert!(run(&f.root, &f.josh).unwrap().is_empty());
        assert_eq!(prism_master(&f), None);
        fs::remove_dir_all(f.root.fleet_dir().join("questions")).unwrap();

        // The right words: another P-256 key signing as the phone, and a Decline.
        let (id, _) = ask_setup(&f.root, &f.beastly, "prism").unwrap();
        let (thief, _) = phone_key(8);
        assert!(matches!(
            questions::accept_signed(&fleet, &tap(&f, &thief, &id, "Approve")).unwrap(),
            questions::Accepted::Refused(_)
        ));
        plant(&f, &tap(&f, &thief, &id, "Approve"));
        assert!(run(&f.root, &f.josh).unwrap().is_empty());
        plant(&f, &tap(&f, &f.phone, &id, "Decline"));
        assert!(run(&f.root, &f.josh).unwrap().is_empty());
        assert_eq!(prism_master(&f), None);
        assert!(log(&f.root).is_empty());

        // Someone who is not the fleet's master cannot run it at all.
        let eve = AgentIdentity::from_seed("josh", [9; 32]);
        assert!(run(&f.root, &eve).is_err());
    }

    #[test]
    fn nothing_outside_the_custody_kinds_is_signed() {
        let f = fleet();
        let fleet = fleethome::route(&f.root);
        let options = vec!["Approve".to_string(), "Decline".to_string()];
        // A seat card carrying the setup card's exact id and words, and a head card.
        questions::ask(
            &fleet,
            &f.beastly,
            "setup-prism",
            questions::SEAT,
            &setup_text("prism"),
            &options,
            None,
        )
        .unwrap();
        questions::ask(
            &fleet,
            &f.beastly,
            "head-beastly",
            questions::HEAD,
            "Make beastly head agent of fleet",
            &options,
            None,
        )
        .unwrap();
        // A setup card whose id names no project the words name.
        questions::ask(
            &fleet,
            &f.beastly,
            "relay-home-prism",
            SETUP,
            &setup_text("prism"),
            &options,
            None,
        )
        .unwrap();
        for id in ["setup-prism", "head-beastly", "relay-home-prism"] {
            plant(&f, &tap(&f, &f.phone, id, "Approve"));
        }
        assert!(run(&f.root, &f.josh).unwrap().is_empty());
        assert_eq!(prism_master(&f), None);
        assert!(log(&f.root).is_empty());
    }

    #[test]
    fn the_masters_own_approve_on_the_dashboard_counts_too() {
        let f = fleet();
        let (id, _) = ask_setup(&f.root, &f.beastly, "prism").unwrap();
        questions::answer(&fleethome::route(&f.root), &id, "Approve", "josh", &f.josh).unwrap();
        let lines = run(&f.root, &f.josh).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].answered_by, "josh");
        assert_eq!(prism_master(&f).as_deref(), Some("josh"));
    }

    #[test]
    fn a_relay_home_approve_signs_a_key_list_with_that_machine_and_its_own_keys() {
        let f = fleet();
        let grouchly = AgentIdentity::from_seed("grouchly", [6; 32]);
        let grouchly_enc =
            ferryman_channel::secrets::EncryptionIdentity::from_seed("grouchly", [7; 32]);
        fleethome::enrol(&f.root, &grouchly).unwrap();
        // Not admitted yet: its own word about its keys does not count.
        let (id, _) = ask_relay_home(&f.root, &grouchly, &grouchly_enc.public_key_hex()).unwrap();
        assert_eq!(id, "relay-home-grouchly");
        assert_eq!(
            questions::read(&fleethome::route(&f.root), &id)
                .unwrap()
                .text,
            "Let grouchly also carry your questions and answers to your phone. Yes: your cards keep \
             working when beastly is off. No: they reach you only while beastly is on."
        );
        plant(&f, &tap(&f, &f.phone, &id, "Approve"));
        let lines = run(&f.root, &f.josh).unwrap();
        assert!(lines[0].signed[0].starts_with("nothing:"), "{lines:?}");
        assert_eq!(held_key_list(&f.root, None).unwrap().keys.len(), 2);

        // Admitted, asked again (a new card), approved: the new list.
        fleethome::admit(&f.root, &f.josh, "grouchly", "grouchly").unwrap();
        fs::remove_dir_all(f.root.fleet_dir().join("questions")).unwrap();
        ask_relay_home(&f.root, &grouchly, &grouchly_enc.public_key_hex()).unwrap();
        plant(&f, &tap(&f, &f.phone, &id, "Approve"));
        let lines = run(&f.root, &f.josh).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0].signed,
            vec!["relay key list with grouchly as a home".to_string()]
        );
        let list = held_key_list(&f.root, Some(&f.josh)).unwrap();
        assert!(relay::key_list_holds(
            &list,
            "josh",
            &f.josh.public_key_hex()
        ));
        let home = list.keys.iter().find(|k| k.name == "grouchly").unwrap();
        assert_eq!(home.role, ROLE_HOME);
        assert_eq!(home.public_key, grouchly.public_key_hex());
        assert_eq!(
            home.encryption_key.as_deref(),
            Some(grouchly_enc.public_key_hex().as_str())
        );
        assert!(
            list.keys.iter().any(|k| k.name == "beastly")
                && list.keys.iter().any(|k| k.name == "phone-josh")
        );
        assert_eq!(log(&f.root).len(), 2);
    }

    #[test]
    fn the_switch_is_refused_off_windows_and_to_anyone_but_the_master() {
        let f = fleet();
        let eve = AgentIdentity::from_seed("eve", [9; 32]);
        assert!(turn_on(&f.root, &eve).is_err());
        assert!(!is_on());
        if !available() {
            assert_eq!(
                format!("{:#}", turn_on(&f.root, &f.josh).unwrap_err()),
                UNAVAILABLE
            );
        }
        assert!(!turn_off(&f.root).unwrap());
        assert!(tick(&f.root).unwrap().is_empty());
    }
}
