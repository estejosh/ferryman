//! `ferry relay serve`: the mailbox on ferryvps that lets the phone approve with both home
//! machines off (ADR 0039). It stores opaque blobs and nothing else:
//!
//! | Mailbox   | Written by     | Read by        |
//! |-----------|----------------|----------------|
//! | `asks`    | home machines  | the phone      |
//! | `answers` | the phone      | home machines  |
//! | `app`     | home machines  | anyone         |
//!
//! Every request but an `app` download is signed by a key on the master-signed key list
//! (see [`ferryman_channel::relay`]); the time must be within five minutes and a signature
//! is accepted once. Blobs are at most 1 MB (the app 64 MB), 10,000 at most, 30 days.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use chrono::Utc;
use ferryman_channel::relay::{
    self, HEADER_AT, HEADER_BY, HEADER_SIGNATURE, KeyList, MAX_SKEW_SECS, ROLE_HOME, ROLE_PHONE,
};
use ferryman_channel::{AgentRoute, SignatureCheck};
use sha2::{Digest, Sha256};

pub const MAX_BLOB: usize = 1024 * 1024;
pub const MAX_APP_FILE: usize = 64 * 1024 * 1024;
pub const MAX_BLOBS: usize = 10_000;
/// And at most this many bytes of them: 10,000 full blobs would be 10 GB on a small VPS.
pub const MAX_BYTES: u64 = 1024 * 1024 * 1024;
pub const KEEP_DAYS: i64 = 30;
/// Requests a minute per key. The phone polls every 15 minutes and a home machine syncs
/// once a minute with a handful of requests, so this only stops a runaway or a thief.
pub const RATE_PER_MINUTE: u32 = 60;
/// The only files the `app` mailbox holds.
pub const APP_FILES: &[&str] = &["version.json", "ferryman.apk"];
const MAILBOXES: &[&str] = &["asks", "answers", "app"];

struct Inner {
    roster: Vec<AgentRoute>,
    issued_at: Option<chrono::DateTime<Utc>>,
    /// Signatures already accepted, with their time, so a captured request cannot be sent
    /// again inside the five-minute window.
    seen: HashMap<String, i64>,
    /// Per key: the minute and how many requests in it.
    rate: HashMap<String, (i64, u32)>,
    storage: Arc<Mutex<()>>,
}

#[derive(Clone)]
pub struct RelayState {
    dir: PathBuf,
    master: String,
    master_key: String,
    inner: Arc<Mutex<Inner>>,
}

