//! Pairing codes for `ferry mcp serve --http`, and finding the running server's state.
//!
//! A pairing code is the fallback way a person says yes to an app connecting (the main way is
//! one tap on Telegram, `ferry mcp serve --http`'s approval). A code is minted by `ferry pair`,
//! the dashboard's "Show pairing code" or `ferry mcp pair`, and spent by the server's
//! `/authorize` page. The CLI and the server used to agree on where codes live only when they
//! ran with the same environment: a `ferry mcp pair` run with another `XDG_STATE_HOME`,
//! `FERRYMAN_STATE_DIR` or `HOME` than the service wrote its code where the server never
//! looked, and the page said only "wrong or expired". Now:
//!
//! - the running server writes a small pointer (`mcp-http.pointer.json`) into every state
//!   directory this user's tools might use, naming its own state directory;
//! - minting finds every running server through those pointers (and, on Linux, through the
//!   `ferryman-mcp-http` systemd unit's environment) and puts the code where each one reads;
//! - the server reads codes from its own state directory first and then from every other
//!   known one, so a code minted in another place still works;
//! - spending a code tells apart "expired", "already used" and "not found".
//!
//! Only the SHA-256 of a code is stored. Nothing here logs a code.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A code works for this long.
pub const PAIRING_SECS: i64 = 10 * 60;
/// Spent and expired codes are remembered this long, only to say which it was.
pub const REMEMBER_SECS: i64 = 24 * 3600;
/// The subdirectory of a machine state directory the server keeps its state in.
pub const SUBDIR: &str = "mcp-http";
/// The pointer the running server leaves in each candidate machine state directory.
pub const POINTER: &str = "mcp-http.pointer.json";
/// The server's own record of itself, in its state directory.
pub const SERVER_FILE: &str = "server.json";
/// The systemd user unit the documented setup uses.
pub const SYSTEMD_UNIT: &str = "ferryman-mcp-http.service";

const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

fn sha_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// Equal in time that does not depend on where the strings differ.
#[must_use]
pub fn ct_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// Write `bytes` to `path` readable by this user only, atomically.
///
/// # Errors
/// The directory or the file could not be written.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, bytes).with_context(|| format!("write {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Codes

#[derive(Serialize, Deserialize, Default)]
struct Pairing {
    /// `(sha256 of the code, expiry)`: codes that still work.
    codes: Vec<(String, i64)>,
    /// `(sha256, when it was spent)`.
    #[serde(default)]
    spent: Vec<(String, i64)>,
    /// `(sha256, when it expired)`.
    #[serde(default)]
    expired: Vec<(String, i64)>,
}

fn pairing_path(dir: &Path) -> PathBuf {
    dir.join("pairing.json")
}

