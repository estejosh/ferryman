//! `ferry relay serve`: the mailbox on ferryvps that lets the phone approve with both home
//! machines off (ADR 0039). It stores opaque blobs and nothing else:
//!
//! | Mailbox   | Written by     | Read by        |
//! |-----------|----------------|----------------|
//! | `asks`    | home machines  | the phone      |
//! | `answers` | the phone      | home machines  |
//! | `app`     | home machines  | anyone         |
//!
//! Every mailbox belongs to an **owner**: the hex SHA-256 of a master's Ed25519 public key.
//! The owner's first key list, signed by that key, opens the mailbox at `/v1/o/{owner}/…`;
//! later lists must be newer and signed by the same key. The bare routes (`/v1/asks` and the
//! rest) are the owner the relay was started with, the release owner, which also alone may
//! put the app up. Owners' limits sit on top of the global ones.
//!
//! Every request but an `app` download is signed by a key on its owner's master-signed key
//! list (see [`ferryman_channel::relay`]); the time must be within five minutes and a signature
//! is accepted once. Blobs are at most 1 MB (the app 64 MB), 30 days.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path as UrlPath, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use chrono::{DateTime, Utc};
use ferryman_channel::relay::{
    self, HEADER_AT, HEADER_BY, HEADER_SIGNATURE, KeyList, MAX_SKEW_SECS, ROLE_HOME, ROLE_PHONE,
};
use ferryman_channel::{AgentRoute, SignatureCheck};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const MAX_BLOB: usize = 1024 * 1024;
pub const MAX_APP_FILE: usize = 64 * 1024 * 1024;
/// Across every owner.
pub const MAX_BLOBS: usize = 10_000;
/// And at most this many bytes of them: 10,000 full blobs would be 10 GB on a small VPS.
pub const MAX_BYTES: u64 = 1024 * 1024 * 1024;
/// Per owner, on top of the global limits.
pub const OWNER_BLOBS: usize = 2_000;
pub const OWNER_BYTES: u64 = 100 * 1024 * 1024;
/// Owners one client address may open in a day.
pub const NEW_OWNERS_PER_DAY: u32 = 3;
pub const KEEP_DAYS: i64 = 30;
/// Requests a minute per key. The phone polls every 15 minutes and a home machine syncs
/// once a minute with a handful of requests, so this only stops a runaway or a thief.
pub const RATE_PER_MINUTE: u32 = 60;
/// The only files the `app` mailbox holds.
pub const APP_FILES: &[&str] = &["version.json", "ferryman.apk"];
const MAILBOXES: &[&str] = &["asks", "answers", "app"];

/// The owner id of a master: hex SHA-256 of its Ed25519 public key (the raw 32 bytes), or
/// `None` if `master_key` is not one.
#[must_use]
pub fn owner_of(master_key: &str) -> Option<String> {
    let key = hex::decode(master_key).ok().filter(|k| k.len() == 32)?;
    Some(hex::encode(Sha256::digest(&key)))
}

/// One owner's keys: the roster its requests are checked against, and when it was issued.
struct Owner {
    roster: Vec<AgentRoute>,
    issued_at: DateTime<Utc>,
}

impl Owner {
    fn of(list: &KeyList) -> Self {
        Self {
            roster: relay::roster_of(list),
            issued_at: list.issued_at,
        }
    }
}

struct Inner {
    owners: HashMap<String, Owner>,
    /// Signatures already accepted, with their time, so a captured request cannot be sent
    /// again inside the five-minute window.
    seen: HashMap<String, i64>,
    /// Per owner and key: the minute and how many requests in it.
    rate: HashMap<(String, String), (i64, u32)>,
    /// Per client address: the day and how many owners it opened that day.
    opened: HashMap<String, (i64, u32)>,
}

#[derive(Clone)]
pub struct RelayState {
    dir: PathBuf,
    /// The owner the relay was started with: the bare routes serve it.
    start: String,
    master: String,
    master_key: String,
    /// The per-owner limits; the constants above, lowered by tests.
    owner_blobs: usize,
    owner_bytes: u64,
    new_owners_per_day: u32,
    inner: Arc<Mutex<Inner>>,
}