impl RelayState {
    /// A relay keeping its blobs under `dir`, accepting key lists signed by `master`
    /// (name) with `master_key` (Ed25519, hex).
    pub fn open(dir: &Path, master: &str, master_key: &str) -> Result<Self> {
        if hex::decode(master_key).map(|k| k.len()) != Ok(32) {
            bail!("the master key must be an Ed25519 public key in hex (64 characters)");
        }
        for mailbox in MAILBOXES {
            std::fs::create_dir_all(dir.join(mailbox))
                .with_context(|| format!("create {}", dir.join(mailbox).display()))?;
        }
        let state = Self {
            dir: dir.to_path_buf(),
            master: master.to_string(),
            master_key: master_key.to_string(),
            inner: Arc::new(Mutex::new(Inner {
                roster: Vec::new(),
                issued_at: None,
                seen: HashMap::new(),
                rate: HashMap::new(),
                storage: Arc::new(Mutex::new(())),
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
            let mut inner = state.lock();
            inner.roster = relay::roster_of(&list);
            inner.issued_at = Some(list.issued_at);
        }
        Ok(state)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

type Refusal = (StatusCode, &'static str);

/// Check a request's signature, time, freshness and rate; the signer's roster entry.
fn authorize(
    state: &RelayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<AgentRoute, Refusal> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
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
    let path = uri.path_and_query().map_or(uri.path(), |p| p.as_str());
    let payload = relay::request_payload(method.as_str(), path, body, at);
    // Verified outside the lock, so a flood of bad signatures does not queue good requests.
    let roster = state.lock().roster.clone();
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
    let slot = inner.rate.entry(agent.name.clone()).or_insert((minute, 0));
    if slot.0 != minute {
        *slot = (minute, 0);
    }
    slot.1 += 1;
    if slot.1 > RATE_PER_MINUTE {
        return Err((StatusCode::TOO_MANY_REQUESTS, "too many requests"));
    }
    // Keyed on what was signed, not on the signature's spelling: hex case and P-256's two
    // encodings give one request several valid signatures.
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

/// Remove blobs older than [`KEEP_DAYS`], then refuse a new one if the relay is full.
fn make_room(dir: &Path) -> Result<(), Refusal> {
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
    if count >= MAX_BLOBS || bytes >= MAX_BYTES {
        return Err((StatusCode::INSUFFICIENT_STORAGE, "the relay is full"));
    }
    Ok(())
}

fn store(path: &Path, body: &[u8]) -> Result<(), Refusal> {
    let tmp = path.with_extension(format!("{}.part", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, body)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "could not store"))
}

/// `[{name, at, size}]` for a mailbox, newest last.
fn expired(meta: &std::fs::Metadata) -> bool {
    meta.modified()
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age >= std::time::Duration::from_secs(KEEP_DAYS as u64 * 86_400))
}

fn listing(dir: &Path) -> Response {
    let mut items: Vec<(String, i64, u64)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = entry.metadata().ok()?;
            if name.ends_with(".part") || !meta.is_file() || expired(&meta) {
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
    if path.metadata().is_ok_and(|meta| expired(&meta)) {
        return (StatusCode::NOT_FOUND, "no such blob").into_response();
    }
    match std::fs::read(path) {
        Ok(bytes) => bytes.into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "no such blob").into_response(),
    }
}

fn refused(refusal: Refusal) -> Response {
    refusal.into_response()
}

async fn put_keys(State(state): State<RelayState>, body: Bytes) -> Response {
    let Ok(list) = serde_json::from_slice::<KeyList>(&body) else {
        return refused((StatusCode::BAD_REQUEST, "not a key list"));
    };
    if !relay::key_list_holds(&list, &state.master, &state.master_key) {
        return refused((StatusCode::UNAUTHORIZED, "the key list is not the master's"));
    }
    let mut inner = state.lock();
    if inner.issued_at.is_some_and(|held| list.issued_at <= held) {
        return refused((StatusCode::CONFLICT, "an older key list than the one held"));
    }
    if let Err(refusal) = store(&state.dir.join("keys.json"), &body) {
        return refused(refusal);
    }
    inner.roster = relay::roster_of(&list);
    inner.issued_at = Some(list.issued_at);
    StatusCode::NO_CONTENT.into_response()
}

async fn put_ask(
    State(state): State<RelayState>,
    UrlPath(writer): UrlPath<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = || -> Result<Response, Refusal> {
        plain_name(&writer)?;
        if body.len() > MAX_BLOB {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "a blob is at most 1 MB"));
        }
        let agent = authorize(&state, &method, &uri, &headers, &body)?;
        require(&agent, ROLE_HOME)?;
        // Each home machine replaces only its own list.
        if !agent.name.eq_ignore_ascii_case(&writer) {
            return Err((StatusCode::FORBIDDEN, "a machine writes only its own asks"));
        }
        let storage = state.lock().storage.clone();
        let _guard = storage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        make_room(&state.dir)?;
        store(&state.dir.join("asks").join(&writer), &body)?;
        Ok(StatusCode::NO_CONTENT.into_response())
    };
    run().unwrap_or_else(refused)
}

async fn list_asks(
    State(state): State<RelayState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let run = || -> Result<Response, Refusal> {
        require(
            &authorize(&state, &method, &uri, &headers, &[])?,
            ROLE_PHONE,
        )?;
        Ok(listing(&state.dir.join("asks")))
    };
    run().unwrap_or_else(refused)
}

async fn get_ask(
    State(state): State<RelayState>,
    UrlPath(writer): UrlPath<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let run = || -> Result<Response, Refusal> {
        plain_name(&writer)?;
        require(
            &authorize(&state, &method, &uri, &headers, &[])?,
            ROLE_PHONE,
        )?;
        Ok(read_blob(&state.dir.join("asks").join(&writer)))
    };
    run().unwrap_or_else(refused)
}

async fn post_answer(
    State(state): State<RelayState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = || -> Result<Response, Refusal> {
        if body.len() > MAX_BLOB {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "a blob is at most 1 MB"));
        }
        let agent = authorize(&state, &method, &uri, &headers, &body)?;
        require(&agent, ROLE_PHONE)?;
        let storage = state.lock().storage.clone();
        let _guard = storage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        make_room(&state.dir)?;
        let id = format!(
            "{}-{}",
            Utc::now().timestamp_millis(),
            &hex::encode(Sha256::digest(&body))[..16]
        );
        store(&state.dir.join("answers").join(&id), &body)?;
        Ok((StatusCode::CREATED, id).into_response())
    };
    run().unwrap_or_else(refused)
}

async fn list_answers(
    State(state): State<RelayState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let run = || -> Result<Response, Refusal> {
        require(&authorize(&state, &method, &uri, &headers, &[])?, ROLE_HOME)?;
        Ok(listing(&state.dir.join("answers")))
    };
    run().unwrap_or_else(refused)
}

async fn get_answer(
    State(state): State<RelayState>,
    UrlPath(id): UrlPath<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let run = || -> Result<Response, Refusal> {
        plain_name(&id)?;
        require(&authorize(&state, &method, &uri, &headers, &[])?, ROLE_HOME)?;
        Ok(read_blob(&state.dir.join("answers").join(&id)))
    };
    run().unwrap_or_else(refused)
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
        require(
            &authorize(&state, &method, &uri, &headers, &body)?,
            ROLE_HOME,
        )?;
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
    match std::fs::read(state.dir.join("app").join(&file)) {
        Ok(bytes) => bytes.into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "no such blob").into_response(),
    }
}