fn read_pairing(dir: &Path) -> Pairing {
    std::fs::read_to_string(pairing_path(dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

impl Pairing {
    /// Move expired codes aside and forget old history.
    fn age(&mut self, now: i64) {
        let (live, dead): (Vec<_>, Vec<_>) = std::mem::take(&mut self.codes)
            .into_iter()
            .partition(|(_, expires)| *expires > now);
        self.codes = live;
        self.expired.extend(dead);
        self.spent.retain(|(_, at)| *at + REMEMBER_SECS > now);
        self.expired.retain(|(_, at)| *at + REMEMBER_SECS > now);
    }
}

/// Normalise what a person typed: case, spaces, and a missing or extra dash.
#[must_use]
pub fn normalise(entered: &str) -> String {
    let letters: String = entered
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if letters.len() == 10 {
        format!("{}-{}", &letters[..5], &letters[5..])
    } else {
        letters
    }
}

/// A fresh code, `ABCDE-FGHJK`, from an alphabet without look-alikes.
#[must_use]
pub fn fresh_code() -> String {
    let mut raw = [0u8; 10];
    rand::Rng::fill_bytes(&mut rand::rng(), &mut raw);
    let letters: String = raw
        .iter()
        .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
        .collect();
    format!("{}-{}", &letters[..5], &letters[5..])
}

/// Record `code` as valid in `dir` for [`PAIRING_SECS`]. Only its hash is stored.
///
/// # Errors
/// The state directory could not be written.
pub fn store_code(dir: &Path, code: &str, now: i64) -> Result<()> {
    let mut pairing = read_pairing(dir);
    pairing.age(now);
    pairing
        .codes
        .push((sha_hex(&normalise(code)), now + PAIRING_SECS));
    write_private(&pairing_path(dir), &serde_json::to_vec(&pairing)?)
}

/// Mint a single-use code valid for ten minutes in `dir`.
///
/// # Errors
/// The state directory could not be written.
pub fn mint_code(dir: &Path, now: i64) -> Result<String> {
    let code = fresh_code();
    store_code(dir, &code, now)?;
    Ok(code)
}

/// What became of a code someone typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeCheck {
    /// Known, unexpired, and now spent. Carries the directory it was found in.
    Accepted(PathBuf),
    Expired,
    AlreadyUsed,
    /// Not made by any server state directory we know of.
    NotFound,
}

/// Spend `entered` from the first of `dirs` that knows it. Spending marks it used in that
/// directory; a second attempt is [`CodeCheck::AlreadyUsed`].
#[must_use]
pub fn spend_code(dirs: &[PathBuf], entered: &str, now: i64) -> CodeCheck {
    let hash = sha_hex(&normalise(entered));
    let mut verdict = CodeCheck::NotFound;
    for dir in dirs {
        let mut pairing = read_pairing(dir);
        let before = serde_json::to_vec(&pairing).unwrap_or_default();
        pairing.age(now);
        let mut found = None;
        if let Some(pos) = pairing.codes.iter().position(|(h, _)| ct_eq(h, &hash)) {
            pairing.codes.remove(pos);
            pairing.spent.push((hash.clone(), now));
            found = Some(CodeCheck::Accepted(dir.clone()));
        } else if pairing.spent.iter().any(|(h, _)| ct_eq(h, &hash)) {
            found = Some(CodeCheck::AlreadyUsed);
        } else if pairing.expired.iter().any(|(h, _)| ct_eq(h, &hash)) {
            found = Some(CodeCheck::Expired);
        }
        if let Ok(after) = serde_json::to_vec(&pairing)
            && after != before
            && dir.exists()
        {
            let _ = write_private(&pairing_path(dir), &after);
        }
        match found {
            Some(accepted @ CodeCheck::Accepted(_)) => return accepted,
            // A code used or expired in one place might still be live in another (the same
            // code is minted into every running server); keep looking, remember the best
            // explanation.
            Some(other) if verdict == CodeCheck::NotFound => verdict = other,
            _ => {}
        }
    }
    verdict
}

// ---------------------------------------------------------------------------------------
// Where state lives

/// Every machine state directory this user's Ferryman tools might use, from this process's
/// environment: the one [`crate::licensing::machine_state_dir`] picks first, then
/// `FERRYMAN_STATE_DIR`, `XDG_STATE_HOME/ferryman`, `~/.local/state/ferryman` and
/// `%LOCALAPPDATA%\Ferryman`. No duplicates.
#[must_use]
pub fn machine_dir_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push = |dir: PathBuf| {
        if !out.contains(&dir) {
            out.push(dir);
        }
    };
    if let Some(dir) = crate::licensing::machine_state_dir() {
        push(dir);
    }
    if crate::licensing::machine_state_dir_is_forced() {
        // Tests pin the state directory; the real environment is not theirs to touch.
        return out;
    }
    if let Ok(dir) = std::env::var("FERRYMAN_STATE_DIR") {
        push(PathBuf::from(dir));
    }
    if let Ok(dir) = std::env::var("XDG_STATE_HOME") {
        push(PathBuf::from(dir).join("ferryman"));
    }
    if let Ok(home) = std::env::var("HOME") {
        push(
            PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("ferryman"),
        );
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        push(PathBuf::from(local).join("Ferryman"));
    }
    for dir in systemd_machine_dirs() {
        push(dir);
    }
    out
}

/// The server's state directory by default: `<machine state>/mcp-http`.
#[must_use]
pub fn default_server_dir() -> Option<PathBuf> {
    crate::licensing::machine_state_dir().map(|dir| dir.join(SUBDIR))
}

/// Every server state directory we know of: the pointers' targets and each candidate's
/// `mcp-http`, existing ones only, `own` first when given.
#[must_use]
pub fn known_server_dirs(own: Option<&Path>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |dir: PathBuf| {
        let key = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !out
            .iter()
            .any(|d| std::fs::canonicalize(d).unwrap_or_else(|_| d.clone()) == key)
        {
            out.push(dir);
        }
    };
    if let Some(own) = own {
        push(own.to_path_buf());
    }
    for machine in machine_dir_candidates() {
        if let Some(pointer) = read_pointer(&machine) {
            push(pointer.state_dir);
        }
        let dir = machine.join(SUBDIR);
        if dir.is_dir() {
            push(dir);
        }
    }
    out
}

/// What a running server says about itself.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerRecord {
    pub state_dir: PathBuf,
    /// The connector site, `https://ferryman.example`.
    pub public_url: String,
    pub pid: u32,
    pub started: i64,
}

