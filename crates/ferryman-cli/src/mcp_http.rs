//! `ferry mcp serve --http`: MCP over Streamable HTTP with its own authorization server
//! (ADR 0031, revised 2026-10-25: login and MCP live on the user's own machine).
//!
//! One process, one `/mcp` endpoint, plus the OAuth endpoints a cloud app needs
//! (`/.well-known/*`, `/register`, `/authorize`, `/token`). The listener is plain HTTP:
//! put it behind TLS (the edge/ACME step, or a tunnel you control). It answers only to the
//! one `Host` named by `--public-url`, and every `/mcp` request is checked for a live
//! access token for that exact resource before its body is read.
//!
//! A person says yes to an app in one of two ways: one tap on Telegram ("Send approval to
//! my phone", [`crate::mcp_approval`]), or a pairing code from the dashboard, `ferry pair`
//! or `ferry mcp pair` ([`ferryman_channel::mcp_pairing`]). No token is issued before that.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use serde_json::{Value, json};

use crate::mcp::{HTTP_PROTOCOLS, MAX_LINE_BYTES, Server, handle_line};
use crate::mcp_agent::RouteSource;
use crate::mcp_approval::{self as approval, Approvals, Poll, Tap};
use crate::mcp_oauth::{self as oauth, CodeCheck, CodeRequest, OAuthError, Store};
use crate::mcp_telegram::{self as telegram, Notifier};

/// What `--http` was started with.
#[derive(Clone, Debug)]
pub struct HttpOptions {
    pub addr: SocketAddr,
    /// `--public-url`: where the app reaches this server, through whatever TLS sits in front.
    pub public_url: Option<String>,
    /// Where tokens and pairing codes are kept. Defaults to the machine state directory.
    pub state_dir: Option<PathBuf>,
}

/// Request bodies other than `/mcp` are tiny forms and JSON.
const SMALL_BODY: usize = 16 * 1024;

/// The fixed names this server answers to.
#[derive(Clone, Debug)]
pub struct Config {
    /// `https://mcp.example.com`: the issuer.
    pub origin: String,
    /// `https://mcp.example.com/mcp`: the connector URL and the OAuth resource.
    pub resource: String,
    /// The only `Host` header accepted.
    pub host: String,
    /// The agent identity every app is bound to. Empty means each paired app makes its own
    /// (`<app>-<machine>`, a Worker) when it is paired.
    pub agent: String,
    pub state_dir: PathBuf,
}

impl Config {
    pub fn new(
        addr: SocketAddr,
        public_url: Option<&str>,
        agent: &str,
        state_dir: PathBuf,
    ) -> Result<Self> {
        let raw = match public_url {
            Some(url) => url.to_string(),
            None if addr.ip().is_loopback() => format!("http://{addr}"),
            None => bail!("--public-url is required when --http is not a loopback address"),
        };
        let url = url::Url::parse(&raw).context("--public-url is not a URL")?;
        let loopback = match url.host() {
            Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
        if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
            bail!("--public-url must be https (plain http only for a loopback address)");
        }
        if url.query().is_some()
            || url.fragment().is_some()
            || !matches!(url.path(), "" | "/" | "/mcp")
        {
            bail!("--public-url is the site, like https://mcp.example.com (or ending /mcp)");
        }
        let name = url.host_str().context("--public-url has no host")?;
        let host = match url.port() {
            Some(port) => format!("{name}:{port}"),
            None => name.to_string(),
        }
        .to_ascii_lowercase();
        let origin = format!("{}://{host}", url.scheme());
        Ok(Self {
            resource: format!("{origin}/mcp"),
            origin,
            host,
            agent: ferryman_channel::canonical_agent_name(agent),
            state_dir,
        })
    }

    /// Each paired app gets an identity of its own.
    #[must_use]
    pub fn per_app(&self) -> bool {
        self.agent.is_empty()
    }

    fn prm_url(&self) -> String {
        format!("{}/.well-known/oauth-protected-resource/mcp", self.origin)
    }
}

/// The machine-local directory for tokens and pairing codes.
pub fn default_state_dir() -> Result<PathBuf> {
    ferryman_channel::licensing::machine_state_dir()
        .map(|dir| dir.join("mcp-http"))
        .context("no per-user state directory on this machine")
}

/// The identity a request's token was granted to, put on the request by `require_token`.
#[derive(Clone)]
struct AppAgent(String);

/// One-tap approval on Telegram: where to send, who may answer.
#[derive(Clone)]
pub struct Telegram {
    pub notifier: Arc<dyn Notifier>,
    pub settings: telegram::Settings,
}

/// The cookie that carries the wait id between `/authorize` and `/authorize/wait`.
const WAIT_COOKIE: &str = "fm_wait";

