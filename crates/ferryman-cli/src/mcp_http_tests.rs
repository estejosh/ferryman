//! Tests for `--all-projects`, the layout guard and the HTTP transport with its OAuth login.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::mcp::Server;
use crate::mcp_agent::{self, AllProjects};
use crate::mcp_oauth::{self as oauth, CLAUDE_CALLBACK};
use ferryman_channel::access::{self, Level};
use ferryman_channel::{AgentIdentity, AgentRoute, ProjectRoute};

const APP: &str = "claude-ai";
const MASTER: &str = "josh";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

struct Fleet {
    dir: tempfile::TempDir,
    routes: Vec<ProjectRoute>,
}

/// Three projects; APP is a Worker in alpha, a Member in beta and an Orchestrator in gamma.
fn fleet() -> Fleet {
    let dir = tempfile::tempdir().unwrap();
    ferryman_channel::licensing::use_machine_state_dir_per_thread(dir.path().join("state"));
    let mut routes = Vec::new();
    for (project, level) in [
        ("alpha", Level::Worker),
        ("beta", Level::Member),
        ("gamma", Level::Orchestrator),
    ] {
        let workspace = dir.path().join(project).join("workspace");
        let attachment = workspace.join(".ferryman");
        let communications = attachment.join("ferryman");
        std::fs::create_dir_all(&communications).unwrap();
        let mut route = ProjectRoute {
            project_id: project.into(),
            workspace,
            attachment: attachment.clone(),
            communications: communications.clone(),
            shared_remote: format!("{project}-ferryman"),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        for (name, role) in [(MASTER, "operator"), (APP, "worker")] {
            let identity = AgentIdentity::load_or_create(name, &attachment).unwrap();
            ferryman_channel::register_agent(
                &route,
                &AgentRoute {
                    name: name.into(),
                    role: role.into(),
                    capabilities: Vec::new(),
                    public_key: Some(identity.public_key_hex()),
                    encryption_key: None,
                },
            )
            .unwrap();
        }
        route.agents = ferryman_channel::read_agent_roster(&communications).unwrap();
        let master = AgentIdentity::load_existing(MASTER, &attachment)
            .unwrap()
            .unwrap();
        ferryman_channel::master::initialize_master(&route, &master, MASTER).unwrap();
        access::set_level(&route, &master, APP, level).unwrap();
        routes.push(route);
    }
    Fleet { dir, routes }
}

fn all(fleet: &Fleet, remote: bool) -> AllProjects {
    let routes = fleet.routes.clone();
    AllProjects::new(APP, false, remote, Arc::new(move || routes.clone())).unwrap()
}

fn levels(result: &Value) -> Vec<(String, String)> {
    result["structuredContent"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["project"].as_str().unwrap().to_string(),
                p["level"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[test]
fn all_projects_join_lists_the_seats_with_their_level() {
    let fleet = fleet();
    let local = all(&fleet, false);
    let joined = local.call("ferry_join", &json!({}));
    assert_eq!(joined["isError"], false, "{joined}");
    assert_eq!(
        levels(&joined),
        [
            pair("alpha", "worker"),
            pair("beta", "member"),
            pair("gamma", "orchestrator")
        ]
    );
    // Over HTTP an Orchestrator seat is never offered.
    let remote = all(&fleet, true).call("ferry_join", &json!({}));
    assert_eq!(
        levels(&remote),
        [pair("alpha", "worker"), pair("beta", "member")]
    );
    // With a project, join is that project's own join.
    let one = local.call("ferry_join", &json!({ "project": "beta" }));
    assert_eq!(one["structuredContent"]["project"], "beta");
    assert_eq!(one["structuredContent"]["level"], "member");
}

#[test]
fn all_projects_calls_need_a_project_and_keep_the_per_project_checks() {
    let fleet = fleet();
    let local = all(&fleet, false);
    let missing = local.call("ferry_catchup", &json!({}));
    assert_eq!(missing["isError"], true);
    assert!(
        missing["structuredContent"]["reason"]
            .as_str()
            .unwrap()
            .contains("pass project")
    );
    let unknown = local.call("ferry_catchup", &json!({ "project": "nope" }));
    assert_eq!(unknown["isError"], true);
    // A worker in alpha still cannot create an order; a member in beta can post.
    let worker = local.call(
        "ferry_orders",
        &json!({ "project": "alpha", "action": "create", "title": "something to do" }),
    );
    assert_eq!(worker["isError"], true, "{worker}");
    assert_eq!(worker["structuredContent"]["error"], "denied");
    let member = local.call(
        "ferry_talk",
        &json!({ "project": "beta", "action": "post", "to": "josh", "text": "hello" }),
    );
    assert_eq!(member["isError"], false, "{member}");
    // The master identity is refused outright.
    let master = AllProjects::new(
        MASTER,
        false,
        false,
        Arc::new({
            let routes = fleet.routes.clone();
            move || routes.clone()
        }),
    )
    .unwrap();
    assert!(master.open().is_empty());
}

#[test]
fn the_tool_list_adds_a_project_argument_and_stays_byte_stable() {
    let fleet = fleet();
    let server = Server::with_all(all(&fleet, true), true);
    let first = serde_json::to_string(&server.tools()).unwrap();
    let again = serde_json::to_string(&Server::with_all(all(&fleet, true), true).tools()).unwrap();
    assert_eq!(first, again);
    for tool in server.tools() {
        assert_eq!(
            tool["inputSchema"]["properties"]["project"]["type"],
            "string"
        );
    }
    assert!(!first.contains("alpha") && !first.contains(APP));
    let tokens = mcp_agent::est_tokens(first.len());
    assert!(
        tokens <= 2100,
        "all-projects tools/list is {tokens} tokens, cap 2100"
    );
}

#[test]
fn no_tool_changes_the_folder_layout() {
    let fleet = fleet();
    let all = all(&fleet, false);
    for (tool, args) in [
        ("ferry_migrate", json!({ "project": "beta" })),
        ("ferry_layout", json!({ "project": "beta" })),
        (
            "ferry_orders",
            json!({ "project": "beta", "action": "migrate" }),
        ),
        (
            "ferry_primary",
            json!({ "project": "beta", "action": "relocate" }),
        ),
    ] {
        let result = all.call(tool, &args);
        assert_eq!(result["isError"], true, "{tool}: {result}");
        assert_eq!(result["structuredContent"]["error"], "denied");
        let why = result["structuredContent"]["reason"].as_str().unwrap();
        assert!(
            why.contains("fleet order") && why.contains("signed by the master"),
            "{why}"
        );
    }
    // Single-project agents say the same.
    let agent = mcp_agent::Agent::new(fleet.routes[1].clone(), APP, false).unwrap();
    let refused = agent.call("ferry_orders", &json!({ "action": "migrate" }));
    assert_eq!(refused["structuredContent"]["error"], "denied");
    // And no definition offers one.
    let defs = serde_json::to_string(&mcp_agent::core_tools())
        .unwrap()
        .to_lowercase();
    for word in ["migrate", "layout", "relocate"] {
        assert!(!defs.contains(word), "a tool definition mentions {word}");
    }
}

#[test]
fn the_instructions_and_join_say_how_ferryman_works() {
    let fleet = fleet();
    let mut server = Server::with_all(all(&fleet, false), false);
    let init = crate::mcp::handle_line(
        &mut server,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
    )
    .unwrap();
    let init: Value = serde_json::from_str(&init).unwrap();
    let text = init["result"]["instructions"].as_str().unwrap();
    for needle in [
        "iroh",
        "fallback",
        "never handle transport",
        "fleet order migrate",
        "master-signed",
        "pass project",
    ] {
        assert!(text.contains(needle), "instructions lack '{needle}'");
    }
    let tokens = mcp_agent::est_tokens(text.len());
    assert!(
        tokens <= 650,
        "all-projects instructions are {tokens} tokens, cap 650"
    );
    // The first join carries the same guide, once.
    let all = all(&fleet, false);
    let joined = all.call("ferry_join", &json!({}));
    let guide = joined["structuredContent"]["guide"].as_str().unwrap();
    assert_eq!(guide, mcp_agent::INSTRUCTIONS);
    assert!(all.call("ferry_join", &json!({}))["structuredContent"]["guide"].is_null());
    // ferry_help gives it again, whenever it is wanted.
    assert_eq!(
        all.call("ferry_help", &json!({}))["structuredContent"]["guide"],
        mcp_agent::INSTRUCTIONS
    );
    // Single-project join says it too.
    let single = mcp_agent::Agent::new(fleet.routes[0].clone(), APP, false).unwrap();
    assert_eq!(
        single.call("ferry_join", &json!({}))["structuredContent"]["guide"],
        mcp_agent::INSTRUCTIONS
    );
}

#[test]
fn http_serves_only_worker_and_member_seats() {
    let fleet = fleet();
    let server = Server::with_all(all(&fleet, true), true);
    assert_eq!(
        server.remote_projects(),
        [
            ("alpha".to_string(), Level::Worker),
            ("beta".to_string(), Level::Member)
        ]
    );
    let boss = mcp_agent::Agent::new(fleet.routes[2].clone(), APP, false).unwrap();
    let alone = Server::with(fleet.routes[2].clone(), Some(boss), false);
    assert!(alone.remote_projects().is_empty());
}

#[test]
fn the_public_url_fixes_the_host_and_the_resource() {
    let loopback: SocketAddr = "127.0.0.1:8787".parse().unwrap();
    let cfg = Config::new(
        loopback,
        Some("https://Mcp.Example.com/"),
        APP,
        PathBuf::new(),
    )
    .unwrap();
    assert_eq!(cfg.resource, "https://mcp.example.com/mcp");
    assert_eq!(cfg.host, "mcp.example.com");
    let cfg = Config::new(
        loopback,
        Some("https://mcp.example.com:8443/mcp"),
        APP,
        PathBuf::new(),
    )
    .unwrap();
    assert_eq!(
        (cfg.host.as_str(), cfg.resource.as_str()),
        ("mcp.example.com:8443", "https://mcp.example.com:8443/mcp")
    );
    assert!(
        Config::new(
            loopback,
            Some("http://mcp.example.com"),
            APP,
            PathBuf::new()
        )
        .is_err()
    );
    assert!(
        Config::new(
            loopback,
            Some("https://mcp.example.com/other"),
            APP,
            PathBuf::new()
        )
        .is_err()
    );
    let public: SocketAddr = "0.0.0.0:8787".parse().unwrap();
    assert!(Config::new(public, None, APP, PathBuf::new()).is_err());
    assert_eq!(
        Config::new(loopback, None, APP, PathBuf::new())
            .unwrap()
            .host,
        "127.0.0.1:8787"
    );
}

// -- the HTTP server ---------------------------------------------------------------------

struct Live {
    _fleet: Fleet,
    base: String,
    cfg: Config,
    http: reqwest::Client,
    app: Arc<App>,
    phone: Option<Arc<Phone>>,
}

/// A message sent: chat, text, buttons.
type Sent = (i64, String, Vec<(String, String)>);

/// A stand-in for Telegram: what was sent and edited.
#[derive(Default)]
struct Phone {
    sent: std::sync::Mutex<Vec<Sent>>,
    edited: std::sync::Mutex<Vec<(i64, i64, String)>>,
}

impl crate::mcp_telegram::Notifier for Phone {
    fn send(
        &self,
        chat: i64,
        text: String,
        buttons: Vec<(String, String)>,
    ) -> crate::mcp_telegram::BoxFut<'_, anyhow::Result<i64>> {
        self.sent.lock().unwrap().push((chat, text, buttons));
        Box::pin(async { Ok(77) })
    }

    fn edit(
        &self,
        chat: i64,
        message: i64,
        text: String,
    ) -> crate::mcp_telegram::BoxFut<'_, anyhow::Result<()>> {
        self.edited.lock().unwrap().push((chat, message, text));
        Box::pin(async { Ok(()) })
    }
}

const JOSH_TG: i64 = 5150;

async fn start() -> Live {
    start_as(APP).await
}

/// `agent` empty is `ferry mcp serve --http` with no `--as`: every app makes its own identity.
async fn start_as(agent: &str) -> Live {
    start_with(agent, false).await
}

/// With one-tap approval on: the operator JOSH_TG approves in their private chat.
async fn start_with_phone() -> Live {
    start_with(APP, true).await
}

async fn start_with(agent: &str, phone: bool) -> Live {
    let fleet = fleet();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = fleet.dir.path().join("mcp-state");
    let cfg = Config::new(addr, None, agent, state).unwrap();
    let routes = fleet.routes.clone();
    let phone = phone.then(|| Arc::new(Phone::default()));
    let telegram = phone.clone().map(|p| Telegram {
        notifier: p,
        settings: crate::mcp_telegram::Settings {
            approvers: vec![JOSH_TG],
            chat: JOSH_TG,
        },
    });
    let app = App::with_telegram(
        Server::with_all(all(&fleet, true), true),
        cfg.clone(),
        Arc::new(move || routes.clone()),
        telegram,
    )
    .unwrap();
    tokio::spawn(serve_listener(listener, app.clone()));
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    Live {
        _fleet: fleet,
        base: format!("http://{addr}"),
        cfg,
        http,
        app,
        phone,
    }
}

fn encode(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

impl Live {
    async fn form(&self, path: &str, pairs: &[(&str, &str)]) -> reqwest::Response {
        self.http
            .post(format!("{}{path}", self.base))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(encode(pairs))
            .send()
            .await
            .unwrap()
    }

    async fn register(&self) -> String {
        let response = self
            .http
            .post(format!("{}/register", self.base))
            .json(&json!({ "client_name": "Claude", "redirect_uris": [CLAUDE_CALLBACK], "token_endpoint_auth_method": "none" }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 201);
        response.json::<Value>().await.unwrap()["client_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn authorize_pairs<'a>(
        &'a self,
        client: &'a str,
        challenge: &'a str,
        resource: &'a str,
        code: &'a str,
    ) -> Vec<(&'a str, &'a str)> {
        vec![
            ("response_type", "code"),
            ("client_id", client),
            ("redirect_uri", CLAUDE_CALLBACK),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
            ("state", "st4te"),
            ("resource", resource),
            ("pairing_code", code),
        ]
    }

    /// Run authorize with a fresh pairing code and return the authorization code.
    async fn authorize(&self, client: &str) -> String {
        let pairing = oauth::mint_pairing_code(&self.cfg.state_dir, oauth::unix_now()).unwrap();
        let challenge = oauth::s256(VERIFIER);
        let response = self
            .form(
                "/authorize",
                &self.authorize_pairs(client, &challenge, &self.cfg.resource, &pairing),
            )
            .await;
        assert_eq!(response.status(), 302);
        let location = response.headers()["location"].to_str().unwrap().to_string();
        let target = url::Url::parse(&location).unwrap();
        assert!(location.starts_with(CLAUDE_CALLBACK));
        let query: std::collections::HashMap<_, _> = target.query_pairs().into_owned().collect();
        assert_eq!(query["state"], "st4te");
        query["code"].clone()
    }

    async fn tokens(&self, client: &str, code: &str) -> Value {
        let response = self
            .form(
                "/token",
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("client_id", client),
                    ("redirect_uri", CLAUDE_CALLBACK),
                    ("code_verifier", VERIFIER),
                    ("resource", &self.cfg.resource),
                ],
            )
            .await;
        assert_eq!(response.status(), 200);
        response.json().await.unwrap()
    }

    fn fleet_routes(&self) -> Vec<ProjectRoute> {
        self._fleet.routes.clone()
    }

    async fn rpc(&self, token: Option<&str>, body: Value) -> reqwest::Response {
        let mut request = self.http.post(format!("{}/mcp", self.base)).json(&body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        request.send().await.unwrap()
    }
}

#[tokio::test]
async fn the_oauth_flow_works_end_to_end() {
    let live = start().await;

    // No token: 401 that points at the resource metadata.
    let denied = live
        .rpc(
            None,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        )
        .await;
    assert_eq!(denied.status(), 401);
    let challenge = denied.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        challenge.starts_with("Bearer resource_metadata=\""),
        "{challenge}"
    );
    assert!(challenge.contains("/.well-known/oauth-protected-resource/mcp"));

    // Discovery: the resource is the connector URL, the AS is this origin, PKCE S256 only.
    let prm: Value = live
        .http
        .get(format!(
            "{}/.well-known/oauth-protected-resource",
            live.base
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prm["resource"], live.cfg.resource);
    assert_eq!(prm["authorization_servers"], json!([live.cfg.origin]));
    let meta: Value = live
        .http
        .get(format!(
            "{}/.well-known/oauth-authorization-server",
            live.base
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(meta["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(
        meta["token_endpoint_auth_methods_supported"],
        json!(["none"])
    );
    assert_eq!(
        meta["registration_endpoint"],
        format!("{}/register", live.cfg.origin)
    );

    // Only the fixed Host is answered.
    let stray = live
        .http
        .get(format!(
            "{}/.well-known/oauth-authorization-server",
            live.base
        ))
        .header("host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(stray.status(), 421);

    // Registration: a foreign redirect is refused, claude.ai's is accepted.
    let foreign = live
        .http
        .post(format!("{}/register", live.base))
        .json(&json!({ "redirect_uris": ["https://evil.example/cb"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), 400);
    assert_eq!(
        foreign.json::<Value>().await.unwrap()["error"],
        "invalid_redirect_uri"
    );
    let client = live.register().await;

    // The sign-in page names the redirect host and issues nothing.
    let challenge = oauth::s256(VERIFIER);
    let query = encode(&[
        ("response_type", "code"),
        ("client_id", &client),
        ("redirect_uri", CLAUDE_CALLBACK),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("state", "st4te"),
        ("resource", &live.cfg.resource),
    ]);
    let page = live
        .http
        .get(format!("{}/authorize?{query}", live.base))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    let page = page.text().await.unwrap();
    assert!(
        page.contains("claude.ai")
            && page.contains("pairing_code")
            && page.contains("alpha")
            && !page.contains("fmcp_code")
    );

    // A wrong audience is refused at authorize, with no pairing code needed to learn it.
    let wrong = live
        .form(
            "/authorize",
            &live.authorize_pairs(&client, &challenge, "https://other.example/mcp", "X"),
        )
        .await;
    assert_eq!(wrong.status(), 302);
    assert!(
        wrong.headers()["location"]
            .to_str()
            .unwrap()
            .contains("error=invalid_target")
    );
    // A wrong pairing code is refused; a right one works once.
    let bad = live
        .form(
            "/authorize",
            &live.authorize_pairs(&client, &challenge, &live.cfg.resource, "AAAAA-AAAAA"),
        )
        .await;
    assert_eq!(bad.status(), 403);
    let code = live.authorize(&client).await;

    // The token endpoint checks PKCE and the audience, then issues.
    let wrong_verifier = live
        .form(
            "/token",
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("client_id", &client),
                ("redirect_uri", CLAUDE_CALLBACK),
                ("code_verifier", &"v".repeat(50)),
            ],
        )
        .await;
    assert_eq!(wrong_verifier.status(), 400);
    assert_eq!(
        wrong_verifier.json::<Value>().await.unwrap()["error"],
        "invalid_grant"
    );
    let code = live.authorize(&client).await;
    let wrong_resource = live
        .form(
            "/token",
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("client_id", &client),
                ("redirect_uri", CLAUDE_CALLBACK),
                ("code_verifier", VERIFIER),
                ("resource", "https://other.example/mcp"),
            ],
        )
        .await;
    assert_eq!(
        wrong_resource.json::<Value>().await.unwrap()["error"],
        "invalid_target"
    );
    let code = live.authorize(&client).await;
    let issued = live.tokens(&client, &code).await;
    assert_eq!(issued["token_type"], "Bearer");
    assert_eq!(issued["scope"], "ferry:read ferry:write");
    let access = issued["access_token"].as_str().unwrap().to_string();
    let refresh = issued["refresh_token"].as_str().unwrap().to_string();

    // The token opens /mcp: initialize negotiates 2025-06-18, tools/list has the project
    // argument, ferry_join lists the two Worker/Member seats and not the Orchestrator one.
    let init = live.rpc(Some(&access), json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } })).await;
    assert_eq!(init.status(), 200);
    let init: Value = init.json().await.unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("iroh")
    );
    let note = live
        .rpc(
            Some(&access),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        )
        .await;
    assert_eq!(note.status(), 202);
    let list: Value = live
        .rpc(
            Some(&access),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        )
        .await
        .json()
        .await
        .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(
        |t| t["name"] == "ferry_join" && t["inputSchema"]["properties"]["project"].is_object()
    ));
    let join: Value = live.rpc(Some(&access), json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "ferry_join", "arguments": {} } })).await.json().await.unwrap();
    assert_eq!(
        levels(&join["result"]),
        [pair("alpha", "worker"), pair("beta", "member")]
    );

    // GET is not offered, and a body over the cap is refused.
    assert_eq!(
        live.http
            .get(format!("{}/mcp", live.base))
            .bearer_auth(&access)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    let big = live
        .http
        .post(format!("{}/mcp", live.base))
        .bearer_auth(&access)
        .body(vec![b' '; 2 << 20])
        .send()
        .await;
    // The server answers 413 before reading the body; on Windows the client can see the
    // connection closed first, which is the same refusal.
    if let Ok(big) = big {
        assert_eq!(big.status(), 413);
    }

    // Refresh rotates.
    let rotated = live
        .form(
            "/token",
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
                ("client_id", &client),
            ],
        )
        .await;
    assert_eq!(rotated.status(), 200);
    let rotated: Value = rotated.json().await.unwrap();
    let (access2, refresh2) = (
        rotated["access_token"].as_str().unwrap().to_string(),
        rotated["refresh_token"].as_str().unwrap().to_string(),
    );
    assert_ne!(refresh, refresh2);
    let ping = live
        .rpc(
            Some(&access2),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "ping" }),
        )
        .await;
    assert_eq!(ping.status(), 200);

    // Replaying the spent refresh token is invalid_grant and kills the whole grant.
    let replay = live
        .form(
            "/token",
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
                ("client_id", &client),
            ],
        )
        .await;
    assert_eq!(replay.status(), 400);
    assert_eq!(
        replay.json::<Value>().await.unwrap()["error"],
        "invalid_grant"
    );
    let after = live
        .rpc(
            Some(&access2),
            json!({ "jsonrpc": "2.0", "id": 5, "method": "ping" }),
        )
        .await;
    assert_eq!(after.status(), 401);
    let dead = live
        .form(
            "/token",
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh2),
                ("client_id", &client),
            ],
        )
        .await;
    assert_eq!(
        dead.json::<Value>().await.unwrap()["error"],
        "invalid_grant"
    );
}