fn read_pointer(machine: &Path) -> Option<ServerRecord> {
    std::fs::read_to_string(machine.join(POINTER))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
}

/// Called by the server when it starts: its own record in `state_dir`, and a pointer to it
/// in every candidate machine state directory that exists (or is its own parent). Failing
/// to write a pointer is not fatal: it only makes the server harder to find.
pub fn announce(record: &ServerRecord) -> Vec<PathBuf> {
    let bytes = serde_json::to_vec_pretty(record).unwrap_or_default();
    let _ = write_private(&record.state_dir.join(SERVER_FILE), &bytes);
    let mut written = Vec::new();
    for machine in machine_dir_candidates() {
        let own_parent = record.state_dir.parent() == Some(machine.as_path());
        if (machine.is_dir() || own_parent) && write_private(&machine.join(POINTER), &bytes).is_ok()
        {
            written.push(machine);
        }
    }
    written
}

/// A server we found, and whether its process is still there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub record: Option<ServerRecord>,
    pub state_dir: PathBuf,
    pub running: bool,
}

#[cfg(target_os = "linux")]
fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(target_os = "linux"))]
fn pid_alive(_pid: u32) -> bool {
    // No cheap portable check; a record is taken to be current.
    true
}

/// Every server state directory we know of, with the record its server left there.
#[must_use]
pub fn find_servers() -> Vec<Found> {
    known_server_dirs(None)
        .into_iter()
        .map(|state_dir| {
            let record: Option<ServerRecord> = std::fs::read_to_string(state_dir.join(SERVER_FILE))
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok());
            let running = record.as_ref().is_some_and(|r| pid_alive(r.pid));
            Found {
                record,
                state_dir,
                running,
            }
        })
        .collect()
}

/// A code, and the servers it was put in front of.
#[derive(Debug, Clone)]
pub struct Minted {
    pub code: String,
    pub servers: Vec<Found>,
    pub expires_in_secs: i64,
}

/// Mint one code and record it for every running server we can find. With none running, it
/// goes into every server state directory we know of and the default one, so it works when
/// the server starts within ten minutes.
///
/// # Errors
/// No state directory could be written.
pub fn mint_for_servers(now: i64) -> Result<Minted> {
    let found = find_servers();
    let running: Vec<Found> = found.iter().filter(|f| f.running).cloned().collect();
    let mut targets: Vec<Found> = if running.is_empty() { found } else { running };
    if targets.is_empty()
        && let Some(dir) = default_server_dir()
    {
        targets.push(Found {
            record: None,
            state_dir: dir,
            running: false,
        });
    }
    let code = fresh_code();
    let mut stored = Vec::new();
    let mut last_error = None;
    for target in targets {
        match store_code(&target.state_dir, &code, now) {
            Ok(()) => stored.push(target),
            Err(error) => last_error = Some(error),
        }
    }
    if stored.is_empty() {
        return Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no state directory")))
            .context("could not record a pairing code anywhere");
    }
    Ok(Minted {
        code,
        servers: stored,
        expires_in_secs: PAIRING_SECS,
    })
}

// ---------------------------------------------------------------------------------------
// systemd

/// The machine state directories the documented systemd unit's environment points at,
/// read from `systemctl --user show`. Empty when there is no such unit or no systemd.
#[must_use]
pub fn systemd_machine_dirs() -> Vec<PathBuf> {
    if !cfg!(target_os = "linux") || crate::licensing::machine_state_dir_is_forced() {
        return Vec::new();
    }
    let Ok(output) = std::process::Command::new("systemctl")
        .args([
            "--user",
            "show",
            SYSTEMD_UNIT,
            "-p",
            "Environment",
            "-p",
            "ExecStart",
        ])
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    parse_systemd_show(
        &String::from_utf8_lossy(&output.stdout),
        std::env::var("HOME").ok(),
    )
}