pub struct App {
    cfg: Config,
    server: Mutex<Server>,
    /// Where the projects come from, for apps that make their own identity.
    source: RouteSource,
    /// One server per paired app, made on its first request.
    apps: Mutex<HashMap<String, Server>>,
    store: Mutex<Store>,
    /// Times of recent wrong pairing codes.
    failures: Mutex<Vec<i64>>,
    /// Logins waiting on a tap.
    approvals: Mutex<Approvals>,
    telegram: Option<Telegram>,
}

impl App {
    pub fn with_telegram(
        server: Server,
        cfg: Config,
        source: RouteSource,
        telegram: Option<Telegram>,
    ) -> Result<Arc<Self>> {
        let store = Store::open(&cfg.state_dir)?;
        Ok(Arc::new(Self {
            cfg,
            server: Mutex::new(server),
            source,
            apps: Mutex::new(HashMap::new()),
            store: Mutex::new(store),
            failures: Mutex::new(Vec::new()),
            approvals: Mutex::new(Approvals::default()),
            telegram,
        }))
    }

    fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn approvals(&self) -> std::sync::MutexGuard<'_, Approvals> {
        self.approvals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A Telegram button was pressed (`data` as sent, by user `from`, in `chat`). `None` when
    /// it is not a login button; otherwise what to show the presser. The message is edited
    /// to say what happened.
    pub async fn press(&self, data: &str, from: i64, chat: i64) -> Option<String> {
        let (tap, approve) = approval::parse_callback(data)?;
        let telegram = self.telegram.as_ref()?;
        let outcome = self.approvals().tap(
            tap,
            approve,
            from,
            chat,
            &telegram.settings.approvers,
            oauth::unix_now(),
        );
        let toast = match outcome {
            Tap::Decided {
                approved,
                chat,
                message,
                agent,
            } => {
                let text = if approved {
                    format!("Approved: {agent} is connecting now.")
                } else {
                    format!("Denied: {agent} was not connected.")
                };
                eprintln!(
                    "ferry mcp: a login for {agent} was {} on Telegram",
                    if approved { "approved" } else { "denied" }
                );
                let _ = telegram.notifier.edit(chat, message, text).await;
                if approved { "Approved" } else { "Denied" }
            }
            Tap::NotAllowed => "You are not an approver for this Ferryman",
            Tap::WrongChat => "Answer in the chat the request was sent to",
            Tap::Expired => "That request expired",
            Tap::AlreadyDecided => "Already answered",
            Tap::Unknown => "That request is gone",
        };
        Some(toast.to_string())
    }

    /// Presses the Telegram bridge received for us, and requests that expired unanswered.
    pub async fn housekeeping(&self) {
        for press in telegram::take_handed_off(&self.cfg.state_dir) {
            let data = format!(
                "{}{}:{}",
                approval::CALLBACK_PREFIX,
                press.tap,
                if press.approve { "y" } else { "n" }
            );
            let _ = self.press(&data, press.from, press.chat).await;
        }
        let expired = self.approvals().expired_messages(oauth::unix_now());
        if let Some(telegram) = &self.telegram {
            for (chat, message) in expired {
                let _ = telegram
                    .notifier
                    .edit(
                        chat,
                        message,
                        "Expired: nobody answered within ten minutes. Nothing was connected."
                            .into(),
                    )
                    .await;
            }
        }
    }

    /// Whether a login is waiting on a tap.
    #[must_use]
    pub fn waiting_on_telegram(&self) -> bool {
        self.approvals().waiting(oauth::unix_now())
    }

    /// The projects a remote app would see, and at which level.
    async fn projects(self: &Arc<Self>) -> Vec<(String, ferryman_channel::access::Level)> {
        let app = self.clone();
        tokio::task::spawn_blocking(move || {
            app.server
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remote_projects()
        })
        .await
        .unwrap_or_default()
    }

    /// The projects the app `name` is seated in (Orchestrator seats are never served).
    async fn projects_of(
        self: &Arc<Self>,
        name: String,
    ) -> Vec<(String, ferryman_channel::access::Level)> {
        let app = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut apps = app.apps.lock().unwrap_or_else(PoisonError::into_inner);
            match apps.entry(name.clone()) {
                std::collections::hash_map::Entry::Occupied(e) => e.get().remote_projects(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    Server::for_app(&name, app.source.clone())
                        .map(|server| e.insert(server).remote_projects())
                        .unwrap_or_default()
                }
            }
        })
        .await
        .unwrap_or_default()
    }

    /// Make `client` an identity of its own and seat it, as a Worker, in every project here.
    /// Returns its name and how many projects it now has a seat in.
    async fn seat_app(self: &Arc<Self>, client: String) -> (String, usize) {
        let app = self.clone();
        tokio::task::spawn_blocking(move || {
            let name = crate::mcp_agent::app_name(Some(&client));
            let seated = crate::mcp_agent::seat_everywhere(&name, &app.source);
            (name, seated)
        })
        .await
        .unwrap_or_default()
    }
}