#[tokio::test]
async fn a_token_for_another_audience_is_not_accepted() {
    let live = start().await;
    let client = live.register().await;
    let code = live.authorize(&client).await;
    let issued = live.tokens(&client, &code).await;
    let access = issued["access_token"].as_str().unwrap();
    assert_eq!(
        live.rpc(
            Some(access),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" })
        )
        .await
        .status(),
        200
    );
    // The same server restarted under a different public name does not honour it: the
    // grant's audience no longer equals the resource.
    let other = Config::new(
        format!("127.0.0.1:{}", live.cfg.host.rsplit(':').next().unwrap())
            .parse()
            .unwrap(),
        Some("https://elsewhere.example"),
        APP,
        live.cfg.state_dir.clone(),
    )
    .unwrap();
    let store = oauth::Store::open(&other.state_dir).unwrap();
    assert!(store.verify_access(access, &live.cfg.resource, APP, oauth::unix_now()));
    assert!(!store.verify_access(access, &other.resource, APP, oauth::unix_now()));
    // A garbage token and a token for another identity are both 401.
    assert_eq!(
        live.rpc(
            Some("fmcp_at_nope"),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" })
        )
        .await
        .status(),
        401
    );
    assert!(!store.verify_access(
        access,
        &live.cfg.resource,
        "someone-else",
        oauth::unix_now()
    ));
}

