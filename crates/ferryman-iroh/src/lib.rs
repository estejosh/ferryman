//! The iroh lane: channels synced machine to machine over QUIC, through our own relay.
//!
//! Syncthing carries a channel between machines on the same network, and between
//! networks only as well as its own discovery and relays let it. Away from home that is
//! the part that breaks. This lane carries the same channel folders over [iroh]: one QUIC
//! connection per peer, authenticated by ed25519 endpoint ids, reaching across NATs
//! through a relay that is ours (one small VPS, no domain, no public CA, no DNS) and
//! going direct whenever the two machines can see each other.
//!
//! It runs beside Syncthing, not instead of it. Both write channel files the same way
//! (temporary file, then rename), both preserve modification times, and a file that
//! arrives by one lane is simply already there when the other one looks.
//!
//! ```text
//! <machine state>/iroh.key              this machine's iroh secret key (never in a channel)
//! <machine state>/iroh-relay.token      the relay's access token, placed by hand
//! <machine state>/iroh-status.json      what the worker's lane last did, for `status`
//! <ferry root>/ferry.toml  [iroh]       whether the lane runs, and which relay
//! <channel>/transports/<agent>.json     each agent's signed endpoint id (the bootstrap)
//! ```
//!
//! # Who may connect
//!
//! Exactly the endpoint ids published in a channel's honoured TRANSPORTS records (see
//! [`ferryman_channel::transports`]): signed by an agent on that channel's roster and not
//! revoked. Anyone else is refused when the connection is accepted, before a byte of any
//! channel is read. And a peer is offered a channel only if it is trusted in THAT
//! channel: being in one project does not open another.
//!
//! # Two folders per project, and who may write what (ADR 0024)
//!
//! A project in layout 2 has two synced folders and the lane carries both: the channel
//! (`projects/<id>/comms`, exchanged as `<id>`) and the hand-ins folder
//! (`projects/<id>/handins`, exchanged as `<id>+handins`), under the same trust, the same
//! exclusions and the same safety rules. A peer that predates the hand-ins folder refuses
//! its key and the channel still syncs.
//!
//! A Worker-level agent (a level the project master signs) does not write the channel. The
//! receiving side holds that line, not the writer: a channel file authored by a Worker is
//! neither offered nor let in, by its name or by what it says it was signed by, and a Worker's
//! own files are taken from `handins/<agent>/` only. Beyond that, on a machine where every
//! agent is a Worker the lane listens to the channel and publishes none of it. The head's
//! `accepted.json` and `rejected.json` beside a hand-in are let in only from the head.
//!
//! # What moves
//!
//! See [`manifest`] for the rules: the channel's `.stignore` exclusions, no conflict
//! copies or temporary files, nothing over [`MAX_FILE`], never a deletion, never a path
//! outside the channel, and the newer modification time wins.
//!
//! [iroh]: https://www.iroh.computer

pub mod config;
pub mod health;
pub mod lane;
pub mod manifest;
pub mod tls;

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

pub use config::IrohConfig;
pub use lane::{Lane, Status};

/// The protocol a connection speaks. A peer that offers anything else is not this lane.
pub const ALPN: &[u8] = b"ferryman/channel-sync/1";

/// The largest file the lane carries. A channel is coordination, not storage: orders,
/// results, records. Anything bigger is something that belongs in git or a hand-in.
pub const MAX_FILE: u64 = 64 * 1024 * 1024;

/// The machine's iroh secret key, beside its operator seed.
pub const KEY_FILE: &str = "iroh.key";

/// Where the worker's lane writes what it last did.
pub const STATUS_FILE: &str = "iroh-status.json";

/// The machine state directory, or a refusal that says why there is none.
///
/// # Errors
/// No per-user directory can be determined on this machine.
pub fn machine_dir() -> Result<PathBuf> {
    ferryman_channel::licensing::machine_state_dir().context(
        "no per-user state directory (LOCALAPPDATA, XDG_STATE_HOME or HOME) on this machine, \
         so there is nowhere private to keep an iroh key",
    )
}

/// Where this worker's lane keeps its key and status, held for as long as the file lives.
///
/// The first worker on a machine takes the machine's own directory. A second one (SAM's, on
/// beastly) gets `lanes/<agent>` in it, and so a key of its own: two endpoints with one key
/// are one peer to everyone else, who then reaches whichever answered last and is told it
/// does not serve most of the projects.
///
/// # Errors
/// The lock file cannot be opened.
pub fn lane_dir(machine_dir: &Path, agent: &str) -> Result<(PathBuf, fs::File)> {
    let own = machine_dir
        .join("lanes")
        .join(ferryman_channel::canonical_agent_name(agent));
    for dir in [machine_dir.to_path_buf(), own] {
        fs::create_dir_all(&dir)?;
        let path = dir.join("iroh.lock");
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("open {}", path.display()))?;
        if lock.try_lock().is_ok() {
            return Ok((dir, lock));
        }
    }
    bail!("another worker on this machine already runs the iroh lane as '{agent}'")
}