pub fn router(app: Arc<App>) -> Router {
    let small = || DefaultBodyLimit::max(SMALL_BODY);
    Router::new()
        .route(
            "/mcp",
            any(mcp)
                .layer(DefaultBodyLimit::max(MAX_LINE_BYTES))
                .layer(middleware::from_fn_with_state(app.clone(), require_token)),
        )
        .route("/.well-known/oauth-protected-resource", get(prm))
        .route("/.well-known/oauth-protected-resource/mcp", get(prm))
        .route("/.well-known/oauth-authorization-server", get(as_metadata))
        .route("/register", post(register).layer(small()))
        .route(
            "/authorize",
            get(authorize_page).post(authorize_submit).layer(small()),
        )
        .route("/authorize/wait", get(authorize_wait))
        .route("/token", post(token).layer(small()))
        .layer(middleware::from_fn_with_state(app.clone(), host_guard))
        .with_state(app)
}

/// Serve on an already bound listener until the task is dropped.
pub async fn serve_listener(listener: tokio::net::TcpListener, app: Arc<App>) -> Result<()> {
    axum::serve(listener, router(app))
        .await
        .context("http server stopped")
}

/// While a login waits on a tap, read the bot's button presses; always pass on what the
/// Telegram bridge handed off and close out expired requests. Never logs the token.
async fn watch_telegram(app: Arc<App>, bot: Option<Arc<telegram::Bot>>) {
    let mut offset = 0;
    let mut said_taken = false;
    let mut said_error = false;
    loop {
        app.housekeeping().await;
        let Some(bot) = bot.as_ref().filter(|_| app.waiting_on_telegram()) else {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            continue;
        };
        match bot.presses(offset, 10).await {
            Ok(telegram::Updates::Presses {
                next_offset,
                presses,
            }) => {
                offset = next_offset;
                said_error = false;
                for press in presses {
                    if let Some(toast) = app.press(&press.data, press.from, press.chat).await {
                        bot.answer(&press.callback_id, &toast).await;
                    }
                }
            }
            Ok(telegram::Updates::Taken) => {
                if !said_taken {
                    eprintln!(
                        "ferry mcp: `ferry telegram` reads this bot's updates; it hands login answers to this server"
                    );
                    said_taken = true;
                }
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            Err(error) => {
                if !said_error {
                    eprintln!("ferry mcp: could not read Telegram: {error:#}");
                    said_error = true;
                }
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        }
    }
}

/// `ferry mcp serve --http`: bind, print how to connect, and serve until killed.
pub fn run(server: Server, options: &HttpOptions, agent: &str) -> Result<()> {
    let state_dir = match &options.state_dir {
        Some(dir) => dir.clone(),
        None => default_state_dir()?,
    };
    let cfg = Config::new(
        options.addr,
        options.public_url.as_deref(),
        agent,
        state_dir,
    )?;
    let eligible = server.remote_projects();
    if cfg.per_app() {
        eprintln!("ferry mcp: connector URL {}", cfg.resource);
        eprintln!(
            "ferry mcp: each app you pair gets its own identity, a Worker in every project here (plain HTTP on http://{}: keep it behind TLS)",
            options.addr
        );
    } else if eligible.is_empty() {
        bail!(
            "'{}' is not seated as a Worker or Member in any live project here, so there is nothing to serve. \
             Ask the master to seat it as a Worker or Member; Orchestrators and the master identity are never served over HTTP",
            cfg.agent
        );
    }
    let (telegram, bot) = match telegram::load(telegram::root_env_file().as_deref()) {
        Ok(Some((token, settings))) => {
            let bot = Arc::new(telegram::Bot::new(token)?);
            eprintln!(
                "ferry mcp: one-tap approval is on: login requests go to Telegram, {} approver(s)",
                settings.approvers.len()
            );
            (
                Some(Telegram {
                    notifier: bot.clone(),
                    settings,
                }),
                Some(bot),
            )
        }
        Ok(None) => {
            eprintln!(
                "ferry mcp: one-tap approval is off (no TELEGRAM_BOT_TOKEN); apps connect with a pairing code"
            );
            (None, None)
        }
        Err(error) => {
            eprintln!("ferry mcp: one-tap approval is off: {error:#}");
            (None, None)
        }
    };
    let source: RouteSource = Arc::new(crate::mcp_agent::root_routes);
    let app = App::with_telegram(server, cfg.clone(), source, telegram)?;
    let addr = options.addr;
    if !cfg.per_app() {
        eprintln!("ferry mcp: connector URL {}", cfg.resource);
        eprintln!(
            "ferry mcp: serving {} project(s) as '{}' on http://{addr} (plain HTTP: keep it behind TLS)",
            eligible.len(),
            cfg.agent
        );
    }
    let announced =
        ferryman_channel::mcp_pairing::announce(&ferryman_channel::mcp_pairing::ServerRecord {
            state_dir: cfg.state_dir.clone(),
            public_url: cfg.origin.clone(),
            pid: std::process::id(),
            started: oauth::unix_now(),
        });
    eprintln!(
        "ferry mcp: state in {} (found by `ferry pair` through {} pointer(s)); a pairing code: `ferry pair`, or the dashboard",
        cfg.state_dir.display(),
        announced.len()
    );
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("start the runtime")?
            .block_on(async move {
                let listener = tokio::net::TcpListener::bind(addr)
                    .await
                    .with_context(|| format!("bind {addr}"))?;
                tokio::spawn(watch_telegram(app.clone(), bot));
                serve_listener(listener, app).await
            })
    })
    .join()
    .map_err(|_| anyhow::anyhow!("the http server thread panicked"))?
}