#[tokio::test]
async fn five_wrong_pairing_codes_lock_the_login() {
    let live = start().await;
    let client = live.register().await;
    let challenge = oauth::s256(VERIFIER);
    for _ in 0..oauth::LOCKOUT_FAILURES {
        let wrong = live
            .form(
                "/authorize",
                &live.authorize_pairs(&client, &challenge, &live.cfg.resource, "ZZZZZ-ZZZZZ"),
            )
            .await;
        assert_eq!(wrong.status(), 403);
    }
    let pairing = oauth::mint_pairing_code(&live.cfg.state_dir, oauth::unix_now()).unwrap();
    let locked = live
        .form(
            "/authorize",
            &live.authorize_pairs(&client, &challenge, &live.cfg.resource, &pairing),
        )
        .await;
    assert_eq!(locked.status(), 429);
}

#[tokio::test]
async fn http_pairing_is_still_required_and_a_paired_app_gets_its_own_worker_identity() {
    let live = start_as("").await;
    assert!(live.cfg.per_app());
    let client = live.register().await;

    // Pairing is still the gate: no token, no /mcp; a wrong code, no authorization code.
    let denied = live
        .rpc(
            None,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        )
        .await;
    assert_eq!(denied.status(), 401);
    let challenge = oauth::s256(VERIFIER);
    let wrong = live
        .form(
            "/authorize",
            &live.authorize_pairs(&client, &challenge, &live.cfg.resource, "not-a-code"),
        )
        .await;
    assert_eq!(wrong.status(), 403);
    let me = mcp_agent::app_name(Some("Claude"));
    for route in &live.fleet_routes() {
        let roster = ferryman_channel::read_agent_roster(&route.communications).unwrap();
        assert!(
            !roster.iter().any(|a| a.name == me),
            "nothing is seated before the human says yes"
        );
    }

    // The right code: the app is given an identity, seated as a Worker, bound to its token.
    let code = live.authorize(&client).await;
    let issued = live.tokens(&client, &code).await;
    let access = issued["access_token"].as_str().unwrap().to_string();
    let init = live
        .rpc(
            Some(&access),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
        )
        .await;
    assert_eq!(init.status(), 200);
    let join: Value = live
        .rpc(
            Some(&access),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "ferry_join", "arguments": {} } }),
        )
        .await
        .json()
        .await
        .unwrap();
    let data = &join["result"]["structuredContent"];
    assert_eq!(data["agent"], me);
    assert_eq!(data["level"], "worker");
    assert_eq!(data["total"], 3);
    for route in &live.fleet_routes() {
        assert_eq!(
            access::level_of(&route.communications, &route.project_id, &me),
            Level::Worker
        );
        let roster = ferryman_channel::read_agent_roster(&route.communications).unwrap();
        assert_eq!(
            roster.iter().find(|a| a.name == me).unwrap().role,
            access::APP_ROLE
        );
    }
}