impl RelayState {
    /// A relay keeping its blobs under `dir`, whose release owner is `master` (name) with
    /// `master_key` (Ed25519, hex).
    pub fn open(dir: &Path, master: &str, master_key: &str) -> Result<Self> {
        let Some(start) = owner_of(master_key) else {
            bail!("the master key must be an Ed25519 public key in hex (64 characters)");
        };
        for mailbox in MAILBOXES {
            std::fs::create_dir_all(dir.join(mailbox))
                .with_context(|| format!("create {}", dir.join(mailbox).display()))?;
        }
        let state = Self {
            dir: dir.to_path_buf(),
            start: start.clone(),
            master: master.to_string(),
            master_key: master_key.to_string(),
            owner_blobs: OWNER_BLOBS,
            owner_bytes: OWNER_BYTES,
            new_owners_per_day: NEW_OWNERS_PER_DAY,
            inner: Arc::new(Mutex::new(Inner {
                owners: HashMap::new(),
                seen: HashMap::new(),
                rate: HashMap::new(),
                opened: HashMap::new(),
            })),
        };
        // A list on disk is checked again: the folder is not trusted more than the network.
        // One that does not hold stops the relay rather than starting it empty, because an
        // empty relay takes any master-signed list, an old one too, and that would bring
        // back a revoked phone.
        // ponytail: a deleted keys.json still starts empty; pass a minimum issue time at
        // startup if that matters.
        let path = dir.join("keys.json");
        if path.exists() {
            let list = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<KeyList>(&bytes).ok())
                .filter(|list| relay::key_list_holds(list, master, master_key))
                .with_context(|| {
                    format!("{} is not a key list signed by {master}", path.display())
                })?;
            state.lock().owners.insert(start, Owner::of(&list));
        }
        // The other owners, each in its own folder, checked the same way.
        for entry in std::fs::read_dir(dir.join("owners"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let owner = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path().join("keys.json");
            if !path.exists() {
                continue;
            }
            let keys = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<OwnerKeys>(&bytes).ok())
                .filter(|keys| {
                    owner_of(&keys.master_key).as_deref() == Some(owner.as_str())
                        && relay::key_list_holds(&keys.list, &keys.list.signed_by, &keys.master_key)
                })
                .with_context(|| format!("{} is not the key list of {owner}", path.display()))?;
            state.lock().owners.insert(owner, Owner::of(&keys.list));
        }
        Ok(state)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// What an owner's `keys` PUT carries: its master's public key (hex), then the list it signed.
#[derive(Deserialize)]
struct OwnerKeys {
    master_key: String,
    #[serde(flatten)]
    list: KeyList,
}

type Refusal = (StatusCode, &'static str);

/// The parts of a request the checks read.
#[derive(Clone, Copy)]
struct Req<'a> {
    method: &'a Method,
    uri: &'a Uri,
    headers: &'a HeaderMap,
    body: &'a [u8],
}

/// Check a request's signature, time, freshness and rate against `owner`'s keys; the
/// signer's roster entry.
fn authorize(state: &RelayState, owner: &str, req: Req) -> Result<AgentRoute, Refusal> {
    let header = |name: &str| req.headers.get(name).and_then(|v| v.to_str().ok());
    let (Some(by), Some(at), Some(signature)) = (
        header(HEADER_BY),
        header(HEADER_AT),
        header(HEADER_SIGNATURE),
    ) else {
        return Err((StatusCode::UNAUTHORIZED, "unsigned request"));
    };
    let at: i64 = at
        .parse()
        .map_err(|_| (StatusCode::UNAUTHORIZED, "bad request time"))?;
    let now = Utc::now().timestamp();
    if now.abs_diff(at) > MAX_SKEW_SECS.unsigned_abs() {
        return Err((
            StatusCode::UNAUTHORIZED,
            "request time is more than 5 minutes off",
        ));
    }
    let path = req
        .uri
        .path_and_query()
        .map_or(req.uri.path(), |p| p.as_str());
    let payload = relay::request_payload(req.method.as_str(), path, req.body, at);
    // Verified outside the lock, so a flood of bad signatures does not queue good requests.
    // An owner the relay does not hold has no keys, so nothing signs for it.
    let roster = state
        .lock()
        .owners
        .get(owner)
        .map(|held| held.roster.clone())
        .unwrap_or_default();
    let Some(agent) = roster
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(by))
        .cloned()
    else {
        return Err((StatusCode::UNAUTHORIZED, "unknown key"));
    };
    if relay::verify(&roster, by, signature, &payload) != SignatureCheck::Valid {
        return Err((StatusCode::UNAUTHORIZED, "signature does not verify"));
    }
    let mut inner = state.lock();
    let minute = now / 60;
    let slot = inner
        .rate
        .entry((owner.to_string(), agent.name.clone()))
        .or_insert((minute, 0));
    if slot.0 != minute {
        *slot = (minute, 0);
    }
    slot.1 += 1;
    if slot.1 > RATE_PER_MINUTE {
        return Err((StatusCode::TOO_MANY_REQUESTS, "too many requests"));
    }
    // Keyed on what was signed, not on the signature's spelling: hex case and P-256's two
    // encodings give one request several valid signatures. The path names the owner, so an
    // owner's request cannot be replayed to another.
    let request = hex::encode(Sha256::digest(
        format!("{}\n{payload}", agent.name.to_ascii_lowercase()).as_bytes(),
    ));
    inner
        .seen
        .retain(|_, seen_at| now.abs_diff(*seen_at) <= 2 * MAX_SKEW_SECS.unsigned_abs());
    if inner.seen.insert(request, at).is_some() {
        return Err((StatusCode::UNAUTHORIZED, "request already used"));
    }
    Ok(agent)
}

fn require(agent: &AgentRoute, role: &str) -> Result<(), Refusal> {
    if agent.role == role {
        Ok(())
    } else {
        Err((StatusCode::FORBIDDEN, "this key may not do that"))
    }
}

/// Names are ours to choose: lowercase letters, digits and dashes, so no path escapes.
fn plain_name(name: &str) -> Result<(), Refusal> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err((StatusCode::BAD_REQUEST, "bad name"))
    }
}

/// An owner id is 64 lowercase hex digits (a SHA-256), so no path escapes.
fn plain_owner(owner: &str) -> Result<(), Refusal> {
    let ok = owner.len() == 64
        && owner
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if ok {
        Ok(())
    } else {
        Err((StatusCode::BAD_REQUEST, "bad owner"))
    }
}

/// Where an owner's mailboxes and key list are: the top of the folder for the release owner,
/// `owners/{owner}` for the rest.
fn owner_dir(state: &RelayState, owner: &str) -> PathBuf {
    if owner == state.start {
        state.dir.clone()
    } else {
        state.dir.join("owners").join(owner)
    }
}

/// Blobs and bytes in one folder's `asks` and `answers`, dropping any older than [`KEEP_DAYS`].
fn usage(dir: &Path) -> (usize, u64) {
    let old = std::time::SystemTime::now()
        - std::time::Duration::from_secs(u64::try_from(KEEP_DAYS).unwrap_or(30) * 86_400);
    let (mut count, mut bytes) = (0, 0u64);
    for mailbox in ["asks", "answers"] {
        for entry in std::fs::read_dir(dir.join(mailbox))
            .into_iter()
            .flatten()
            .flatten()
        {
            let aged = entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| at < old);
            if aged {
                let _ = std::fs::remove_file(entry.path());
            } else {
                count += 1;
                bytes += entry.metadata().map_or(0, |m| m.len());
            }
        }
    }
    (count, bytes)
}