/// The endpoint ids of every lane on this machine: they share its folders, so there is
/// nothing for them to exchange.
#[must_use]
pub fn machine_endpoints(machine_dir: &Path) -> Vec<String> {
    let lanes = fs::read_dir(machine_dir.join("lanes"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path());
    std::iter::once(machine_dir.to_path_buf())
        .chain(lanes)
        .filter_map(|dir| load_key(&dir).ok().flatten())
        .map(|key| endpoint_hex(&key.public()))
        .collect()
}

/// This machine's iroh secret key, if it has one. Never creates.
///
/// # Errors
/// A key file that exists and is not 32 bytes of hex: a key that is quietly replaced
/// changes the endpoint id every channel has on record, so it is a failure, not a reset.
pub fn load_key(machine_dir: &Path) -> Result<Option<iroh::SecretKey>> {
    let path = machine_dir.join(KEY_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    // As with the operator seed, the hex error is not chained: it names the character.
    let bytes = hex::decode(text.trim())
        .map_err(|_| anyhow!("{} is not an iroh key; move it aside", path.display()))?;
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| {
        anyhow!(
            "{} is not a 32-byte iroh key; move it aside",
            path.display()
        )
    })?;
    Ok(Some(iroh::SecretKey::from_bytes(&bytes)))
}

/// This machine's iroh secret key, created on first use. Returns it and whether it is new.
///
/// Generated once, kept next to the operator seed, owner-only, and never put in a
/// channel: the endpoint id it proves is what every TRANSPORTS record names, so it is
/// what lets this machine in.
///
/// # Errors
/// The key file is unreadable or cannot be written.
pub fn load_or_create_key(machine_dir: &Path) -> Result<(iroh::SecretKey, bool)> {
    if let Some(key) = load_key(machine_dir)? {
        return Ok((key, false));
    }
    fs::create_dir_all(machine_dir)?;
    let path = machine_dir.join(KEY_FILE);
    let key = iroh::SecretKey::generate();
    // `create_new`: two processes starting at once must not each write a key and leave
    // the machine with whichever lost the race on record somewhere.
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return load_key(machine_dir)?
                .map(|key| (key, false))
                .ok_or_else(|| anyhow!("{} appeared and then vanished", path.display()));
        }
        Err(error) => bail!("create {}: {error}", path.display()),
    };
    file.write_all(hex::encode(key.to_bytes()).as_bytes())?;
    file.sync_all()?;
    drop(file);
    ferryman_channel::restrict_to_owner(&path)?;
    Ok((key, true))
}

/// The endpoint id as the TRANSPORTS records write it: 64 lowercase hex characters.
#[must_use]
pub fn endpoint_hex(id: &iroh::EndpointId) -> String {
    hex::encode(id.as_bytes())
}

/// Publish `identity`'s TRANSPORTS record into every channel in `routes`.
///
/// Returns how many records were written (an unchanged one is not rewritten) and a line
/// for each channel that could not take one.
#[must_use]
pub fn publish_everywhere(
    routes: &[ferryman_channel::ProjectRoute],
    identity: &ferryman_channel::AgentIdentity,
    endpoint: &iroh::EndpointId,
    relay_url: Option<&str>,
) -> (usize, Vec<String>) {
    let hex = endpoint_hex(endpoint);
    let mut written = 0;
    let mut failed = Vec::new();
    for route in routes {
        match ferryman_channel::transports::publish(route, identity, &hex, relay_url) {
            Ok(true) => written += 1,
            Ok(false) => {}
            Err(error) => failed.push(format!("{}: {error:#}", route.project_id)),
        }
    }
    (written, failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_made_once_and_then_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (first, created) = load_or_create_key(dir.path()).unwrap();
        assert!(created);
        let (again, created) = load_or_create_key(dir.path()).unwrap();
        assert!(!created);
        assert_eq!(first.public(), again.public());
    }

    #[test]
    fn a_second_worker_on_a_machine_has_an_endpoint_of_its_own() {
        let machine = tempfile::tempdir().unwrap();
        let (first, held) = lane_dir(machine.path(), "ichabod-beastly-swarm").unwrap();
        assert_eq!(
            first,
            machine.path(),
            "one worker is the machine, as before"
        );
        let (second, _also_held) = lane_dir(machine.path(), "sam-own-ai").unwrap();
        assert_ne!(first, second);
        assert!(lane_dir(machine.path(), "sam-own-ai").is_err(), "not twice");
        let (a, _) = load_or_create_key(&first).unwrap();
        let (b, _) = load_or_create_key(&second).unwrap();
        assert_ne!(a.public(), b.public());
        let mut ids = machine_endpoints(machine.path());
        ids.sort();
        let mut both = vec![endpoint_hex(&a.public()), endpoint_hex(&b.public())];
        both.sort();
        assert_eq!(ids, both);

        // Once the first has stopped, the next to start takes the machine's place.
        drop(held);
        assert_eq!(
            lane_dir(machine.path(), "beastly").unwrap().0,
            machine.path()
        );
    }

    #[test]
    fn a_damaged_key_is_refused_rather_than_replaced() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(KEY_FILE), "not a key").unwrap();
        assert!(load_or_create_key(dir.path()).is_err());
        assert_eq!(
            fs::read_to_string(dir.path().join(KEY_FILE)).unwrap(),
            "not a key"
        );
    }
}