pub fn router(state: RelayState) -> Router {
    Router::new()
        .route("/v1/keys", put(put_keys))
        .route("/v1/asks", get(list_asks))
        .route("/v1/asks/{writer}", put(put_ask).get(get_ask))
        .route("/v1/answers", post(post_answer).get(list_answers))
        .route("/v1/answers/{id}", get(get_answer))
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
pub async fn serve(state: RelayState, addr: std::net::SocketAddr) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let cleanup = state.clone();
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            timer.tick().await;
            let storage = cleanup.lock().storage.clone();
            let _guard = storage
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Also runs when no one writes, so old ciphertext does not persist indefinitely.
            let _ = make_room(&cleanup.dir);
        }
    });
    tracing::info!("relay listening on http://{addr}");
    axum::serve(listener, router(state)).await?;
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
        let response = router(state.clone())
            .oneshot(builder.body(Body::from(body.to_vec())).unwrap())
            .await
            .unwrap();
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
        // Seed the current window immediately before the request; no wall-clock loop can
        // silently skip the assertion when a minute rolls over.
        let now = Utc::now().timestamp();
        f.state
            .lock()
            .rate
            .insert(f.phone.name().to_string(), (now / 60, RATE_PER_MINUTE));
        let result = authorize(
            &f.state,
            &Method::GET,
            &"/v1/asks".parse().unwrap(),
            &sign_request(&f.phone, "GET", "/v1/asks", b"")
                .into_iter()
                .map(|(k, v)| {
                    (
                        axum::http::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                        v.parse().unwrap(),
                    )
                })
                .collect(),
            b"",
        );
        assert_eq!(result.unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn full_mailbox_refuses_and_expired_blobs_are_not_readable() {
        let f = fixture();
        admit(&f).await;
        let dir = f.state.dir.join("answers");
        let old = dir.join("old");
        std::fs::write(&old, b"expired").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&old).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(
            std::time::SystemTime::now()
                - std::time::Duration::from_secs((KEEP_DAYS as u64 + 1) * 86_400),
        ))
        .unwrap();
        assert_eq!(
            signed(&f.state, &f.beastly, "GET", "/v1/answers/old", b"")
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let (_, list) = signed(&f.state, &f.beastly, "GET", "/v1/answers", b"").await;
        assert!(!String::from_utf8(list).unwrap().contains("old"));
        for n in 0..MAX_BLOBS {
            std::fs::write(dir.join(format!("{n}")), b"").unwrap();
        }
        assert_eq!(
            signed(&f.state, &f.phone, "POST", "/v1/answers", b"new")
                .await
                .0,
            StatusCode::INSUFFICIENT_STORAGE
        );
        assert!(!old.exists());
    }
}