/// The starting owner's folder, then each other owner's.
fn folders(root: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![root.to_path_buf()];
    dirs.extend(
        std::fs::read_dir(root.join("owners"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path()),
    );
    dirs
}

/// Remove blobs past their keep, then refuse a new one if its owner is full, or the relay is.
fn make_room(state: &RelayState, dir: &Path) -> Result<(), Refusal> {
    let (count, bytes) = usage(dir);
    if count >= state.owner_blobs || bytes >= state.owner_bytes {
        return Err((StatusCode::INSUFFICIENT_STORAGE, "this owner is full"));
    }
    let (count, bytes) = folders(&state.dir)
        .into_iter()
        .map(|folder| usage(&folder))
        .fold((0, 0), |(c, b), (fc, fb)| (c + fc, b + fb));
    if count >= MAX_BLOBS || bytes >= MAX_BYTES {
        return Err((StatusCode::INSUFFICIENT_STORAGE, "the relay is full"));
    }
    Ok(())
}

fn store(path: &Path, body: &[u8]) -> Result<(), Refusal> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "could not store"))?;
    }
    let tmp = path.with_extension(format!("{}.part", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, body)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "could not store"))
}

/// `[{name, at, size}]` for a mailbox, newest last.
fn listing(dir: &Path) -> Response {
    let mut items: Vec<(String, i64, u64)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = entry.metadata().ok()?;
            if name.ends_with(".part") || !meta.is_file() {
                return None;
            }
            let at = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
            Some((name, at, meta.len()))
        })
        .collect();
    items.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    let json: Vec<_> = items
        .into_iter()
        .map(|(name, at, size)| serde_json::json!({"name": name, "at": at, "size": size}))
        .collect();
    axum::Json(json).into_response()
}

fn read_blob(path: &Path) -> Response {
    match std::fs::read(path) {
        Ok(bytes) => bytes.into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "no such blob").into_response(),
    }
}

fn refused(refusal: Refusal) -> Response {
    refusal.into_response()
}

/// The client's address for the new-owner limit: caddy appends the address it saw, so the last
/// entry of `X-Forwarded-For` is the client (earlier ones came with the request); with no
/// header, the peer itself.
fn client_ip(headers: &HeaderMap, peer: SocketAddr) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .map(|ip| ip.trim().to_string())
        .filter(|ip| !ip.is_empty())
        .unwrap_or_else(|| peer.ip().to_string())
}

/// Accept `list` for `owner`: a newer one than the held, or the first, which opens the
/// mailbox. `body` is stored as it came, so a restart checks it again.
fn accept_keys(
    state: &RelayState,
    owner: &str,
    list: &KeyList,
    body: &[u8],
    ip: &str,
) -> Result<(), Refusal> {
    let mut guard = state.lock();
    let inner = &mut *guard;
    if let Some(held) = inner.owners.get(owner) {
        if list.issued_at <= held.issued_at {
            return Err((StatusCode::CONFLICT, "an older key list than the one held"));
        }
    } else if owner != state.start {
        let day = Utc::now().timestamp() / 86_400;
        let slot = inner.opened.entry(ip.to_string()).or_insert((day, 0));
        if slot.0 != day {
            *slot = (day, 0);
        }
        if slot.1 >= state.new_owners_per_day {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "too many new owners from this address today",
            ));
        }
        slot.1 += 1;
    }
    let dir = owner_dir(state, owner);
    store(&dir.join("keys.json"), body)?;
    for mailbox in ["asks", "answers"] {
        std::fs::create_dir_all(dir.join(mailbox))
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "could not store"))?;
    }
    inner.owners.insert(owner.to_string(), Owner::of(list));
    Ok(())
}

async fn put_keys(State(state): State<RelayState>, body: Bytes) -> Response {
    let run = || -> Result<Response, Refusal> {
        let Ok(list) = serde_json::from_slice::<KeyList>(&body) else {
            return Err((StatusCode::BAD_REQUEST, "not a key list"));
        };
        if !relay::key_list_holds(&list, &state.master, &state.master_key) {
            return Err((StatusCode::UNAUTHORIZED, "the key list is not the master's"));
        }
        accept_keys(&state, &state.start, &list, &body, "")?;
        Ok(StatusCode::NO_CONTENT.into_response())
    };
    run().unwrap_or_else(refused)
}

async fn put_owner_keys(
    State(state): State<RelayState>,
    UrlPath(owner): UrlPath<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = || -> Result<Response, Refusal> {
        plain_owner(&owner)?;
        let Ok(keys) = serde_json::from_slice::<OwnerKeys>(&body) else {
            return Err((StatusCode::BAD_REQUEST, "not a key list"));
        };
        // The owner is the key: the list must be signed by the master whose key hashes to
        // the owner's id, so no one else can open or change this mailbox.
        if owner_of(&keys.master_key).as_deref() != Some(owner.as_str())
            || !relay::key_list_holds(&keys.list, &keys.list.signed_by, &keys.master_key)
        {
            return Err((StatusCode::UNAUTHORIZED, "the key list is not the owner's"));
        }
        accept_keys(
            &state,
            &owner,
            &keys.list,
            &body,
            &client_ip(&headers, peer),
        )?;
        Ok(StatusCode::NO_CONTENT.into_response())
    };
    run().unwrap_or_else(refused)
}

fn ask_put(state: &RelayState, owner: &str, writer: &str, req: Req) -> Response {
    let run = || -> Result<Response, Refusal> {
        plain_owner(owner)?;
        plain_name(writer)?;
        if req.body.len() > MAX_BLOB {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "a blob is at most 1 MB"));
        }
        let agent = authorize(state, owner, req)?;
        require(&agent, ROLE_HOME)?;
        // Each home machine replaces only its own list.
        if !agent.name.eq_ignore_ascii_case(writer) {
            return Err((StatusCode::FORBIDDEN, "a machine writes only its own asks"));
        }
        let dir = owner_dir(state, owner);
        make_room(state, &dir)?;
        store(&dir.join("asks").join(writer), req.body)?;
        Ok(StatusCode::NO_CONTENT.into_response())
    };
    run().unwrap_or_else(refused)
}