// ---------------------------------------------------------------------------------------
// Responses

fn no_store(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    response
}

fn json_response(status: StatusCode, value: &Value) -> Response {
    let mut response = (status, value.to_string()).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    no_store(response)
}

fn oauth_failure(error: &OAuthError) -> Response {
    json_response(
        StatusCode::BAD_REQUEST,
        &json!({ "error": error.code, "error_description": error.description }),
    )
}

fn plain(status: StatusCode, text: &'static str) -> Response {
    no_store((status, text).into_response())
}

fn html(status: StatusCode, body: &str) -> Response {
    let mut response = (status, body.to_string()).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
        ),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    no_store(response)
}

fn unauthorized(app: &App, error: Option<&str>) -> Response {
    let mut challenge = format!("Bearer resource_metadata=\"{}\"", app.cfg.prm_url());
    if let Some(error) = error {
        challenge.push_str(&format!(", error=\"{error}\""));
    }
    let mut response = json_response(
        StatusCode::UNAUTHORIZED,
        &json!({ "error": error.unwrap_or("unauthorized") }),
    );
    if let Ok(value) = HeaderValue::from_str(&challenge) {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

fn form(bytes: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(bytes).into_owned().collect()
}

// ---------------------------------------------------------------------------------------
// Middleware

/// Only the configured `Host` gets an answer (DNS rebinding, stray vhosts).
async fn host_guard(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_ascii_lowercase);
    if host.as_deref() != Some(app.cfg.host.as_str()) {
        return plain(StatusCode::MISDIRECTED_REQUEST, "unknown host");
    }
    next.run(request).await
}

/// Auth before any parsing of the body: a live access token for this resource and this
/// identity, and an identity that is still eligible.
async fn require_token(State(app): State<Arc<App>>, mut request: Request, next: Next) -> Response {
    let token = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim);
    let Some(token) = token else {
        return unauthorized(&app, None);
    };
    let who = if app.cfg.per_app() {
        app.store()
            .access_agent(token, &app.cfg.resource, oauth::unix_now())
    } else {
        app.store()
            .verify_access(token, &app.cfg.resource, &app.cfg.agent, oauth::unix_now())
            .then(|| app.cfg.agent.clone())
    };
    let Some(who) = who else {
        return unauthorized(&app, Some("invalid_token"));
    };
    let seats = if app.cfg.per_app() {
        app.projects_of(who.clone()).await
    } else {
        app.projects().await
    };
    if seats.is_empty() {
        return plain(
            StatusCode::FORBIDDEN,
            "this identity is not seated as a Worker or Member in any live project",
        );
    }
    request.extensions_mut().insert(AppAgent(who));
    next.run(request).await
}

// ---------------------------------------------------------------------------------------
// Metadata

async fn prm(State(app): State<Arc<App>>) -> Response {
    json_response(
        StatusCode::OK,
        &json!({
            "resource": app.cfg.resource,
            "authorization_servers": [app.cfg.origin],
            "scopes_supported": [oauth::SCOPE_READ, oauth::SCOPE_WRITE, "offline_access"],
            "bearer_methods_supported": ["header"],
            "resource_name": "Ferryman",
        }),
    )
}