// -- one-tap approval on Telegram ---------------------------------------------------------

impl Live {
    fn phone_pairs<'a>(&'a self, client: &'a str, challenge: &'a str) -> Vec<(&'a str, &'a str)> {
        let mut pairs = self.authorize_pairs(client, challenge, &self.cfg.resource, "");
        pairs.retain(|(k, _)| *k != "pairing_code");
        pairs.push(("via", "telegram"));
        pairs
    }

    /// Ask for approval on the phone; the wait cookie and the Approve / Deny callback data.
    async fn ask_phone(&self, client: &str) -> (String, String, String) {
        let challenge = oauth::s256(VERIFIER);
        let asked = self
            .form("/authorize", &self.phone_pairs(client, &challenge))
            .await;
        assert_eq!(asked.status(), 303);
        assert_eq!(asked.headers()["location"], "/authorize/wait");
        let cookie = asked.headers()["set-cookie"].to_str().unwrap().to_string();
        assert!(cookie.contains("HttpOnly") && cookie.contains("Path=/authorize"));
        let cookie = cookie.split(';').next().unwrap().to_string();
        let sent = self.phone.as_ref().unwrap().sent.lock().unwrap().clone();
        let (chat, text, buttons) = sent.last().unwrap().clone();
        assert_eq!(chat, JOSH_TG);
        assert!(
            text.contains("wants to connect to Ferryman as claude-ai"),
            "{text}"
        );
        assert!(text.contains("2 projects"), "{text}");
        // Nothing secret in the message: no cookie value, no challenge.
        let wait_value = cookie.split_once('=').unwrap().1;
        assert!(!text.contains(wait_value) && !text.contains(&challenge));
        (cookie, buttons[0].1.clone(), buttons[1].1.clone())
    }

    async fn wait(&self, cookie: &str) -> reqwest::Response {
        self.http
            .get(format!("{}/authorize/wait", self.base))
            .header("cookie", cookie)
            .send()
            .await
            .unwrap()
    }
}