/// Listing one mailbox, for the role that reads it.
fn list_in(state: &RelayState, owner: &str, req: Req, mailbox: &str, role: &str) -> Response {
    let run = || -> Result<Response, Refusal> {
        plain_owner(owner)?;
        require(&authorize(state, owner, req)?, role)?;
        Ok(listing(&owner_dir(state, owner).join(mailbox)))
    };
    run().unwrap_or_else(refused)
}

/// One blob of a mailbox, for the role that reads it.
fn get_in(
    state: &RelayState,
    owner: &str,
    req: Req,
    mailbox: &str,
    role: &str,
    name: &str,
) -> Response {
    let run = || -> Result<Response, Refusal> {
        plain_owner(owner)?;
        plain_name(name)?;
        require(&authorize(state, owner, req)?, role)?;
        Ok(read_blob(&owner_dir(state, owner).join(mailbox).join(name)))
    };
    run().unwrap_or_else(refused)
}

fn answer_post(state: &RelayState, owner: &str, req: Req) -> Response {
    let run = || -> Result<Response, Refusal> {
        plain_owner(owner)?;
        if req.body.len() > MAX_BLOB {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "a blob is at most 1 MB"));
        }
        require(&authorize(state, owner, req)?, ROLE_PHONE)?;
        let dir = owner_dir(state, owner);
        make_room(state, &dir)?;
        let id = format!(
            "{}-{}",
            Utc::now().timestamp_millis(),
            &hex::encode(Sha256::digest(req.body))[..16]
        );
        store(&dir.join("answers").join(&id), req.body)?;
        Ok((StatusCode::CREATED, id).into_response())
    };
    run().unwrap_or_else(refused)
}

// The bare routes are the release owner's; the `/v1/o/{owner}` routes name theirs.

async fn put_ask(
    State(state): State<RelayState>,
    UrlPath(writer): UrlPath<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    ask_put(&state, &state.start, &writer, req)
}

async fn put_owner_ask(
    State(state): State<RelayState>,
    UrlPath((owner, writer)): UrlPath<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    ask_put(&state, &owner, &writer, req)
}

async fn list_asks(
    State(state): State<RelayState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    list_in(&state, &state.start, req, "asks", ROLE_PHONE)
}

async fn list_owner_asks(
    State(state): State<RelayState>,
    UrlPath(owner): UrlPath<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    list_in(&state, &owner, req, "asks", ROLE_PHONE)
}

async fn get_ask(
    State(state): State<RelayState>,
    UrlPath(writer): UrlPath<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    get_in(&state, &state.start, req, "asks", ROLE_PHONE, &writer)
}

async fn get_owner_ask(
    State(state): State<RelayState>,
    UrlPath((owner, writer)): UrlPath<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    get_in(&state, &owner, req, "asks", ROLE_PHONE, &writer)
}

async fn post_answer(
    State(state): State<RelayState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    answer_post(&state, &state.start, req)
}

async fn post_owner_answer(
    State(state): State<RelayState>,
    UrlPath(owner): UrlPath<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    answer_post(&state, &owner, req)
}

async fn list_answers(
    State(state): State<RelayState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    list_in(&state, &state.start, req, "answers", ROLE_HOME)
}

async fn list_owner_answers(
    State(state): State<RelayState>,
    UrlPath(owner): UrlPath<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    list_in(&state, &owner, req, "answers", ROLE_HOME)
}

async fn get_answer(
    State(state): State<RelayState>,
    UrlPath(id): UrlPath<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    get_in(&state, &state.start, req, "answers", ROLE_HOME, &id)
}

async fn get_owner_answer(
    State(state): State<RelayState>,
    UrlPath((owner, id)): UrlPath<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req = Req {
        method: &method,
        uri: &uri,
        headers: &headers,
        body: &body,
    };
    get_in(&state, &owner, req, "answers", ROLE_HOME, &id)
}

async fn put_app(
    State(state): State<RelayState>,
    UrlPath(file): UrlPath<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = || -> Result<Response, Refusal> {
        if !APP_FILES.contains(&file.as_str()) {
            return Err((StatusCode::NOT_FOUND, "no such app file"));
        }
        if body.len() > MAX_APP_FILE {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "the app is at most 64 MB"));
        }
        // Only the release owner's home machines put the app up.
        let req = Req {
            method: &method,
            uri: &uri,
            headers: &headers,
            body: &body,
        };
        require(&authorize(&state, &state.start, req)?, ROLE_HOME)?;
        store(&state.dir.join("app").join(&file), &body)?;
        Ok(StatusCode::NO_CONTENT.into_response())
    };
    run().unwrap_or_else(refused)
}

/// Public: Android checks the APK's own signature, and `version.json` only says what to fetch.
async fn get_app(State(state): State<RelayState>, UrlPath(file): UrlPath<String>) -> Response {
    if !APP_FILES.contains(&file.as_str()) {
        return refused((StatusCode::NOT_FOUND, "no such app file"));
    }
    read_blob(&state.dir.join("app").join(&file))
}

pub fn router(state: RelayState) -> Router {
    Router::new()
        .route("/v1/keys", put(put_keys))
        .route("/v1/asks", get(list_asks))
        .route("/v1/asks/{writer}", put(put_ask).get(get_ask))
        .route("/v1/answers", post(post_answer).get(list_answers))
        .route("/v1/answers/{id}", get(get_answer))
        .route("/v1/o/{owner}/keys", put(put_owner_keys))
        .route("/v1/o/{owner}/asks", get(list_owner_asks))
        .route(
            "/v1/o/{owner}/asks/{writer}",
            put(put_owner_ask).get(get_owner_ask),
        )
        .route(
            "/v1/o/{owner}/answers",
            post(post_owner_answer).get(list_owner_answers),
        )
        .route("/v1/o/{owner}/answers/{id}", get(get_owner_answer))
        .route(
            "/v1/app/{file}",
            put(put_app)
                .layer(DefaultBodyLimit::max(MAX_APP_FILE))
                .get(get_app),
        )
        .route("/healthz", get(|| async { "ok" }))
        // Bodies past this are refused while being read, before any handler runs.
        .layer(DefaultBodyLimit::max(MAX_BLOB))
        .with_state(state)
}