async fn as_metadata(State(app): State<Arc<App>>) -> Response {
    let o = &app.cfg.origin;
    json_response(
        StatusCode::OK,
        &json!({
            "issuer": o,
            "authorization_endpoint": format!("{o}/authorize"),
            "token_endpoint": format!("{o}/token"),
            "registration_endpoint": format!("{o}/register"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
            "scopes_supported": [oauth::SCOPE_READ, oauth::SCOPE_WRITE, "offline_access"],
            // Client ID Metadata Documents are not fetched in this slice: apps register (DCR).
            "client_id_metadata_document_supported": false,
        }),
    )
}

// ---------------------------------------------------------------------------------------
// Registration

async fn register(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let Ok(value) = serde_json::from_slice::<Value>(&body) else {
        return oauth_failure(&OAuthError {
            code: "invalid_client_metadata",
            description: "body must be JSON".into(),
        });
    };
    let result = app.store().register(&value, oauth::unix_now());
    match result {
        Ok(client) => json_response(StatusCode::CREATED, &client),
        Err(error) => oauth_failure(&error),
    }
}

// ---------------------------------------------------------------------------------------
// Authorize

fn escape(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&#39;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// Why an authorization request cannot go ahead.
enum Refused {
    /// The client or redirect address cannot be trusted: say so here, redirect nowhere.
    Page(&'static str),
    /// Tell the client, at its registered redirect address.
    Redirect {
        uri: String,
        state: Option<String>,
        error: &'static str,
        description: &'static str,
    },
}

/// A request that passed every check except the pairing code.
struct Valid {
    client_id: String,
    client_name: String,
    redirect_uri: String,
    challenge: String,
    state: Option<String>,
    scope: String,
    agent: String,
    projects: Vec<(String, ferryman_channel::access::Level)>,
}

async fn validate(app: &Arc<App>, p: &HashMap<String, String>) -> Result<Valid, Refused> {
    let get = |k: &str| p.get(k).map(String::as_str).unwrap_or("");
    let (client_id, redirect_uri) = (get("client_id"), get("redirect_uri"));
    let client_name = {
        let store = app.store();
        if !store.redirect_ok(client_id, redirect_uri) {
            return Err(Refused::Page(
                "This app is not registered, or its return address is not the one it registered.",
            ));
        }
        store.client_name(client_id).unwrap_or_default()
    };
    let state = p.get("state").cloned();
    let fail = |error, description| Refused::Redirect {
        uri: redirect_uri.to_string(),
        state: state.clone(),
        error,
        description,
    };
    if get("response_type") != "code" {
        return Err(fail("unsupported_response_type", "only response_type=code"));
    }
    let challenge = get("code_challenge");
    if get("code_challenge_method") != "S256" || challenge.len() != 43 {
        return Err(fail("invalid_request", "PKCE with S256 is required"));
    }
    if let Some(resource) = p.get("resource")
        && *resource != app.cfg.resource
    {
        return Err(fail("invalid_target", "resource is not this server"));
    }
    let (agent, projects) = if app.cfg.per_app() {
        let name = crate::mcp_agent::app_name(Some(&client_name));
        let source = app.source.clone();
        let seats = {
            let name = name.clone();
            tokio::task::spawn_blocking(move || crate::mcp_agent::app_seats(&name, &source))
                .await
                .unwrap_or_default()
        };
        (name, seats)
    } else {
        (app.cfg.agent.clone(), app.projects().await)
    };
    if projects.is_empty() {
        return Err(Refused::Page(
            "This Ferryman has no identity it may share: it must be seated as a Worker or Member in a live project.",
        ));
    }
    let scope = if app.cfg.per_app()
        || projects
            .iter()
            .any(|(_, level)| *level == ferryman_channel::access::Level::Member)
    {
        format!("{} {}", oauth::SCOPE_READ, oauth::SCOPE_WRITE)
    } else {
        oauth::SCOPE_READ.to_string()
    };
    Ok(Valid {
        client_id: client_id.into(),
        client_name,
        redirect_uri: redirect_uri.into(),
        challenge: challenge.into(),
        state,
        scope,
        agent,
        projects,
    })
}

fn refused_response(refused: Refused) -> Response {
    match refused {
        Refused::Page(why) => html(
            StatusCode::BAD_REQUEST,
            &page(&format!("<h1>Cannot connect</h1><p>{}</p>", escape(why))),
        ),
        Refused::Redirect {
            uri,
            state,
            error,
            description,
        } => {
            let mut pairs = vec![("error", error), ("error_description", description)];
            if let Some(state) = &state {
                pairs.push(("state", state));
            }
            redirect(&uri, &pairs)
        }
    }
}

fn redirect(base: &str, pairs: &[(&str, &str)]) -> Response {
    let Ok(mut target) = url::Url::parse(base) else {
        return plain(StatusCode::BAD_REQUEST, "bad redirect");
    };
    {
        let mut query = target.query_pairs_mut();
        for (key, value) in pairs {
            query.append_pair(key, value);
        }
    }
    match HeaderValue::from_str(target.as_str()) {
        Ok(location) => {
            let mut response = StatusCode::FOUND.into_response();
            response.headers_mut().insert(header::LOCATION, location);
            no_store(response)
        }
        Err(_) => plain(StatusCode::BAD_REQUEST, "bad redirect"),
    }
}

fn page(body: &str) -> String {
    format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <title>Connect to Ferryman</title>\
         <style>body{{font:16px/1.5 system-ui,sans-serif;max-width:34rem;margin:2rem auto;padding:0 1rem}}\
         code{{background:#8881;padding:.1rem .3rem;border-radius:.2rem}}input{{font:inherit;padding:.4rem;width:100%;box-sizing:border-box}}\
         button{{font:inherit;padding:.5rem 1rem;margin-top:.8rem}}.err{{color:#b00020}}.small{{font-size:.85rem;opacity:.8}}</style>{body}"
    )
}

/// "Member", "worker", or "worker and member": the levels an app would have.
fn level_summary(projects: &[(String, ferryman_channel::access::Level)]) -> String {
    let mut levels: Vec<&str> = projects.iter().map(|(_, level)| level.as_str()).collect();
    levels.sort_unstable();
    levels.dedup();
    levels.join(" and ")
}

fn request_of(valid: &Valid) -> approval::Request {
    approval::Request {
        client_id: valid.client_id.clone(),
        client_name: valid.client_name.clone(),
        redirect_uri: valid.redirect_uri.clone(),
        challenge: valid.challenge.clone(),
        state: valid.state.clone(),
        scope: valid.scope.clone(),
        agent: valid.agent.clone(),
        projects: valid.projects.len(),
        level: level_summary(&valid.projects),
    }
}

/// How to get a pairing code, for people without the phone path.
const GET_A_CODE: &str = "Get a code from the Ferryman dashboard (<b>Show pairing code</b>), or run \
     <code>ferry pair</code> on the machine this server runs on. A code works once, for ten minutes.";

fn consent(app: &App, valid: &Valid, p: &HashMap<String, String>, error: Option<&str>) -> String {
    let host = url::Url::parse(&valid.redirect_uri)
        .ok()
        .and_then(|u| u.host_str().map(String::from))
        .unwrap_or_default();
    let mut seats: String = valid
        .projects
        .iter()
        .take(12)
        .map(|(project, level)| {
            format!(
                "<li><code>{}</code> as {}</li>",
                escape(project),
                level.as_str()
            )
        })
        .collect();
    if valid.projects.len() > 12 {
        seats.push_str(&format!("<li>and {} more</li>", valid.projects.len() - 12));
    }
    let hidden: String = [
        "client_id",
        "redirect_uri",
        "response_type",
        "code_challenge",
        "code_challenge_method",
        "state",
        "resource",
        "scope",
    ]
    .iter()
    .filter_map(|k| p.get(*k).map(|v| (k, v)))
    .map(|(k, v)| format!("<input type=hidden name=\"{k}\" value=\"{}\">", escape(v)))
    .collect();
    let error = error
        .map(|e| format!("<p class=err>{e}</p>"))
        .unwrap_or_default();
    let phone = if app.telegram.is_some() {
        format!(
            "<form method=post action=/authorize>{hidden}<input type=hidden name=via value=telegram>\
             <button class=primary>Send approval to my phone</button></form>\
             <p class=small>You get a Telegram message with Approve and Deny. Tap Approve and this page carries on by itself.</p>\
             <details><summary>Use a pairing code instead</summary>"
        )
    } else {
        String::new()
    };
    let close = if app.telegram.is_some() {
        "</details>"
    } else {
        ""
    };
    page(&format!(
        "<h1>Connect an app to Ferryman</h1>\
         <p><b>{name}</b> wants to connect. Once you say yes, it is sent to <b>{host}</b>.</p>\
         <p>It will act as <code>{agent}</code> and see:</p><ul>{seats}</ul>\
         <p class=small>The app, and the company behind it, will receive everything it reads through this connection.</p>\
         {error}{phone}\
         <form method=post action=/authorize>{hidden}\
         <label>Pairing code<input name=pairing_code autocomplete=off required></label>\
         <button>Connect</button></form>\
         <p class=small>{GET_A_CODE}</p>{close}",
        name = escape(&valid.client_name),
        host = escape(&host),
        agent = escape(&valid.agent),
    ))
}

async fn authorize_page(State(app): State<Arc<App>>, uri: Uri) -> Response {
    let params = form(uri.query().unwrap_or("").as_bytes());
    match validate(&app, &params).await {
        Ok(valid) => html(StatusCode::OK, &consent(&app, &valid, &params, None)),
        Err(refused) => refused_response(refused),
    }
}

async fn authorize_submit(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let params = form(&body);
    let valid = match validate(&app, &params).await {
        Ok(valid) => valid,
        Err(refused) => return refused_response(refused),
    };
    if params.get("via").map(String::as_str) == Some("telegram") {
        return ask_on_telegram(&app, &valid, &params).await;
    }
    let now = oauth::unix_now();
    {
        let mut failures = app.failures.lock().unwrap_or_else(PoisonError::into_inner);
        failures.retain(|t| *t + oauth::LOCKOUT_SECS > now);
        if failures.len() >= oauth::LOCKOUT_FAILURES {
            return html(
                StatusCode::TOO_MANY_REQUESTS,
                &page(&format!(
                    "<h1>Locked</h1><p>Too many codes that did not work. Wait ten minutes and try again with a new code.</p><p class=small>{GET_A_CODE}</p>"
                )),
            );
        }
    }
    let entered = params.get("pairing_code").map(String::as_str).unwrap_or("");
    let dirs = ferryman_channel::mcp_pairing::known_server_dirs(Some(&app.cfg.state_dir));
    let why = match ferryman_channel::mcp_pairing::spend_code(&dirs, entered, now) {
        CodeCheck::Accepted(_) => return complete(&app, request_of(&valid), now).await,
        CodeCheck::Expired => "That code has expired: codes last ten minutes. Get a new one.",
        CodeCheck::AlreadyUsed => {
            "That code was already used: each code works once. Get a new one."
        }
        CodeCheck::NotFound => {
            "That code is not one this Ferryman made. Check it for typos; a code made on \
             another machine, or for another Ferryman setup, does not work here."
        }
    };
    app.failures
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(now);
    html(
        StatusCode::FORBIDDEN,
        &consent(&app, &valid, &params, Some(why)),
    )
}

/// The human said yes (a code, or a tap): give the app its identity if it makes its own,
/// issue the authorization code bound to the request's PKCE challenge, and send it back.
async fn complete(app: &Arc<App>, request: approval::Request, now: i64) -> Response {
    let agent = if app.cfg.per_app() {
        // Only now, after the human's yes, is the app given its identity.
        let (name, seated) = app.seat_app(request.client_name.clone()).await;
        if seated == 0 {
            return html(
                StatusCode::BAD_REQUEST,
                &page(
                    "<h1>Cannot connect</h1><p>This machine has no project this app can join.</p>",
                ),
            );
        }
        name
    } else {
        app.cfg.agent.clone()
    };
    let code = app.store().issue_code(
        &CodeRequest {
            client_id: &request.client_id,
            redirect_uri: &request.redirect_uri,
            challenge: &request.challenge,
            audience: &app.cfg.resource,
            scope: &request.scope,
            agent: &agent,
        },
        now,
    );
    let mut pairs = vec![("code", code.as_str())];
    if let Some(state) = &request.state {
        pairs.push(("state", state));
    }
    redirect(&request.redirect_uri, &pairs)
}

fn wait_cookie(app: &App, value: &str, max_age: i64) -> HeaderValue {
    let secure = if app.cfg.origin.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    HeaderValue::from_str(&format!(
        "{WAIT_COOKIE}={value}; Path=/authorize; Max-Age={max_age}; HttpOnly; SameSite=Lax{secure}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("fm_wait=; Max-Age=0"))
}

fn with_cookie(mut response: Response, cookie: HeaderValue) -> Response {
    response.headers_mut().append(header::SET_COOKIE, cookie);
    response
}

/// "Send approval to my phone": open an approval for exactly this request and send it.
async fn ask_on_telegram(
    app: &Arc<App>,
    valid: &Valid,
    params: &HashMap<String, String>,
) -> Response {
    let Some(telegram) = app.telegram.clone() else {
        return html(
            StatusCode::BAD_REQUEST,
            &consent(
                app,
                valid,
                params,
                Some("Phone approval is not set up on this Ferryman. Use a pairing code."),
            ),
        );
    };
    let now = oauth::unix_now();
    let request = request_of(valid);
    let text = request.message(approval::APPROVAL_SECS / 60);
    let opened = match app.approvals().open(request, now) {
        Ok(opened) => opened,
        Err(approval::Refusal::AlreadyWaiting) => {
            return html(
                StatusCode::TOO_MANY_REQUESTS,
                &consent(
                    app,
                    valid,
                    params,
                    Some(
                        "A request from this app is already waiting on your phone. Answer it, or wait ten minutes.",
                    ),
                ),
            );
        }
        Err(approval::Refusal::TooMany) => {
            return html(
                StatusCode::TOO_MANY_REQUESTS,
                &consent(
                    app,
                    valid,
                    params,
                    Some(
                        "Too many requests were sent to your phone. Wait a while, or use a pairing code.",
                    ),
                ),
            );
        }
    };
    let buttons = approval::buttons(&opened.tap).to_vec();
    match telegram
        .notifier
        .send(telegram.settings.chat, text, buttons)
        .await
    {
        Ok(message) => {
            app.approvals()
                .sent(&opened.tap, telegram.settings.chat, message);
            eprintln!(
                "ferry mcp: asked on Telegram whether {} may connect as {}",
                valid.client_name, valid.agent
            );
            let mut response = StatusCode::SEE_OTHER.into_response();
            response.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_static("/authorize/wait"),
            );
            with_cookie(
                no_store(response),
                wait_cookie(app, &opened.wait, approval::APPROVAL_SECS),
            )
        }
        Err(error) => {
            app.approvals().withdraw(&opened.wait);
            eprintln!("ferry mcp: could not send the approval to Telegram: {error:#}");
            html(
                StatusCode::BAD_GATEWAY,
                &consent(
                    app,
                    valid,
                    params,
                    Some(
                        "The message to your phone could not be sent. Try again, or use a pairing code.",
                    ),
                ),
            )
        }
    }
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// The page that waits for the tap. It reloads itself every two seconds (no script) and,
/// once approved, sends the browser on with the code, once.
async fn authorize_wait(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let gone =
        |status, body: &str| with_cookie(html(status, &page(body)), wait_cookie(&app, "", 0));
    let Some(wait) = cookie_value(&headers, WAIT_COOKIE).filter(|w| !w.is_empty()) else {
        return gone(
            StatusCode::BAD_REQUEST,
            "<h1>Nothing is waiting</h1><p>No login is waiting in this browser. Go back to the app and connect again.</p>",
        );
    };
    app.housekeeping().await;
    let now = oauth::unix_now();
    let polled = app.approvals().poll(&wait, now);
    match polled {
        Poll::Waiting { seconds_left } => {
            let mut response = html(
                StatusCode::OK,
                &page(&format!(
                    "<h1>Check your phone</h1><p>We sent an Approve / Deny message to your Telegram. \
                     Tap <b>Approve</b> and this page carries on by itself.</p>\
                     <p class=small>This request expires in {} minute(s).</p>",
                    (seconds_left + 59) / 60
                )),
            );
            response
                .headers_mut()
                .insert(header::REFRESH, HeaderValue::from_static("2"));
            response
        }
        Poll::Approved(request) => {
            with_cookie(complete(&app, request, now).await, wait_cookie(&app, "", 0))
        }
        Poll::Denied(request) => {
            let mut pairs = vec![
                ("error", "access_denied"),
                ("error_description", "denied on Telegram"),
            ];
            if let Some(state) = &request.state {
                pairs.push(("state", state));
            }
            with_cookie(
                redirect(&request.redirect_uri, &pairs),
                wait_cookie(&app, "", 0),
            )
        }
        Poll::Expired => gone(
            StatusCode::GONE,
            "<h1>This request expired</h1><p>Nobody answered within ten minutes, so nothing was connected. Go back to the app and connect again.</p>",
        ),
        Poll::AlreadyUsed => gone(
            StatusCode::CONFLICT,
            "<h1>Already used</h1><p>This approval was already turned into a login. Go back to the app; if it is not connected, connect again.</p>",
        ),
        Poll::Unknown => gone(
            StatusCode::BAD_REQUEST,
            "<h1>Nothing is waiting</h1><p>This request is not known here (it may have expired, or the server restarted). Go back to the app and connect again.</p>",
        ),
    }
}

// ---------------------------------------------------------------------------------------
// Token

async fn token(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let params = form(&body);
    let now = oauth::unix_now();
    let result = {
        let mut store = app.store();
        match params.get("grant_type").map(String::as_str) {
            Some("authorization_code") => store.exchange_code(&params, &app.cfg.resource, now),
            Some("refresh_token") => store.refresh(&params, &app.cfg.resource, now),
            _ => Err(oauth::oauth_error(
                "unsupported_grant_type",
                "authorization_code and refresh_token only",
            )),
        }
    };
    match result {
        Ok(tokens) => json_response(StatusCode::OK, &tokens),
        Err(error) => oauth_failure(&error),
    }
}

// ---------------------------------------------------------------------------------------
// MCP

fn rpc_failure(status: StatusCode, code: i64, message: &str) -> Response {
    json_response(
        status,
        &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": code, "message": message } }),
    )
}

async fn mcp(
    State(app): State<Arc<App>>,
    axum::Extension(AppAgent(who)): axum::Extension<AppAgent>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if method != Method::POST {
        // No server-initiated stream and no sessions to end.
        let mut response = plain(StatusCode::METHOD_NOT_ALLOWED, "POST only");
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("POST"));
        return response;
    }
    if let Some(version) = headers
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
        && !HTTP_PROTOCOLS.contains(&version)
    {
        return rpc_failure(
            StatusCode::BAD_REQUEST,
            -32600,
            "unsupported MCP-Protocol-Version",
        );
    }
    let Ok(message) = serde_json::from_slice::<Value>(&body) else {
        return rpc_failure(StatusCode::BAD_REQUEST, -32700, "parse error");
    };
    if !message.is_object() {
        return rpc_failure(StatusCode::BAD_REQUEST, -32600, "send one JSON-RPC message");
    }
    let line = message.to_string();
    let worker = app.clone();
    let reply = tokio::task::spawn_blocking(move || {
        if worker.cfg.per_app() {
            let mut apps = worker.apps.lock().unwrap_or_else(PoisonError::into_inner);
            let server = match apps.entry(who.clone()) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    match Server::for_app(&who, worker.source.clone()) {
                        Ok(server) => e.insert(server),
                        Err(_) => return None,
                    }
                }
            };
            return handle_line(server, &line);
        }
        let mut server = worker.server.lock().unwrap_or_else(PoisonError::into_inner);
        handle_line(&mut server, &line)
    })
    .await;
    match reply {
        Ok(Some(text)) => {
            let mut response = (StatusCode::OK, text).into_response();
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            no_store(response)
        }
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(_) => plain(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    }
}

#[cfg(test)]
#[path = "mcp_http_tests.rs"]
mod tests;