fn code_from(response: &reqwest::Response) -> std::collections::HashMap<String, String> {
    let location = response.headers()["location"].to_str().unwrap();
    assert!(location.starts_with(CLAUDE_CALLBACK), "{location}");
    url::Url::parse(location)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

#[tokio::test]
async fn one_tap_on_telegram_completes_the_login_once() {
    let live = start_with_phone().await;
    let client = live.register().await;
    let challenge = oauth::s256(VERIFIER);
    let page = live
        .http
        .get(format!(
            "{}/authorize?{}",
            live.base,
            encode(&live.phone_pairs(&client, &challenge))
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("Send approval to my phone"));
    assert!(page.contains("Use a pairing code instead"));

    let (cookie, approve, _) = live.ask_phone(&client).await;
    // Waiting: the page reloads itself, and no code exists yet.
    let waiting = live.wait(&cookie).await;
    assert_eq!(waiting.status(), 200);
    assert_eq!(waiting.headers()["refresh"], "2");
    assert!(waiting.text().await.unwrap().contains("Check your phone"));

    // Josh taps Approve in his chat; the message is edited to say so.
    assert_eq!(
        live.app.press(&approve, JOSH_TG, JOSH_TG).await.as_deref(),
        Some("Approved")
    );
    let edited = live.phone.as_ref().unwrap().edited.lock().unwrap().clone();
    assert_eq!(edited.len(), 1);
    assert!(edited[0].2.starts_with("Approved"));

    // The next poll carries the browser on with a code bound to the request's PKCE.
    let done = live.wait(&cookie).await;
    assert_eq!(done.status(), 302);
    let query = code_from(&done);
    assert_eq!(query["state"], "st4te");
    let tokens = live.tokens(&client, &query["code"]).await;
    assert!(tokens["access_token"].is_string());

    // Replays: the same wait cookie gives no second code, a second tap changes nothing.
    assert_eq!(live.wait(&cookie).await.status(), 409);
    assert_eq!(
        live.app.press(&approve, JOSH_TG, JOSH_TG).await.as_deref(),
        Some("Already answered")
    );
    // No cookie at all: nothing is waiting.
    assert_eq!(live.wait("other=1").await.status(), 400);
}

#[tokio::test]
async fn deny_on_telegram_refuses_the_app() {
    let live = start_with_phone().await;
    let client = live.register().await;
    let (cookie, _, deny) = live.ask_phone(&client).await;
    assert_eq!(
        live.app.press(&deny, JOSH_TG, JOSH_TG).await.as_deref(),
        Some("Denied")
    );
    let refused = live.wait(&cookie).await;
    assert_eq!(refused.status(), 302);
    let query = code_from(&refused);
    assert_eq!(query["error"], "access_denied");
    assert_eq!(query["state"], "st4te");
    assert!(!query.contains_key("code"));
}

#[tokio::test]
async fn only_the_operator_in_their_chat_can_approve() {
    let live = start_with_phone().await;
    let client = live.register().await;
    let (cookie, approve, _) = live.ask_phone(&client).await;
    // Someone else, even in the right chat.
    assert_eq!(
        live.app.press(&approve, 666, JOSH_TG).await.as_deref(),
        Some("You are not an approver for this Ferryman")
    );
    // Josh, but in another chat (a forwarded message, a group).
    assert_eq!(
        live.app.press(&approve, JOSH_TG, -100_123).await.as_deref(),
        Some("Answer in the chat the request was sent to")
    );
    // Not a login button at all.
    assert_eq!(live.app.press("p:alpha", JOSH_TG, JOSH_TG).await, None);
    assert_eq!(live.wait(&cookie).await.status(), 200, "still waiting");
    // A second request from the same app while one waits is refused.
    let challenge = oauth::s256(VERIFIER);
    let again = live
        .form("/authorize", &live.phone_pairs(&client, &challenge))
        .await;
    assert_eq!(again.status(), 429);
}

#[tokio::test]
async fn an_approved_code_needs_the_requests_own_pkce_verifier() {
    let live = start_with_phone().await;
    let client = live.register().await;
    let (cookie, approve, _) = live.ask_phone(&client).await;
    live.app.press(&approve, JOSH_TG, JOSH_TG).await;
    let query = code_from(&live.wait(&cookie).await);
    let stolen = live
        .form(
            "/token",
            &[
                ("grant_type", "authorization_code"),
                ("code", &query["code"]),
                ("client_id", &client),
                ("redirect_uri", CLAUDE_CALLBACK),
                (
                    "code_verifier",
                    "another-verifier-another-verifier-another-verif",
                ),
                ("resource", &live.cfg.resource),
            ],
        )
        .await;
    assert_eq!(stolen.status(), 400);
    assert_eq!(
        stolen.json::<Value>().await.unwrap()["error"],
        "invalid_grant"
    );
}

#[tokio::test]
async fn a_press_the_telegram_bridge_hands_off_is_taken() {
    let live = start_with_phone().await;
    let client = live.register().await;
    let (cookie, approve, _) = live.ask_phone(&client).await;
    let (tap, yes) = crate::mcp_approval::parse_callback(&approve).unwrap();
    assert!(yes);
    // What `ferry telegram` writes when it, not the server, received the press.
    ferryman_channel::mcp_pairing::write_private(
        &live
            .cfg
            .state_dir
            .join(crate::mcp_telegram::HANDOFF_DIR)
            .join("x.json"),
        &serde_json::to_vec(&crate::mcp_telegram::HandedOff {
            tap: tap.to_string(),
            approve: true,
            from: JOSH_TG,
            chat: JOSH_TG,
        })
        .unwrap(),
    )
    .unwrap();
    let done = live.wait(&cookie).await;
    assert_eq!(done.status(), 302);
    assert!(code_from(&done).contains_key("code"));
}

#[tokio::test]
async fn without_telegram_the_page_offers_codes_only() {
    let live = start().await;
    let client = live.register().await;
    let challenge = oauth::s256(VERIFIER);
    let asked = live
        .form("/authorize", &live.phone_pairs(&client, &challenge))
        .await;
    assert_eq!(asked.status(), 400);
    let body = asked.text().await.unwrap();
    assert!(body.contains("Phone approval is not set up"));
    assert!(!body.contains("Send approval to my phone"));
    assert!(body.contains("Show pairing code"));
}

// -- pairing codes: clear errors, and codes minted elsewhere ------------------------------

#[tokio::test]
async fn pairing_codes_say_why_they_fail_and_work_from_another_state_directory() {
    let live = start().await;
    let client = live.register().await;
    let challenge = oauth::s256(VERIFIER);
    let try_code = |code: String| {
        let live = &live;
        let client = client.clone();
        let challenge = challenge.clone();
        async move {
            live.form(
                "/authorize",
                &live.authorize_pairs(&client, &challenge, &live.cfg.resource, &code),
            )
            .await
        }
    };

    // Minted where `ferry pair` would put it from another environment: the machine state
    // directory's mcp-http, not the directory this server was started with.
    let elsewhere = ferryman_channel::licensing::machine_state_dir()
        .unwrap()
        .join(ferryman_channel::mcp_pairing::SUBDIR);
    assert_ne!(elsewhere, live.cfg.state_dir);
    let code = ferryman_channel::mcp_pairing::mint_code(&elsewhere, oauth::unix_now()).unwrap();
    assert_eq!(try_code(code.clone()).await.status(), 302);

    let used = try_code(code).await;
    assert_eq!(used.status(), 403);
    assert!(used.text().await.unwrap().contains("already used"));

    let old = ferryman_channel::mcp_pairing::mint_code(
        &live.cfg.state_dir,
        oauth::unix_now() - ferryman_channel::mcp_pairing::PAIRING_SECS - 5,
    )
    .unwrap();
    let expired = try_code(old).await;
    assert_eq!(expired.status(), 403);
    assert!(expired.text().await.unwrap().contains("expired"));

    let unknown = try_code("ABCDE-FGHJK".into()).await;
    assert_eq!(unknown.status(), 403);
    let text = unknown.text().await.unwrap();
    assert!(text.contains("not one this Ferryman made"));
    assert!(text.contains("ferry pair") && text.contains("Show pairing code"));
}