/// Serve on `addr`, behind caddy on ferryvps (which holds the TLS).
pub async fn serve(state: RelayState, addr: SocketAddr) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("relay listening on http://{addr}");
    axum::serve(
        listener,
        router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use ferryman_channel::AgentIdentity;
    use ferryman_channel::relay::{RelayKey, request_payload, sign_key_list, sign_request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    struct Fixture {
        _dir: tempfile::TempDir,
        state: RelayState,
        josh: AgentIdentity,
        beastly: AgentIdentity,
        grouchly: AgentIdentity,
        phone: AgentIdentity,
    }

    fn key(identity: &AgentIdentity, role: &str) -> RelayKey {
        RelayKey {
            name: identity.name().to_string(),
            public_key: identity.public_key_hex(),
            role: role.into(),
            encryption_key: None,
        }
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let josh = AgentIdentity::from_seed("josh", [1; 32]);
        let beastly = AgentIdentity::from_seed("beastly", [2; 32]);
        let grouchly = AgentIdentity::from_seed("grouchly", [3; 32]);
        // The phone's key is P-256 in life; the relay treats it by role, and the channel's
        // verifier tests cover the curve. An Ed25519 stand-in keeps these tests about access.
        let phone = AgentIdentity::from_seed("phone-josh", [4; 32]);
        let state = RelayState::open(dir.path(), "josh", &josh.public_key_hex()).unwrap();
        Fixture {
            _dir: dir,
            state,
            josh,
            beastly,
            grouchly,
            phone,
        }
    }

    async fn send(
        state: &RelayState,
        method: &str,
        path: &str,
        body: &[u8],
        headers: &[(&str, String)],
    ) -> (StatusCode, Vec<u8>) {
        let mut builder = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            builder = builder.header(*name, value);
        }
        let mut request = builder.body(Body::from(body.to_vec())).unwrap();
        // What `serve` adds: the peer's address, for the new-owner limit.
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 4000))));
        let response = router(state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, bytes.to_vec())
    }

    async fn signed(
        state: &RelayState,
        who: &AgentIdentity,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> (StatusCode, Vec<u8>) {
        let headers = sign_request(who, method, path, body);
        send(state, method, path, body, &headers).await
    }

    async fn admit(f: &Fixture) {
        let list = sign_key_list(
            &f.josh,
            vec![
                key(&f.beastly, ROLE_HOME),
                key(&f.grouchly, ROLE_HOME),
                key(&f.phone, ROLE_PHONE),
            ],
        );
        let body = serde_json::to_vec(&list).unwrap();
        assert_eq!(
            send(&f.state, "PUT", "/v1/keys", &body, &[]).await.0,
            StatusCode::NO_CONTENT
        );
    }

    /// An owner's `keys` PUT: `signer` signs the list, and the body claims `claimed` as the
    /// master's public key.
    fn keys_body(signer: &AgentIdentity, claimed: &str, keys: Vec<RelayKey>) -> Vec<u8> {
        let mut body = serde_json::to_value(sign_key_list(signer, keys)).unwrap();
        body["master_key"] = serde_json::json!(claimed);
        serde_json::to_vec(&body).unwrap()
    }

    fn owner_body(master: &AgentIdentity, keys: Vec<RelayKey>) -> Vec<u8> {
        keys_body(master, &master.public_key_hex(), keys)
    }

    #[tokio::test]
    async fn home_writes_asks_the_phone_reads_them_and_answers_go_back() {
        let f = fixture();
        admit(&f).await;
        let s = &f.state;
        assert_eq!(
            signed(s, &f.beastly, "PUT", "/v1/asks/beastly", b"sealed asks")
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        let (status, list) = signed(s, &f.phone, "GET", "/v1/asks", b"").await;
        assert_eq!(status, StatusCode::OK);
        assert!(String::from_utf8(list).unwrap().contains("\"beastly\""));
        let (status, blob) = signed(s, &f.phone, "GET", "/v1/asks/beastly", b"").await;
        assert_eq!(
            (status, blob.as_slice()),
            (StatusCode::OK, &b"sealed asks"[..])
        );

        let (status, id) = signed(s, &f.phone, "POST", "/v1/answers", b"sealed answer").await;
        assert_eq!(status, StatusCode::CREATED);
        let id = String::from_utf8(id).unwrap();
        let (status, list) = signed(s, &f.grouchly, "GET", "/v1/answers", b"").await;
        assert_eq!(status, StatusCode::OK);
        assert!(String::from_utf8(list).unwrap().contains(&id));
        let (status, blob) = signed(s, &f.grouchly, "GET", &format!("/v1/answers/{id}"), b"").await;
        assert_eq!(
            (status, blob.as_slice()),
            (StatusCode::OK, &b"sealed answer"[..])
        );

        // The app is public to read, home-only to write.
        assert_eq!(
            signed(s, &f.beastly, "PUT", "/v1/app/version.json", b"{}")
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            send(s, "GET", "/v1/app/version.json", b"", &[]).await,
            (StatusCode::OK, b"{}".to_vec())
        );
        assert_eq!(
            signed(s, &f.phone, "PUT", "/v1/app/ferryman.apk", b"x")
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(s, "GET", "/v1/app/keys.json", b"", &[]).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn every_request_is_refused_unless_signed_now_once_by_an_admitted_key_in_its_role() {
        let f = fixture();
        let s = &f.state;
        // Before any key list, nobody is admitted.
        assert_eq!(
            signed(s, &f.beastly, "PUT", "/v1/asks/beastly", b"a")
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        admit(&f).await;

        // Unsigned.
        assert_eq!(
            send(s, "GET", "/v1/asks", b"", &[]).await.0,
            StatusCode::UNAUTHORIZED
        );
        // Unknown key, and a known name signed with the wrong key.
        let stranger = AgentIdentity::from_seed("stranger", [9; 32]);
        assert_eq!(
            signed(s, &stranger, "GET", "/v1/asks", b"").await.0,
            StatusCode::UNAUTHORIZED
        );
        let impostor = AgentIdentity::from_seed("beastly", [9; 32]);
        assert_eq!(
            signed(s, &impostor, "PUT", "/v1/asks/beastly", b"a")
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        // Signed for one body, sent with another.
        let headers = sign_request(&f.beastly, "PUT", "/v1/asks/beastly", b"a");
        assert_eq!(
            send(s, "PUT", "/v1/asks/beastly", b"b", &headers).await.0,
            StatusCode::UNAUTHORIZED
        );
        // Signed for one path, sent to another.
        let headers = sign_request(&f.phone, "GET", "/v1/asks/beastly", b"");
        assert_eq!(
            send(s, "GET", "/v1/asks/grouchly", b"", &headers).await.0,
            StatusCode::UNAUTHORIZED
        );
        // Too old.
        let at = Utc::now().timestamp() - MAX_SKEW_SECS - 5;
        let stale = f
            .phone
            .sign_bytes(request_payload("GET", "/v1/asks", b"", at).as_bytes());
        let headers = [
            (HEADER_BY, "phone-josh".to_string()),
            (HEADER_AT, at.to_string()),
            (HEADER_SIGNATURE, stale),
        ];
        assert_eq!(
            send(s, "GET", "/v1/asks", b"", &headers).await.0,
            StatusCode::UNAUTHORIZED
        );
        // A replay of a request that was accepted.
        let headers = sign_request(&f.phone, "POST", "/v1/answers", b"yes");
        assert_eq!(
            send(s, "POST", "/v1/answers", b"yes", &headers).await.0,
            StatusCode::CREATED
        );
        assert_eq!(
            send(s, "POST", "/v1/answers", b"yes", &headers).await.0,
            StatusCode::UNAUTHORIZED
        );
        // ...and of the same request with its signature spelled in capitals.
        let mut loud = headers.clone();
        loud[2].1 = loud[2].1.to_ascii_uppercase();
        assert_eq!(
            send(s, "POST", "/v1/answers", b"yes", &loud).await.0,
            StatusCode::UNAUTHORIZED
        );

        // Roles: the phone cannot write asks; a machine cannot answer or read another's slot
        // as its own; the phone cannot read answers.
        assert_eq!(
            signed(s, &f.phone, "PUT", "/v1/asks/phone-josh", b"a")
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            signed(s, &f.beastly, "POST", "/v1/answers", b"yes").await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            signed(s, &f.beastly, "PUT", "/v1/asks/grouchly", b"a")
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            signed(s, &f.phone, "GET", "/v1/answers", b"").await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            signed(s, &f.grouchly, "GET", "/v1/asks", b"").await.0,
            StatusCode::FORBIDDEN
        );

        // Names that would leave the mailbox.
        assert_eq!(
            signed(s, &f.grouchly, "GET", "/v1/answers/..", b"").await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            signed(s, &f.grouchly, "GET", "/v1/answers/a%2F..%2Fkeys.json", b"")
                .await
                .0,
            StatusCode::BAD_REQUEST
        );

        // Too big.
        let big = vec![0u8; MAX_BLOB + 1];
        assert_eq!(
            signed(s, &f.phone, "POST", "/v1/answers", &big).await.0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[tokio::test]
    async fn only_a_newer_master_signed_key_list_changes_who_may_write() {
        let f = fixture();
        let s = &f.state;
        admit(&f).await;
        let first: KeyList =
            serde_json::from_slice(&std::fs::read(f.state.dir.join("keys.json")).unwrap()).unwrap();

        // Not the master's.
        let forged = sign_key_list(&f.beastly, vec![key(&f.beastly, ROLE_HOME)]);
        let body = serde_json::to_vec(&forged).unwrap();
        assert_eq!(
            send(s, "PUT", "/v1/keys", &body, &[]).await.0,
            StatusCode::UNAUTHORIZED
        );

        // The phone is revoked: a newer list without it.
        let revoked = sign_key_list(&f.josh, vec![key(&f.beastly, ROLE_HOME)]);
        let body = serde_json::to_vec(&revoked).unwrap();
        assert_eq!(
            send(s, "PUT", "/v1/keys", &body, &[]).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            signed(s, &f.phone, "POST", "/v1/answers", b"yes").await.0,
            StatusCode::UNAUTHORIZED
        );

        // Replaying the old list does not bring it back.
        let body = serde_json::to_vec(&first).unwrap();
        assert_eq!(
            send(s, "PUT", "/v1/keys", &body, &[]).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            signed(s, &f.phone, "POST", "/v1/answers", b"yes").await.0,
            StatusCode::UNAUTHORIZED
        );

        // A restart reads the held list back, and still checks it.
        let again = RelayState::open(&f.state.dir, "josh", &f.josh.public_key_hex()).unwrap();
        assert_eq!(
            signed(&again, &f.beastly, "PUT", "/v1/asks/beastly", b"a")
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            signed(&again, &f.phone, "POST", "/v1/answers", b"yes")
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        // A held list that does not verify stops the relay instead of starting it empty.
        let other_master = AgentIdentity::from_seed("josh", [8; 32]);
        assert!(RelayState::open(&f.state.dir, "josh", &other_master.public_key_hex()).is_err());
    }

    #[tokio::test]
    async fn a_key_is_held_to_its_rate() {
        let f = fixture();
        admit(&f).await;
        let minute = Utc::now().timestamp() / 60;
        for _ in 0..RATE_PER_MINUTE {
            // Distinct requests: the path's query makes each signature new.
            let path = format!("/v1/asks?n={}", uuid::Uuid::new_v4());
            assert_eq!(
                signed(&f.state, &f.phone, "GET", &path, b"").await.0,
                StatusCode::OK
            );
        }
        let last = signed(&f.state, &f.phone, "GET", "/v1/asks?n=last", b"")
            .await
            .0;
        // On a loaded machine the minute may turn over mid-loop and the count restart, which
        // is right; the limit is only checked when it did not.
        if Utc::now().timestamp() / 60 == minute {
            assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
        }
    }

    #[tokio::test]
    async fn an_owner_opens_its_own_mailbox_and_survives_a_restart() {
        let f = fixture();
        admit(&f).await;
        let s = &f.state;
        let ruth = AgentIdentity::from_seed("ruth", [5; 32]);
        let ruth_box = AgentIdentity::from_seed("ruth-box", [6; 32]);
        let ruth_phone = AgentIdentity::from_seed("ruth-phone", [7; 32]);
        let ruth_owner = owner_of(&ruth.public_key_hex()).unwrap();
        let keys_path = format!("/v1/o/{ruth_owner}/keys");
        let body = owner_body(
            &ruth,
            vec![key(&ruth_box, ROLE_HOME), key(&ruth_phone, ROLE_PHONE)],
        );
        assert_eq!(
            send(s, "PUT", &keys_path, &body, &[]).await.0,
            StatusCode::NO_CONTENT
        );

        let asks = format!("/v1/o/{ruth_owner}/asks/ruth-box");
        assert_eq!(
            signed(s, &ruth_box, "PUT", &asks, b"ruth asks").await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            signed(s, &ruth_phone, "GET", &asks, b"").await,
            (StatusCode::OK, b"ruth asks".to_vec())
        );
        // Josh's bare routes never show ruth's mailbox, and ruth's keys open none of Josh's.
        let (_, josh_asks) = signed(s, &f.phone, "GET", "/v1/asks", b"").await;
        assert!(!String::from_utf8(josh_asks).unwrap().contains("ruth-box"));
        let (_, ruth_asks) = signed(
            s,
            &ruth_phone,
            "GET",
            &format!("/v1/o/{ruth_owner}/asks"),
            b"",
        )
        .await;
        assert!(
            String::from_utf8(ruth_asks)
                .unwrap()
                .contains("\"ruth-box\"")
        );

        // Ruth's mailbox outlives a restart, and is still checked.
        let again = RelayState::open(&f.state.dir, "josh", &f.josh.public_key_hex()).unwrap();
        assert_eq!(
            signed(&again, &ruth_phone, "GET", &asks, b"").await.0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn no_other_owner_reads_writes_lists_or_replaces_an_owners_mailbox() {
        let f = fixture();
        admit(&f).await;
        let s = &f.state;
        let ruth = AgentIdentity::from_seed("ruth", [5; 32]);
        let ruth_box = AgentIdentity::from_seed("ruth-box", [6; 32]);
        let ruth_owner = owner_of(&ruth.public_key_hex()).unwrap();
        let ruth_keys = owner_body(&ruth, vec![key(&ruth_box, ROLE_HOME)]);
        assert_eq!(
            send(
                s,
                "PUT",
                &format!("/v1/o/{ruth_owner}/keys"),
                &ruth_keys,
                &[]
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );

        // Josh's phone and home machines, against ruth's mailboxes.
        let josh_owner = owner_of(&f.josh.public_key_hex()).unwrap();
        let ruth_asks = format!("/v1/o/{ruth_owner}/asks/ruth-box");
        assert_eq!(
            signed(s, &f.phone, "GET", &format!("/v1/o/{ruth_owner}/asks"), b"")
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            signed(s, &f.beastly, "PUT", &ruth_asks, b"mine").await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            signed(
                s,
                &f.phone,
                "POST",
                &format!("/v1/o/{ruth_owner}/answers"),
                b"yes"
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        // Ruth's keys against Josh's mailboxes, and Josh's answer read by ruth.
        let (_, answer) = signed(s, &f.phone, "POST", "/v1/answers", b"josh's answer").await;
        let id = String::from_utf8(answer).unwrap();
        assert_eq!(
            signed(
                s,
                &ruth_box,
                "GET",
                &format!("/v1/o/{josh_owner}/answers/{id}"),
                b""
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            signed(
                s,
                &ruth_box,
                "GET",
                &format!("/v1/o/{josh_owner}/answers"),
                b""
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            signed(s, &ruth_box, "GET", "/v1/answers", b"").await.0,
            StatusCode::UNAUTHORIZED
        );
        // Ruth cannot replace Josh's keys with her own, nor open his mailbox with hers.
        let claim = owner_body(&ruth, vec![key(&ruth_box, ROLE_HOME)]);
        assert_eq!(
            send(s, "PUT", &format!("/v1/o/{josh_owner}/keys"), &claim, &[])
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        // Nor ruth's home PUT her own asks under Josh's owner, nor the app.
        assert_eq!(
            signed(
                s,
                &ruth_box,
                "PUT",
                &format!("/v1/o/{josh_owner}/asks/ruth-box"),
                b"x"
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            signed(s, &ruth_box, "PUT", "/v1/app/version.json", b"{}")
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );

        // Ruth's mailbox still holds what she wrote, and Josh's still works.
        assert_eq!(
            signed(s, &ruth_box, "PUT", &ruth_asks, b"ruth").await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            signed(s, &f.phone, "GET", "/v1/asks", b"").await.0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn an_owner_cannot_open_a_mailbox_with_a_list_signed_by_another_key() {
        let f = fixture();
        let s = &f.state;
        let ruth = AgentIdentity::from_seed("ruth", [5; 32]);
        let ruth_owner = owner_of(&ruth.public_key_hex()).unwrap();
        let stranger = AgentIdentity::from_seed("stranger", [9; 32]);
        let path = format!("/v1/o/{ruth_owner}/keys");
        let box_key = [key(&f.beastly, ROLE_HOME)];

        // Signed by a stranger, claiming ruth's key: the signature does not hold.
        let body = keys_body(&stranger, &ruth.public_key_hex(), box_key.to_vec());
        assert_eq!(
            send(s, "PUT", &path, &body, &[]).await.0,
            StatusCode::UNAUTHORIZED
        );
        // Signed by a stranger, claiming the stranger's own key: it is not ruth's owner id.
        let body = keys_body(&stranger, &stranger.public_key_hex(), box_key.to_vec());
        assert_eq!(
            send(s, "PUT", &path, &body, &[]).await.0,
            StatusCode::UNAUTHORIZED
        );
        // Not a key at all.
        let body = keys_body(&stranger, "not-a-key", box_key.to_vec());
        assert_eq!(
            send(s, "PUT", &path, &body, &[]).await.0,
            StatusCode::UNAUTHORIZED
        );
        // Nothing opened.
        assert_eq!(
            signed(
                s,
                &f.beastly,
                "PUT",
                &format!("/v1/o/{ruth_owner}/asks/beastly"),
                b"a"
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        // A bad owner id never reaches a folder.
        assert_eq!(
            send(s, "PUT", "/v1/o/..%2Fkeys/keys", &[], &[]).await.0,
            StatusCode::BAD_REQUEST
        );

        // Ruth's own list opens it, and a later one must be newer.
        let first = owner_body(&ruth, vec![key(&f.beastly, ROLE_HOME)]);
        assert_eq!(
            send(s, "PUT", &path, &first, &[]).await.0,
            StatusCode::NO_CONTENT
        );
        let older: OwnerKeys = serde_json::from_slice(&first).unwrap();
        let again = owner_body(&ruth, vec![key(&f.beastly, ROLE_HOME)]);
        assert_eq!(
            send(s, "PUT", &path, &again, &[]).await.0,
            StatusCode::NO_CONTENT
        );
        // Replaying the first list is refused, and a stranger's list cannot replace it.
        let replay = serde_json::to_vec(&serde_json::json!({
            "master_key": older.master_key,
            "keys": older.list.keys,
            "issued_at": older.list.issued_at,
            "signed_by": older.list.signed_by,
            "signature": older.list.signature,
        }))
        .unwrap();
        assert_eq!(
            send(s, "PUT", &path, &replay, &[]).await.0,
            StatusCode::CONFLICT
        );
        let swap = keys_body(&stranger, &ruth.public_key_hex(), box_key.to_vec());
        assert_eq!(
            send(s, "PUT", &path, &swap, &[]).await.0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn a_full_owner_is_refused_and_leaves_the_others_alone() {
        let mut f = fixture();
        f.state.owner_blobs = 2;
        admit(&f).await;
        let s = &f.state;
        let ruth = AgentIdentity::from_seed("ruth", [5; 32]);
        let ruth_phone = AgentIdentity::from_seed("ruth-phone", [7; 32]);
        let ruth_owner = owner_of(&ruth.public_key_hex()).unwrap();
        let body = owner_body(&ruth, vec![key(&ruth_phone, ROLE_PHONE)]);
        assert_eq!(
            send(s, "PUT", &format!("/v1/o/{ruth_owner}/keys"), &body, &[])
                .await
                .0,
            StatusCode::NO_CONTENT
        );

        let answers = format!("/v1/o/{ruth_owner}/answers");
        for n in 0..2 {
            let (status, _) = signed(
                s,
                &ruth_phone,
                "POST",
                &answers,
                format!("ruth {n}").as_bytes(),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
        }
        assert_eq!(
            signed(s, &ruth_phone, "POST", &answers, b"one too many")
                .await
                .0,
            StatusCode::INSUFFICIENT_STORAGE
        );
        // Josh's bare routes still take answers and list them.
        assert_eq!(
            signed(s, &f.phone, "POST", "/v1/answers", b"josh").await.0,
            StatusCode::CREATED
        );
        assert_eq!(
            signed(s, &f.grouchly, "GET", "/v1/answers", b"").await.0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_client_address_opens_only_so_many_new_owners_a_day() {
        let mut f = fixture();
        f.state.new_owners_per_day = 1;
        admit(&f).await;
        let s = &f.state;
        let owners: Vec<AgentIdentity> = (0..3)
            .map(|n| AgentIdentity::from_seed(&format!("owner-{n}"), [20 + n as u8; 32]))
            .collect();
        let open = |who: &AgentIdentity, xff: &str| {
            let path = format!("/v1/o/{}/keys", owner_of(&who.public_key_hex()).unwrap());
            let body = owner_body(who, vec![key(&f.phone, ROLE_PHONE)]);
            let headers = [("x-forwarded-for", xff.to_string())];
            async move { send(s, "PUT", &path, &body, &headers).await.0 }
        };
        // The address caddy appended is the last one; what came before it is the client's word.
        assert_eq!(
            open(&owners[0], "1.2.3.4, 203.0.113.7").await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            open(&owners[1], "203.0.113.7").await,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            open(&owners[2], "198.51.100.9").await,
            StatusCode::NO_CONTENT
        );
        // The refused owner was not opened.
        let refused_path = format!(
            "/v1/o/{}/asks",
            owner_of(&owners[1].public_key_hex()).unwrap()
        );
        assert_eq!(
            signed(s, &owners[1], "GET", &refused_path, b"").await.0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn only_the_release_owner_puts_the_app_up() {
        let f = fixture();
        admit(&f).await;
        let s = &f.state;
        let ruth = AgentIdentity::from_seed("ruth", [5; 32]);
        let ruth_box = AgentIdentity::from_seed("ruth-box", [6; 32]);
        let ruth_owner = owner_of(&ruth.public_key_hex()).unwrap();
        let body = owner_body(&ruth, vec![key(&ruth_box, ROLE_HOME)]);
        assert_eq!(
            send(s, "PUT", &format!("/v1/o/{ruth_owner}/keys"), &body, &[])
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            signed(s, &ruth_box, "PUT", "/v1/app/version.json", b"{}")
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            signed(s, &f.beastly, "PUT", "/v1/app/version.json", b"{}")
                .await
                .0,
            StatusCode::NO_CONTENT
        );
    }
}