/// The state directories named by `systemctl show -p Environment -p ExecStart` output.
#[must_use]
pub fn parse_systemd_show(text: &str, home: Option<String>) -> Vec<PathBuf> {
    let mut env = std::collections::HashMap::new();
    let mut state_dir_flag = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Environment=") {
            for pair in rest.split_whitespace() {
                if let Some((k, v)) = pair.split_once('=') {
                    env.insert(k.to_string(), v.trim_matches('"').to_string());
                }
            }
        } else if line.starts_with("ExecStart=") {
            let words: Vec<&str> = line.split_whitespace().collect();
            if let Some(pos) = words.iter().position(|w| *w == "--state-dir")
                && let Some(value) = words.get(pos + 1)
            {
                state_dir_flag = Some(PathBuf::from(value.trim_end_matches(';')));
            }
        }
    }
    let mut out = Vec::new();
    if let Some(dir) = env.get("FERRYMAN_STATE_DIR") {
        out.push(PathBuf::from(dir));
    } else if let Some(dir) = env.get("XDG_STATE_HOME") {
        out.push(PathBuf::from(dir).join("ferryman"));
    } else if let Some(home) = env.get("HOME").cloned().or(home) {
        out.push(
            PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("ferryman"),
        );
    }
    if let Some(flag) = state_dir_flag {
        // `--state-dir` names the server directory itself; its parent is where a pointer
        // would be, and the directory is read directly by `known_server_dirs` callers.
        if let Some(parent) = flag.parent() {
            out.push(parent.to_path_buf());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_works_once_and_says_why_it_does_not_after() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let code = mint_code(&a, 1_000).unwrap();
        let dirs = vec![a.clone()];
        // Typed in lower case, without the dash.
        let typed = code.replace('-', "").to_ascii_lowercase();
        assert_eq!(
            spend_code(&dirs, &typed, 1_010),
            CodeCheck::Accepted(a.clone())
        );
        assert_eq!(spend_code(&dirs, &code, 1_020), CodeCheck::AlreadyUsed);
        let late = mint_code(&a, 2_000).unwrap();
        assert_eq!(
            spend_code(&dirs, &late, 2_000 + PAIRING_SECS + 1),
            CodeCheck::Expired
        );
        assert_eq!(spend_code(&dirs, "ZZZZZ-ZZZZZ", 2_100), CodeCheck::NotFound);
        // Only hashes are on disk.
        let text = std::fs::read_to_string(a.join("pairing.json")).unwrap();
        assert!(!text.contains(&code) && !text.contains(&late));
    }

    #[test]
    fn a_code_minted_in_another_state_directory_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let (own, other) = (dir.path().join("own"), dir.path().join("other"));
        std::fs::create_dir_all(&own).unwrap();
        let code = mint_code(&other, 100).unwrap();
        assert_eq!(
            spend_code(std::slice::from_ref(&own), &code, 110),
            CodeCheck::NotFound
        );
        assert_eq!(
            spend_code(&[own.clone(), other.clone()], &code, 110),
            CodeCheck::Accepted(other)
        );
    }

    #[test]
    fn the_same_code_in_two_servers_is_still_single_use_per_server() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        let code = fresh_code();
        store_code(&a, &code, 0).unwrap();
        store_code(&b, &code, 0).unwrap();
        assert_eq!(
            spend_code(std::slice::from_ref(&a), &code, 1),
            CodeCheck::Accepted(a.clone())
        );
        assert_eq!(
            spend_code(std::slice::from_ref(&a), &code, 2),
            CodeCheck::AlreadyUsed
        );
        // b's copy is b's own; used in a, still good in b, and a is reported only if b fails.
        assert_eq!(
            spend_code(&[a.clone(), b.clone()], &code, 3),
            CodeCheck::Accepted(b)
        );
    }

    #[test]
    fn systemd_environment_names_the_state_directory() {
        let show = "Environment=FERRYMAN_ROOT=/srv/ferry XDG_STATE_HOME=/var/lib/me\nExecStart={ path=/x ; argv[]=/x mcp serve --http 127.0.0.1:8787 ; }\n";
        assert_eq!(
            parse_systemd_show(show, Some("/home/u".into())),
            vec![PathBuf::from("/var/lib/me/ferryman")]
        );
        let plain = "Environment=FERRYMAN_ROOT=/srv/ferry\nExecStart={ argv[]=/x mcp serve --state-dir /opt/fm/mcp-http ; }\n";
        assert_eq!(
            parse_systemd_show(plain, Some("/home/u".into())),
            vec![
                PathBuf::from("/home/u/.local/state/ferryman"),
                PathBuf::from("/opt/fm")
            ]
        );
    }
}
