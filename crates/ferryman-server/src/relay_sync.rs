//! `ferry relay sync`: a home machine's side of the relay (ADR 0039, step 4).
//!
//! Each run, while the machine is on:
//! 1. pushes the master-signed key list (`<fleet>/relay.json`) to the relay;
//! 2. seals the open asks of every project to the phone and replaces this machine's slot;
//! 3. takes the phone's new answers, opens them, and files each one that holds in its
//!    project's channel as a normal answer (`josh via phone-josh`). Channel sync carries it
//!    to the other machine; either machine may do this alone, and the first answer wins.
//!
//! What the phone sees and sends, before sealing, is [`AskList`] and [`AnswerEnvelope`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use ferryman_channel::relay::{self, KeyList, ROLE_HOME, ROLE_PHONE, Sealed};
use ferryman_channel::secrets::EncryptionIdentity;
use ferryman_channel::{AgentIdentity, ProjectRoute, questions};
use serde::{Deserialize, Serialize};

pub const DEFAULT_URL: &str = "https://relay.ferryman.im";
/// The key list's file in the fleet folder, written at admit time ("make this phone a signer").
pub const KEY_LIST_FILE: &str = "relay.json";

/// The fleet's relay settings, beside the key list in the fleet folder.
pub const CONFIG_FILE: &str = "relay-config.json";

/// One open ask, as the phone shows it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Ask {
    pub project: String,
    pub id: String,
    pub kind: String,
    pub text: String,
    pub options: Vec<String>,
    pub asked_by: String,
    pub asked_at: DateTime<Utc>,
    /// The same request in plain words, when the lead wrote them. The phone shows these and
    /// keeps `text` one tap away; it signs over `text` and `options` as ever.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain: Option<ferryman_channel::cards::Plain>,
}
// No `shown` here on purpose: the phone computes [`questions::shown_hash`] itself from the
// id, text and options it displays, so a relay that rewrote the list cannot make the phone
// sign for words it never showed.

/// What a home machine seals to the phone.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AskList {
    pub machine: String,
    pub made_at: DateTime<Utc>,
    pub asks: Vec<Ask>,
    /// The concierge conversation (Duet replacement): last [`CHAT_LINES`] lines, oldest
    /// first. Older apps ignore it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chat: Vec<ChatLine>,
    /// The master-signed relay key list, so a browser (which the relay never tells) learns
    /// which home keys to seal its messages to, and can check the master's signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_list: Option<KeyList>,
    /// `project/id` of what is over here: answered, or closed by the lead. Each home machine
    /// sends its own list and they sync a moment apart, so a phone that joined the lists got an
    /// answered card back from the machine that had not heard yet. One machine saying it is
    /// over is enough.
    #[serde(default)]
    pub settled: Vec<String>,
}

/// Times only, left readable in front of the sealed list: the phone's background check has no
/// key that opens the list without Josh's fingerprint, so this is all it can go by to alert him
/// while the app is closed. It tells the relay when something came, never what.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct News {
    /// Unix seconds of the newest concierge line worth an alert (0: none). A `notice` ("X is
    /// done") is not one: it waits in the chat.
    pub chat: i64,
    /// Whether that line is the morning brief.
    pub brief: bool,
    /// Unix seconds of the newest open ask (0: none).
    pub ask: i64,
}

fn news(asks: &AskList) -> News {
    let newest = asks
        .chat
        .iter()
        .filter(|l| l.who != "josh" && l.kind != "notice")
        .filter_map(|l| Some((DateTime::parse_from_rfc3339(&l.at).ok()?.timestamp(), l)))
        .max_by_key(|(at, _)| *at);
    News {
        chat: newest.as_ref().map_or(0, |(at, _)| *at),
        brief: newest.is_some_and(|(_, l)| l.kind == "brief"),
        ask: asks
            .asks
            .iter()
            .map(|a| a.asked_at.timestamp())
            .max()
            .unwrap_or(0),
    }
}

/// What goes in the `asks` mailbox. `news` stays first: the phone reads only the first bytes.
#[derive(Serialize)]
struct AskBlob {
    news: News,
    #[serde(flatten)]
    sealed: Sealed,
}

/// What the phone seals to the home machines: one signed answer.
///
/// The phone signs `answer` with its Keystore key over the v2 answer payload:
/// `ferryman-answer-v2\n{question_id}\n{project_id}\n{by}\n{answered_at}\n{shown}\n{answer}`,
/// where `answered_at` is RFC 3339 in UTC with whole seconds (`2026-12-08T04:21:04+00:00`),
/// exactly as it appears in the JSON.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerEnvelope {
    pub answer: questions::Answer,
}

/// What a run did, for the log.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub asks: usize,
    pub filed: usize,
    pub already: usize,
    pub refused: Vec<String>,
    /// Chat messages filed as concierge orders this run.
    pub chats: usize,
    /// A chat message is waiting for the concierge's answer: sync again in seconds.
    pub chat_waiting: bool,
}

/// Everything a run needs, gathered by [`home`] from the ferry root, or by a test.
pub struct Home {
    pub identity: AgentIdentity,
    /// This fleet's owner id on the shared relay: the SHA-256 of the master's public key,
    /// in hex (ADR 0039 amendment). Every mailbox path carries it.
    pub owner: String,
    /// Whether this fleet's master is the relay's release owner. Only the release owner
    /// puts the app files on `/v1/app`; any other owner skips that step quietly.
    pub release_owner: bool,
    pub encryption: EncryptionIdentity,
    pub list: KeyList,
    pub routes: Vec<ProjectRoute>,
    /// Answers already taken, by name: kept so a run does not fetch them again.
    pub seen_file: PathBuf,
    /// The concierge's conversation file (`<fleet>/concierge/conversation.jsonl`).
    pub chat_file: Option<PathBuf>,
}

/// The fleet's relay settings (`<fleet>/relay-config.json`), all optional.
#[derive(Debug, Default, Deserialize)]
pub struct Config {
    /// Where the relay is. Unset means [`DEFAULT_URL`].
    pub url: Option<String>,
    /// The owner id allowed to put the app files there. Unset means this fleet: a fleet
    /// that points at someone else's relay sets it to that relay's release owner.
    pub release_owner: Option<String>,
}

/// The fleet's relay settings, or the defaults when there is no file (or it is unreadable:
/// a broken settings file must not stop a sync against the default relay).
#[must_use]
pub fn config(root: &ferryman_channel::ferry::Root) -> Config {
    std::fs::read(root.fleet_dir().join(CONFIG_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The relay address from the fleet settings, defaulting to [`DEFAULT_URL`]. `--url` on the
/// command line still wins over this.
#[must_use]
pub fn configured_url(root: &ferryman_channel::ferry::Root) -> String {
    config(root)
        .url
        .map(|url| url.trim().trim_end_matches('/').to_string())
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| DEFAULT_URL.to_string())
}

fn is_release_owner(settings: &Config, owner: &str) -> bool {
    settings
        .release_owner
        .as_ref()
        .is_none_or(|named| named.eq_ignore_ascii_case(owner))
}

/// Gather this machine's [`Home`] from the ferry root.
///
/// # Errors
/// No fleet folder or key list yet, a list the fleet's master did not sign, or this machine
/// is not on it.
pub fn home(root: &ferryman_channel::ferry::Root) -> Result<Home> {
    let identity = ferryman_ops::fleethome::machine_identity(root)?;
    let encryption = EncryptionIdentity::load_or_create(identity.name(), &root.fleet_local())?;
    let path = root.fleet_dir().join(KEY_LIST_FILE);
    let list: KeyList = serde_json::from_slice(&std::fs::read(&path).with_context(|| {
        format!(
            "no relay key list at {} yet: Josh signs in once (app or dashboard) on the master's machine to start it",
            path.display()
        )
    })?)
    .context("read the relay key list")?;
    let fleet = ferryman_channel::fleethome::route(root);
    let master = ferryman_channel::master::read_master(&fleet)?
        .context("the fleet has no master to have signed the relay key list")?;
    let master_key = fleet
        .agents
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(&master.master))
        .and_then(|a| a.public_key.clone())
        .context("the fleet master's key is not on the fleet roster")?;
    if !relay::key_list_holds(&list, &master.master, &master_key) {
        bail!(
            "{} is not signed by the fleet's master, {}",
            path.display(),
            master.master
        );
    }
    // A list older than one this machine has already used is refused: anyone who can write
    // the synced fleet folder could otherwise put back the list from before a phone was revoked.
    let mark = root.fleet_local().join("relay-issued.txt");
    let held = std::fs::read_to_string(&mark)
        .ok()
        .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
        .map(|t| t.with_timezone(&Utc));
    if held.is_some_and(|held| list.issued_at < held) {
        bail!(
            "{} is older than the relay key list this machine already used",
            path.display()
        );
    }
    if held != Some(list.issued_at) {
        std::fs::create_dir_all(root.fleet_local())?;
        std::fs::write(&mark, list.issued_at.to_rfc3339())?;
    }
    // Only projects this master masters: another master's ask text never goes to the phone.
    // The fleet home too: its cards (custody: set up a project, a relay home) are the
    // master's, and a new project has no master of its own to answer in.
    let routes = root
        .projects()
        .iter()
        .filter_map(|entry| entry.route(root).ok().map(|(route, _)| route))
        .chain(std::iter::once(fleet.clone()))
        .filter(|route| {
            ferryman_channel::master::read_master(route)
                .ok()
                .flatten()
                .is_some_and(|m| m.master.eq_ignore_ascii_case(&master.master))
        })
        .collect();
    let owner = ferryman_channel::relay::owner_id(&master_key);
    let settings = config(root);
    let release_owner = is_release_owner(&settings, &owner);
    Ok(Home {
        identity,
        owner,
        release_owner,
        encryption,
        list,
        routes,
        seen_file: root.fleet_local().join("relay-seen.json"),
        chat_file: Some(root.fleet_dir().join("concierge").join(CHAT_FILE)),
    })
}

/// How long a settled ask is named in the list, counted from when it was asked.
const SETTLED_DAYS: i64 = 45;

/// The phone's approval key (`phone-<master>`, ADR 0039).
const PHONE: &str = "phone-josh";

/// Whether an answer signed on the phone can take effect in this project at all. Where it
/// cannot (the fleet's own setup cards), the card stays on the dashboard: shown on the phone,
/// every tap would be refused and the card would come back (14 Dec 2026, five times).
fn phone_may_answer(route: &ProjectRoute) -> bool {
    use ferryman_channel::{delegation, master};
    master::read_master(route).ok().flatten().is_some_and(|m| {
        [delegation::IMPROVE, delegation::ANSWERS]
            .iter()
            .any(|scope| {
                delegation::authority(
                    &route.communications,
                    &route.project_id,
                    &m.master,
                    PHONE,
                    scope,
                    Utc::now(),
                )
                .allowed()
            })
    })
}

/// The open asks of every project: the dashboard's list, without the digest.
#[must_use]
pub fn ask_list(machine: &str, routes: &[ProjectRoute]) -> AskList {
    let mut asks: Vec<Ask> = routes
        .iter()
        .filter(|route| phone_may_answer(route))
        .flat_map(|route| {
            ferryman_channel::cards::for_master(route)
                .into_iter()
                // Every kind but the digest (ADR 0039, 9 Dec 2026); an engine-policy card
                // asked before its change was written down exactly stays on the dashboard.
                .filter(|(q, _)| {
                    questions::on_the_phone(&q.kind)
                        && ferryman_channel::policy::phone_ready(route, q)
                })
                .map(|(q, plain)| Ask {
                    project: route.project_id.clone(),
                    id: q.id,
                    kind: q.kind,
                    text: q.text,
                    options: q.options,
                    asked_by: q.asked_by,
                    asked_at: q.asked_at,
                    plain,
                })
        })
        .collect();
    asks.sort_by_key(|a| a.asked_at);
    let since = Utc::now() - chrono::Duration::days(SETTLED_DAYS);
    let settled = routes
        .iter()
        .flat_map(|route| {
            questions::list(route)
                .into_iter()
                .filter(move |(q, answer)| {
                    q.asked_at > since
                        && questions::on_the_phone(&q.kind)
                        && (answer.is_some() || ferryman_channel::cards::is_closed(route, q))
                })
                .map(|(q, _)| format!("{}/{}", route.project_id, q.id))
        })
        .collect();
    AskList {
        machine: machine.to_string(),
        made_at: Utc::now(),
        asks,
        chat: Vec::new(),
        key_list: None,
        settled,
    }
}

fn sealing_keys(list: &KeyList, role: &str) -> Vec<String> {
    list.keys
        .iter()
        .filter(|k| k.role == role)
        .filter_map(|k| k.encryption_key.clone())
        .collect()
}

struct Client<'a> {
    http: reqwest::Client,
    base: String,
    identity: &'a AgentIdentity,
}

impl Client<'_> {
    async fn send(&self, method: &str, path: &str, body: Vec<u8>) -> Result<(u16, Vec<u8>)> {
        // The relay takes each signed request once, so two identical ones in one second
        // would be refused: a nonce in the query makes every request its own.
        let path = &format!("{path}?n={}", uuid::Uuid::new_v4().simple());
        let method_value = reqwest::Method::from_bytes(method.as_bytes())?;
        let mut request = self
            .http
            .request(method_value, format!("{}{path}", self.base))
            .body(body.clone());
        for (name, value) in relay::sign_request(self.identity, method, path, &body) {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("{method} {path}"))?;
        let status = response.status().as_u16();
        Ok((status, response.bytes().await?.to_vec()))
    }
}

fn read_seen(path: &Path) -> BTreeMap<String, i64> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Answers fetched in one run at most, so a hostile listing cannot make a run endless.
const MAX_PER_RUN: usize = 500;

/// One run against the relay at `base` (no trailing slash).
///
/// # Errors
/// The relay cannot be reached, or refuses this machine.
pub async fn sync_once(home: &Home, base: &str) -> Result<Report> {
    let client = Client {
        http: reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()?,
        base: base.trim_end_matches('/').to_string(),
        identity: &home.identity,
    };
    let machine = home.identity.name().to_ascii_lowercase();
    if !home
        .list
        .keys
        .iter()
        .any(|k| k.role == ROLE_HOME && k.name.eq_ignore_ascii_case(&machine))
    {
        bail!("{machine} is not a home machine on the relay key list");
    }
    let mut report = Report::default();

    // 1. The key list. 409 means the relay already holds this one or a newer one. Sent
    // again only when it changed or ten minutes passed: a chat sync runs every 5 s, and the
    // relay allows 60 requests a minute per key.
    if keys_due(base, &home.list) {
        let (status, _) = client
            .send("PUT", "/v1/keys", serde_json::to_vec(&home.list)?)
            .await?;
        if !matches!(status, 204 | 409) {
            bail!("the relay refused the key list ({status})");
        }
        keys_sent(base, &home.list);
    }

    // 2. Asks, sealed to the phone.
    let phones = sealing_keys(&home.list, ROLE_PHONE);
    if !phones.is_empty() {
        let mut asks = ask_list(&machine, &home.routes);
        report.asks = asks.asks.len();
        let (chat, waiting) = conversation(home);
        asks.chat = chat;
        asks.key_list = Some(home.list.clone());
        report.chat_waiting = waiting;
        let sealed = relay::seal(&serde_json::to_vec(&asks)?, &phones)?;
        let (status, _) = client
            .send(
                "PUT",
                &format!("/v1/asks/{machine}"),
                serde_json::to_vec(&AskBlob {
                    news: news(&asks),
                    sealed,
                })?,
            )
            .await?;
        if status != 204 {
            bail!("the relay refused the asks ({status})");
        }
    }

    // 3. Answers.
    let (status, listing) = client.send("GET", "/v1/answers", Vec::new()).await?;
    if status != 200 {
        bail!("the relay refused the answer list ({status})");
    }
    #[derive(Deserialize)]
    struct Item {
        name: String,
    }
    let items: Vec<Item> = serde_json::from_slice(&listing)?;
    // Times are this machine's, never the relay's, so a hostile listing cannot pin entries.
    let now = Utc::now().timestamp();
    let mut seen = read_seen(&home.seen_file);
    seen.retain(|_, at| now - *at <= 31 * 86_400);
    let fresh = items
        .into_iter()
        .filter(|item| {
            ferryman_channel::is_safe_component(&item.name) && !seen.contains_key(&item.name)
        })
        .take(MAX_PER_RUN)
        .collect::<Vec<_>>();
    for item in fresh {
        // One blob that fails to arrive does not stop the rest; it is tried next run.
        let Ok((200, blob)) = client
            .send("GET", &format!("/v1/answers/{}", item.name), Vec::new())
            .await
        else {
            continue;
        };
        // A blob that is not for this machine, or never opens, is done with; an answer whose
        // project or question is not here yet is tried again next run.
        let plain = (blob.len() <= crate::relay::MAX_BLOB)
            .then(|| serde_json::from_slice::<Sealed>(&blob).ok())
            .flatten()
            .and_then(|sealed| relay::open(&sealed, &home.encryption).ok());
        // A chat message is its own kind: it never parses as an answer (no `answer` key),
        // and an answer never parses as a chat message (no `chat` key).
        if let Some(chat) = plain
            .as_deref()
            .and_then(|plain| serde_json::from_slice::<ChatEnvelope>(plain).ok())
        {
            match file_chat(home, &chat.chat) {
                Ok(ChatFiled::Filed) => {
                    report.chats += 1;
                    report.chat_waiting = true;
                }
                Ok(ChatFiled::Already) => {}
                Ok(ChatFiled::Refused(why)) => report.refused.push(format!("{}: {why}", item.name)),
                Err(error) => {
                    report
                        .refused
                        .push(format!("{}: {error:#} (will retry)", item.name));
                    continue;
                }
            }
            seen.insert(item.name, now);
            continue;
        }
        let opened = plain.and_then(|plain| serde_json::from_slice::<AnswerEnvelope>(&plain).ok());
        let Some(envelope) = opened else {
            seen.insert(item.name, now);
            continue;
        };
        let Some(route) = home
            .routes
            .iter()
            .find(|r| r.project_id == envelope.answer.project_id)
        else {
            report.refused.push(format!(
                "{}: no project {} here yet",
                item.name, envelope.answer.project_id
            ));
            continue;
        };
        match questions::accept_signed(route, &envelope.answer) {
            Ok(questions::Accepted::Filed) => report.filed += 1,
            Ok(questions::Accepted::Already) => report.already += 1,
            Ok(questions::Accepted::Refused(why)) => {
                report.refused.push(format!("{}: {why}", item.name))
            }
            Err(error) => {
                report
                    .refused
                    .push(format!("{}: {error:#} (will retry)", item.name));
                continue;
            }
        }
        seen.insert(item.name, now);
    }
    if let Some(parent) = home.seen_file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = home.seen_file.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(&seen)?)?;
    std::fs::rename(&tmp, &home.seen_file)?;
    Ok(report)
}

// --- The concierge chat (Duet replacement, Concierge app 1/3) ------------------------------
//
// The phone (and an admitted browser) seal a signed `ChatEnvelope` to the home machines
// through the same `answers` mailbox; home files each one as a new order in the concierge
// project, and seals the conversation back with the asks. A chat message is signed by the
// poll key (no fingerprint), so it can only ever become words for the concierge: never an
// answer, never an approval.

/// The project the concierge answers in.
pub const CHAT_PROJECT: &str = "concierge";
/// The agent every chat order is addressed to, so no other worker takes it.
pub const CHAT_AGENT: &str = "concierge";
/// The concierge's conversation, one JSON [`ChatLine`] a line, in `<fleet>/concierge/`.
pub const CHAT_FILE: &str = "conversation.jsonl";
/// The relay keys that may chat: the phone's poll key and an admitted browser.
pub const CHAT_SENDERS: &[&str] = &["phone-josh-poll", "phone-josh-web"];
/// Lines sealed to the phone.
pub const CHAT_LINES: usize = 100;
pub const MAX_CHAT_TEXT: usize = 8000;
/// A voice note: at most this many bytes and seconds. Sealing hex-encodes the base64, so a
/// sealed note is about 2.7 times its audio, and the relay takes 1 MB a blob.
pub const MAX_VOICE_BYTES: usize = 360 * 1024;
pub const MAX_VOICE_SECS: u32 = 300;
/// Base64 audio in one sealed list at most (sealed, twice that); older lines lose theirs first.
pub const MAX_LIST_AUDIO: usize = 300 * 1024;
/// A message older than this is refused: a captured blob cannot be filed a day later.
const CHAT_MAX_AGE_SECS: i64 = 24 * 3600;
/// Sync fast while a chat order this young waits for its answer.
pub const CHAT_FAST_SECS: i64 = 120;

/// What the phone or browser says, before sealing. See `ferryman-chat-v1` in [`chat_payload`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: String,
    #[serde(default)]
    pub text: String,
    /// RFC 3339, UTC, whole seconds, `+00:00`: signed exactly as it appears here.
    pub sent_at: String,
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<u32>,
    #[serde(default)]
    pub voice_reply: bool,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatEnvelope {
    pub chat: ChatMessage,
}

/// A button the concierge offers on a line: it answers an ask in the same list, through
/// the phone's fingerprint answer path, never through chat.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ChatButton {
    pub label: String,
    pub project: String,
    pub question: String,
    pub answer: String,
}

/// One line of the conversation, as the phone shows it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ChatLine {
    /// `josh` or `concierge`.
    pub who: String,
    #[serde(default)]
    pub text: String,
    /// RFC 3339.
    #[serde(default)]
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<String>,
    /// `sent`, `read`, `answered` or `notice`.
    #[serde(default)]
    pub state: String,
    /// `chat`, `brief`, `checkin`, `notice` or `draft`.
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<ChatButton>,
}

fn sha_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(bytes))
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// The words a chat message's sender signs:
/// `ferryman-chat-v1\n{id}\n{by}\n{sent_at}\n{sha256(text)}\n{sha256(audio bytes)}`.
///
/// # Errors
/// The audio is not base64.
pub fn chat_payload(message: &ChatMessage) -> Result<String> {
    use base64::Engine as _;
    let audio = match &message.audio {
        Some(audio) => b64()
            .decode(audio)
            .context("the voice note is not base64")?,
        None => Vec::new(),
    };
    Ok(format!(
        "ferryman-chat-v1\n{}\n{}\n{}\n{}\n{}",
        message.id,
        message.by,
        message.sent_at,
        sha_hex(message.text.as_bytes()),
        sha_hex(&audio)
    ))
}

/// ECDSA P-256 over SHA-256, DER or raw r||s, low-S only (as `check_p256` in the channel).
fn p256_holds(public_hex: &str, signature_hex: &str, payload: &str) -> bool {
    use p256::ecdsa::signature::Verifier as _;
    let Some(key) = hex::decode(public_hex)
        .ok()
        .and_then(|bytes| p256::ecdsa::VerifyingKey::from_sec1_bytes(&bytes).ok())
    else {
        return false;
    };
    let Ok(bytes) = hex::decode(signature_hex) else {
        return false;
    };
    let raw = (bytes.len() == 64)
        .then(|| p256::ecdsa::Signature::from_slice(&bytes).ok())
        .flatten();
    let der = p256::ecdsa::Signature::from_der(&bytes).ok();
    [raw, der].into_iter().flatten().any(|signature| {
        signature.normalize_s().is_none() && key.verify(payload.as_bytes(), &signature).is_ok()
    })
}

/// Whether a chat message holds: a chat key on the list signed it, recently, within the
/// limits. The voice note's bytes when it does; why not when it does not.
///
/// # Errors
/// Why the message is refused, in plain words.
pub fn check_chat(list: &KeyList, message: &ChatMessage) -> std::result::Result<Vec<u8>, String> {
    use base64::Engine as _;
    let by = message.by.to_ascii_lowercase();
    if !CHAT_SENDERS.contains(&by.as_str()) {
        return Err(format!("{} may not chat", message.by));
    }
    let Some(key) = list
        .keys
        .iter()
        .find(|k| k.role == ROLE_PHONE && k.name.eq_ignore_ascii_case(&by))
    else {
        return Err(format!("{} is not on the relay key list", message.by));
    };
    if message.id.len() != 32
        || !message
            .id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("the message id is not 32 lowercase hex characters".into());
    }
    let sent = DateTime::parse_from_rfc3339(&message.sent_at)
        .map(|t| t.with_timezone(&Utc))
        .map_err(|_| "the message time is not RFC 3339".to_string())?;
    if sent.format("%Y-%m-%dT%H:%M:%S+00:00").to_string() != message.sent_at {
        return Err("the message time is not UTC in whole seconds".into());
    }
    let age = Utc::now().signed_duration_since(sent).num_seconds();
    if !(-300..=CHAT_MAX_AGE_SECS).contains(&age) {
        return Err("the message is older than a day, or from the future".into());
    }
    if message.text.len() > MAX_CHAT_TEXT {
        return Err("the message is too long".into());
    }
    let audio = match &message.audio {
        Some(audio) => b64()
            .decode(audio)
            .map_err(|_| "the voice note is not base64".to_string())?,
        None => Vec::new(),
    };
    if audio.len() > MAX_VOICE_BYTES || message.duration_s.unwrap_or(0) > MAX_VOICE_SECS {
        return Err("the voice note is longer than 5 minutes".into());
    }
    if message.text.trim().is_empty() && audio.is_empty() {
        return Err("the message is empty".into());
    }
    let payload = chat_payload(message).map_err(|e| format!("{e:#}"))?;
    if !p256_holds(&key.public_key, &message.signature, &payload) {
        return Err(format!(
            "the message's signature does not hold for {}",
            message.by
        ));
    }
    Ok(audio)
}

/// What filing a chat message did.
#[derive(Debug, PartialEq, Eq)]
pub enum ChatFiled {
    Filed,
    Already,
    Refused(String),
}

/// File one chat message as a new order `app-<id>` in the concierge project, addressed to
/// the concierge and signed by this machine. The first machine to file it wins.
///
/// # Errors
/// No concierge project here yet, or the channel cannot be written: tried again next run.
pub fn file_chat(home: &Home, message: &ChatMessage) -> Result<ChatFiled> {
    let audio = match check_chat(&home.list, message) {
        Ok(audio) => audio,
        Err(why) => return Ok(ChatFiled::Refused(why)),
    };
    let Some(route) = home.routes.iter().find(|r| r.project_id == CHAT_PROJECT) else {
        bail!("no {CHAT_PROJECT} project here yet");
    };
    let id = format!("app-{}", message.id);
    if ferryman_channel::task_dir(route, &id)
        .join("order.json")
        .exists()
    {
        return Ok(ChatFiled::Already);
    }
    let seconds = message.duration_s.unwrap_or(0);
    let text = if message.text.trim().is_empty() {
        format!("[voice note, {seconds} s]")
    } else {
        message.text.clone()
    };
    let mut payload = serde_json::json!({
        "task": text,
        "kind": "chat",
        "from": message.by.to_ascii_lowercase(),
        "chat_id": message.id,
        "sent_at": message.sent_at,
        "voice_reply": message.voice_reply,
    });
    if !audio.is_empty() {
        let mime = message
            .audio_mime
            .clone()
            .unwrap_or_else(|| "audio/ogg".into());
        let name = if mime.contains("webm") {
            "voice.webm"
        } else {
            "voice.ogg"
        };
        payload["audio_mime"] = mime.into();
        payload["duration_s"] = seconds.into();
        let scratch =
            home.seen_file
                .with_file_name(format!("relay-chat-{}.{}", message.id, &name[6..]));
        std::fs::write(&scratch, &audio)?;
        let staged = ferryman_channel::order_files::stage(
            route,
            &id,
            &[ferryman_channel::order_files::FileSpec {
                source: scratch.clone(),
                name: name.into(),
            }],
            &[],
            &ferryman_channel::order_files::limits(route),
        );
        let _ = std::fs::remove_file(&scratch);
        ferryman_channel::order_files::attach(&mut payload, &staged?)?;
    }
    let mut order = ferryman_channel::Order {
        id: id.clone(),
        project_id: CHAT_PROJECT.into(),
        issued_by: home.identity.name().to_string(),
        assigned_to: Some(CHAT_AGENT.into()),
        created_at: Utc::now(),
        payload,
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
    home.identity.sign_order(&mut order);
    match ferryman_channel::issue_order(route, &order) {
        Ok(_) => Ok(ChatFiled::Filed),
        Err(error) => {
            ferryman_channel::order_files::discard(route, &id);
            if ferryman_channel::task_dir(route, &id)
                .join("order.json")
                .exists()
            {
                Ok(ChatFiled::Already)
            } else {
                Err(error)
            }
        }
    }
}

/// The conversation to seal to the phone, and whether a chat order still waits for its
/// answer (then the sync runs every few seconds).
///
/// Lines come from the concierge's own file; Josh's messages it has not taken yet come
/// from the orders, and every message of Josh's carries its order's state.
#[must_use]
pub fn conversation(home: &Home) -> (Vec<ChatLine>, bool) {
    use ferryman_channel::TaskState;
    let mut lines: Vec<ChatLine> = home
        .chat_file
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| {
            text.lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        })
        .unwrap_or_default();
    let mut waiting = false;
    let now = Utc::now();
    // ponytail: reads every concierge task each run; keep only recent app- orders if the
    // channel grows large enough for this to show.
    let tasks = home
        .routes
        .iter()
        .find(|r| r.project_id == CHAT_PROJECT)
        .and_then(|route| ferryman_channel::list_tasks(route).ok())
        .unwrap_or_default();
    for task in tasks.iter().filter(|t| t.order.id.starts_with("app-")) {
        let state = match task.state() {
            TaskState::Open | TaskState::Offered { .. } => "sent",
            TaskState::Claimed { .. } | TaskState::Stale { .. } => "read",
            _ => "answered",
        };
        if state != "answered"
            && now
                .signed_duration_since(task.order.created_at)
                .num_seconds()
                <= CHAT_FAST_SECS
        {
            waiting = true;
        }
        let id = &task.order.id;
        if let Some(line) = lines
            .iter_mut()
            .find(|l| l.who == "josh" && l.order.as_deref() == Some(id.as_str()))
        {
            line.state = state.into();
        } else {
            lines.push(ChatLine {
                who: "josh".into(),
                text: task
                    .order
                    .payload
                    .get("task")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                at: task.order.created_at.to_rfc3339(),
                order: Some(id.clone()),
                state: state.into(),
                kind: "chat".into(),
                duration_s: task
                    .order
                    .payload
                    .get("duration_s")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|s| u32::try_from(s).ok()),
                ..ChatLine::default()
            });
        }
    }
    // Stable by time; a line whose time does not parse keeps its place among the oldest.
    lines.sort_by_key(|l| {
        DateTime::parse_from_rfc3339(&l.at)
            .map(|t| t.timestamp_millis())
            .unwrap_or(i64::MIN)
    });
    let skip = lines.len().saturating_sub(CHAT_LINES);
    lines.drain(..skip);
    let mut budget = MAX_LIST_AUDIO;
    for line in lines.iter_mut().rev() {
        if let Some(audio) = &line.audio {
            if audio.len() <= budget {
                budget -= audio.len();
            } else {
                line.audio = None;
            }
        }
    }
    (lines, waiting)
}

/// The key lists this process has put on a relay, by relay: (base, issued_at, when).
static KEYS_SENT: std::sync::Mutex<Vec<(String, DateTime<Utc>, std::time::Instant)>> =
    std::sync::Mutex::new(Vec::new());

fn keys_due(base: &str, list: &KeyList) -> bool {
    let sent = KEYS_SENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    !sent
        .iter()
        .any(|(b, at, when)| b == base && *at == list.issued_at && when.elapsed().as_secs() < 600)
}

fn keys_sent(base: &str, list: &KeyList) {
    let mut sent = KEYS_SENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sent.retain(|(b, _, _)| b != base);
    sent.push((base.to_string(), list.issued_at, std::time::Instant::now()));
}

/// The first key list, before any phone is a signer: this machine alone, as home, signed by
/// the master. With it the relay takes this machine's writes, so the app's updates reach the
/// phone through the relay before the phone is set up (ADR 0039). Written only where no list
/// was ever used, so a deleted `relay.json` never quietly drops an admitted phone.
///
/// Called at the master's sign-in (the only time their key is open). Returns whether it wrote.
///
/// # Errors
/// The fleet folder or this machine's keys cannot be read, or the file cannot be written.
pub fn write_home_list(
    root: &ferryman_channel::ferry::Root,
    master: &AgentIdentity,
) -> Result<bool> {
    let path = root.fleet_dir().join(KEY_LIST_FILE);
    if path.exists() || root.fleet_local().join("relay-issued.txt").exists() {
        return Ok(false);
    }
    // Only the fleet's master, by name and by the key on the roster: the list is theirs.
    let fleet = ferryman_channel::fleethome::route(root);
    let Some(named) = ferryman_channel::master::read_master(&fleet)?.map(|m| m.master) else {
        return Ok(false);
    };
    let on_roster = fleet
        .agents
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(&named))
        .and_then(|a| a.public_key.clone());
    if !named.eq_ignore_ascii_case(master.name())
        || on_roster.as_deref() != Some(master.public_key_hex().as_str())
    {
        return Ok(false);
    }
    let machine = ferryman_ops::fleethome::machine_identity(root)?;
    let encryption = EncryptionIdentity::load_or_create(machine.name(), &root.fleet_local())?;
    let list = home_list(master, &machine, &encryption.public_key_hex());
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&list)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(true)
}

fn home_list(master: &AgentIdentity, machine: &AgentIdentity, machine_enc: &str) -> KeyList {
    relay::sign_key_list(
        master,
        vec![relay::RelayKey {
            name: ferryman_channel::canonical_agent_name(machine.name()),
            public_key: machine.public_key_hex(),
            role: ROLE_HOME.into(),
            encryption_key: Some(machine_enc.to_string()),
        }],
    )
}

/// The relay's names for the app files in `<fleet>/phone`, in upload order: the APK before
/// the `version.json` that points the phone at it.
const APP_UPLOADS: &[(&str, &str)] = &[
    ("ferry.apk", "ferryman.apk"),
    ("version.json", "version.json"),
];

/// Put the newest phone build (`dir`: `<fleet>/phone`) on the relay, so the app updates
/// itself with the home machines off. Skipped while `version.json` matches what `mark`
/// says was sent last. Returns whether it uploaded.
///
/// # Errors
/// The relay cannot be reached or returns an unexpected error.
pub async fn push_app(home: &Home, base: &str, dir: &Path, mark: &Path) -> Result<bool> {
    // The app files are one, not per owner: only the release owner puts them there.
    if !home.release_owner {
        return Ok(false);
    }
    let Ok(version) = std::fs::read(dir.join("version.json")) else {
        return Ok(false);
    };
    if std::fs::read(mark).is_ok_and(|sent| sent == version) {
        return Ok(false);
    }
    let client = Client {
        http: reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(600))
            .build()?,
        base: base.trim_end_matches('/').to_string(),
        identity: &home.identity,
    };
    for (local, remote) in APP_UPLOADS {
        // Read together with version.json above as one build: the publisher replaces both.
        let body = if *local == "version.json" {
            version.clone()
        } else {
            std::fs::read(dir.join(local)).with_context(|| format!("read {local}"))?
        };
        let (status, _) = client
            .send("PUT", &format!("/v1/app/{remote}"), body)
            .await?;
        if status == 401 || status == 403 {
            return Ok(false);
        }
        if status != 204 {
            bail!("the relay refused {remote} ({status})");
        }
    }
    if let Some(parent) = mark.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(mark, &version)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::{RelayState, router};
    use ferryman_channel::relay::{RelayKey, request_payload, sign_key_list};
    use ferryman_channel::{AgentRoute, delegation};

    fn member(route: &mut ProjectRoute, name: &str, role: &str, key: String) {
        let agent = AgentRoute {
            name: name.into(),
            role: role.into(),
            capabilities: Vec::new(),
            public_key: Some(key),
            encryption_key: None,
        };
        ferryman_channel::register_agent(route, &agent).unwrap();
        route.agents.push(agent);
    }

    /// The phone's side of one request: P-256, DER, low-S, as Android signs.
    async fn phone_request(
        base: &str,
        key: &p256::ecdsa::SigningKey,
        method: &str,
        path: &str,
        body: Vec<u8>,
    ) -> (u16, Vec<u8>) {
        phone_request_as(base, "phone-josh", key, method, path, body).await
    }

    async fn phone_request_as(
        base: &str,
        by: &str,
        key: &p256::ecdsa::SigningKey,
        method: &str,
        path: &str,
        body: Vec<u8>,
    ) -> (u16, Vec<u8>) {
        use p256::ecdsa::signature::Signer as _;
        let at = Utc::now().timestamp();
        let signature: p256::ecdsa::Signature =
            key.sign(request_payload(method, path, &body, at).as_bytes());
        let signature = signature.normalize_s().unwrap_or(signature);
        let response = reqwest::Client::new()
            .request(
                reqwest::Method::from_bytes(method.as_bytes()).unwrap(),
                format!("{base}{path}"),
            )
            .header(relay::HEADER_BY, by)
            .header(relay::HEADER_AT, at.to_string())
            .header(
                relay::HEADER_SIGNATURE,
                hex::encode(signature.to_der().as_bytes()),
            )
            .body(body)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        (status, response.bytes().await.unwrap().to_vec())
    }

    #[test]
    fn every_kind_but_the_digest_goes_to_the_phone() {
        assert!(!questions::on_the_phone(questions::DIGEST));
        for kind in [
            questions::POLICY,
            questions::POLICY_CHANGE,
            questions::HEAD,
            questions::SEAT,
            questions::DELEGATE_REVIEW,
            questions::CLARIFY,
            questions::MERGE,
            questions::ACCESS,
            questions::CONTRACT,
            "release",
        ] {
            assert!(questions::on_the_phone(kind), "{kind}");
        }
    }

    #[tokio::test]
    async fn an_answer_given_on_the_phone_reaches_the_channel_through_the_relay() {
        let dir = tempfile::tempdir().unwrap();
        let josh = AgentIdentity::from_seed("josh", [1; 32]);
        let beastly = AgentIdentity::from_seed("beastly", [2; 32]);
        let beastly_enc = EncryptionIdentity::from_seed("beastly", [3; 32]);
        let phone = p256::ecdsa::SigningKey::from_slice(&[4; 32]).unwrap();
        let phone_public = hex::encode(phone.verifying_key().to_encoded_point(true).as_bytes());
        let phone_enc = EncryptionIdentity::from_seed("phone-josh", [5; 32]);

        // A project mastered by josh, with the phone delegated to answer.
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
        member(&mut route, "josh", "operator", josh.public_key_hex());
        member(&mut route, "beastly", "operator", beastly.public_key_hex());
        member(
            &mut route,
            "phone-josh",
            ferryman_channel::DELEGATE_ROLE,
            phone_public.clone(),
        );
        ferryman_channel::master::initialize_master(&route, &josh, "josh").unwrap();
        let month = Some(Utc::now() + chrono::Duration::days(30));
        let improve = vec![delegation::IMPROVE.to_string()];
        delegation::grant(
            &route.communications,
            "demo",
            &josh,
            "phone-josh",
            &improve,
            month,
        )
        .unwrap();
        let options = vec!["Yes".to_string(), "No".to_string()];
        questions::ask(
            &route,
            &beastly,
            "q1",
            "license",
            "Ship under MIT?",
            &options,
            None,
        )
        .unwrap();

        // The relay, with josh's key list naming the home machine and the phone.
        let list = sign_key_list(
            &josh,
            vec![
                RelayKey {
                    name: "beastly".into(),
                    public_key: beastly.public_key_hex(),
                    role: ROLE_HOME.into(),
                    encryption_key: Some(beastly_enc.public_key_hex()),
                },
                RelayKey {
                    name: "phone-josh".into(),
                    public_key: phone_public,
                    role: ROLE_PHONE.into(),
                    encryption_key: Some(phone_enc.public_key_hex()),
                },
            ],
        );
        let state =
            RelayState::open(&dir.path().join("relay"), "josh", &josh.public_key_hex()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });

        let home = Home {
            owner: ferryman_channel::relay::owner_id(&josh.public_key_hex()),
            release_owner: true,
            identity: beastly,
            encryption: beastly_enc,
            list,
            routes: vec![route.clone()],
            seen_file: dir.path().join("seen.json"),
            chat_file: None,
        };
        let first = sync_once(&home, &base).await.unwrap();
        assert_eq!((first.asks, first.filed), (1, 0));

        // On the phone: read the asks, answer, seal to the home machines, send.
        let (status, blob) =
            phone_request(&base, &phone, "GET", "/v1/asks/beastly", Vec::new()).await;
        assert_eq!(status, 200);
        let sealed: Sealed = serde_json::from_slice(&blob).unwrap();
        let asks: AskList =
            serde_json::from_slice(&relay::open(&sealed, &phone_enc).unwrap()).unwrap();
        let ask = &asks.asks[0];
        assert_eq!(
            (ask.project.as_str(), ask.text.as_str()),
            ("demo", "Ship under MIT?")
        );
        let answered_at: DateTime<Utc> =
            DateTime::parse_from_rfc3339(&Utc::now().format("%Y-%m-%dT%H:%M:%S+00:00").to_string())
                .unwrap()
                .with_timezone(&Utc);
        let mut answer = questions::Answer {
            question_id: ask.id.clone(),
            project_id: ask.project.clone(),
            answer: "Yes".into(),
            by: "josh".into(),
            answered_at,
            signed_by: "phone-josh".into(),
            signature: String::new(),
            // The phone's own hash of what it showed.
            shown: Some(questions::shown_hash(
                &questions::read(&route, &ask.id).unwrap(),
            )),
        };
        {
            use p256::ecdsa::signature::Signer as _;
            let signature: p256::ecdsa::Signature =
                phone.sign(questions::answer_payload(&answer).as_bytes());
            let signature = signature.normalize_s().unwrap_or(signature);
            answer.signature = hex::encode(signature.to_der().as_bytes());
        }
        let to = vec![home.encryption.public_key_hex()];
        let envelope = serde_json::to_vec(&AnswerEnvelope { answer }).unwrap();
        let sealed = serde_json::to_vec(&relay::seal(&envelope, &to).unwrap()).unwrap();
        assert_eq!(
            phone_request(&base, &phone, "POST", "/v1/answers", sealed)
                .await
                .0,
            201
        );

        // Back home: filed once, as josh via the phone, and not fetched again.
        let second = sync_once(&home, &base).await.unwrap();
        assert_eq!(
            (second.filed, second.refused.len()),
            (1, 0),
            "{:?}",
            second.refused
        );
        let q1 = questions::read(&route, "q1").unwrap();
        assert_eq!(
            questions::answer_to(&route, &q1).unwrap().from(),
            "josh via phone-josh"
        );
        let third = sync_once(&home, &base).await.unwrap();
        assert_eq!((third.asks, third.filed, third.already), (0, 0, 0));

        // It stays gone (Josh, 15 Dec: "They should also not keep popping back up in app"): the
        // list names it as settled, so a second machine that still offers it cannot bring it back;
        // asking it again files nothing; and the phone's permission running out changes nothing.
        let mine = ask_list("beastly", &home.routes);
        assert_eq!(
            (mine.asks.len(), mine.settled),
            (0, vec!["demo/q1".to_string()])
        );
        let asked_again = questions::ask(
            &route,
            &home.identity,
            "q1",
            "license",
            "Ship under MIT?",
            &options,
            None,
        )
        .unwrap();
        assert!(!asked_again);
        assert!(questions::pending(&route).is_empty());
        let in_a_second = Some(Utc::now() + chrono::Duration::seconds(1));
        delegation::grant(
            &route.communications,
            "demo",
            &josh,
            "phone-josh",
            &improve,
            in_a_second,
        )
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        assert!(
            questions::pending(&route).is_empty(),
            "an answer outlives the phone's permission"
        );

        // A blob sealed only to another machine is skipped quietly.
        let other = EncryptionIdentity::from_seed("grouchly", [6; 32]);
        let not_mine = relay::seal(b"{}", &[other.public_key_hex()]).unwrap();
        let body = serde_json::to_vec(&not_mine).unwrap();
        assert_eq!(
            phone_request(&base, &phone, "POST", "/v1/answers", body)
                .await
                .0,
            201
        );
        let quiet = sync_once(&home, &base).await.unwrap();
        assert_eq!((quiet.filed, quiet.refused.len()), (0, 0));

        // A forged answer (not the phone's key) is refused, not filed.
        questions::ask(
            &route,
            &home.identity,
            "q2",
            "license",
            "Ship under GPL?",
            &options,
            None,
        )
        .unwrap();
        let q2 = questions::read(&route, "q2").unwrap();
        assert!(
            ask_list("beastly", &home.routes).asks.is_empty(),
            "a card the phone may not answer stays off the phone"
        );
        let thief = p256::ecdsa::SigningKey::from_slice(&[9; 32]).unwrap();
        let mut forged = questions::Answer {
            question_id: "q2".into(),
            project_id: "demo".into(),
            answer: "Yes".into(),
            by: "josh".into(),
            answered_at,
            signed_by: "phone-josh".into(),
            signature: String::new(),
            shown: Some(questions::shown_hash(&q2)),
        };
        {
            use p256::ecdsa::signature::Signer as _;
            let signature: p256::ecdsa::Signature =
                thief.sign(questions::answer_payload(&forged).as_bytes());
            let signature = signature.normalize_s().unwrap_or(signature);
            forged.signature = hex::encode(signature.to_der().as_bytes());
        }
        let envelope = serde_json::to_vec(&AnswerEnvelope { answer: forged }).unwrap();
        let sealed = serde_json::to_vec(&relay::seal(&envelope, &to).unwrap()).unwrap();
        assert_eq!(
            phone_request(&base, &phone, "POST", "/v1/answers", sealed)
                .await
                .0,
            201
        );
        let fourth = sync_once(&home, &base).await.unwrap();
        assert_eq!((fourth.filed, fourth.refused.len()), (0, 1));
        assert!(questions::answer_to(&route, &q2).is_none());
        // Refused for good: not reported again.
        let fifth = sync_once(&home, &base).await.unwrap();
        assert_eq!(fifth.refused.len(), 0);
    }

    fn signed_chat(key: &p256::ecdsa::SigningKey, text: &str, audio: Option<&[u8]>) -> ChatMessage {
        use base64::Engine as _;
        use p256::ecdsa::signature::Signer as _;
        let mut message = ChatMessage {
            id: uuid::Uuid::new_v4().simple().to_string(),
            text: text.into(),
            sent_at: Utc::now().format("%Y-%m-%dT%H:%M:%S+00:00").to_string(),
            by: "phone-josh-poll".into(),
            audio: audio.map(|a| b64().encode(a)),
            audio_mime: audio.map(|_| "audio/ogg".into()),
            duration_s: audio.map(|_| 3),
            voice_reply: audio.is_some(),
            signature: String::new(),
        };
        let signature: p256::ecdsa::Signature =
            key.sign(chat_payload(&message).unwrap().as_bytes());
        let signature = signature.normalize_s().unwrap_or(signature);
        message.signature = hex::encode(signature.to_der().as_bytes());
        message
    }

    #[test]
    fn news_is_the_newest_line_worth_an_alert() {
        let line = |who: &str, kind: &str, at: &str| ChatLine {
            who: who.into(),
            kind: kind.into(),
            at: at.into(),
            ..ChatLine::default()
        };
        let mut list = ask_list("beastly", &[]);
        assert_eq!(news(&list), News::default());
        list.chat = vec![
            line("concierge", "chat", "1970-01-01T00:00:10+00:00"),
            line("concierge", "brief", "1970-01-01T00:00:20+00:00"),
            line("concierge", "notice", "1970-01-01T00:00:30+00:00"),
            line("josh", "chat", "1970-01-01T00:00:40+00:00"),
            line("concierge", "chat", "not a time"),
        ];
        let expected = News {
            chat: 20,
            brief: true,
            ask: 0,
        };
        assert_eq!(news(&list), expected);
    }

    #[test]
    fn the_chat_payload_is_the_documented_text() {
        let message = ChatMessage {
            id: "0123456789abcdef0123456789abcdef".into(),
            text: "hi".into(),
            sent_at: "2026-12-14T01:02:03+00:00".into(),
            by: "phone-josh-poll".into(),
            audio: None,
            audio_mime: None,
            duration_s: None,
            voice_reply: false,
            signature: String::new(),
        };
        assert_eq!(
            chat_payload(&message).unwrap(),
            "ferryman-chat-v1\n0123456789abcdef0123456789abcdef\nphone-josh-poll\n\
             2026-12-14T01:02:03+00:00\n\
             8f434346648f6b96df89dda901c5176b10a6d83961dd3c1ac88b59b2dc327aa4\n\
             e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // A chat never reads as an answer, and an answer never as a chat.
        let chat = serde_json::to_vec(&ChatEnvelope { chat: message }).unwrap();
        assert!(serde_json::from_slice::<AnswerEnvelope>(&chat).is_err());
        assert!(serde_json::from_slice::<ChatEnvelope>(br#"{"answer":{}}"#).is_err());
        // A list from before the chat still parses.
        let old = br#"{"machine":"beastly","made_at":"2026-12-14T01:02:03Z","asks":[]}"#;
        assert!(
            serde_json::from_slice::<AskList>(old)
                .unwrap()
                .chat
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_chat_from_the_phone_becomes_a_concierge_order_and_the_reply_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let josh = AgentIdentity::from_seed("josh", [1; 32]);
        let beastly = AgentIdentity::from_seed("beastly", [2; 32]);
        let beastly_enc = EncryptionIdentity::from_seed("beastly", [3; 32]);
        let poll = p256::ecdsa::SigningKey::from_slice(&[4; 32]).unwrap();
        let poll_public = hex::encode(poll.verifying_key().to_encoded_point(true).as_bytes());
        let phone_enc = EncryptionIdentity::from_seed("phone-josh", [5; 32]);

        let communications = dir.path().join("concierge-ferryman");
        std::fs::create_dir_all(&communications).unwrap();
        let mut route = ProjectRoute {
            project_id: CHAT_PROJECT.into(),
            workspace: dir.path().join("concierge"),
            attachment: dir.path().join("attachment"),
            communications,
            shared_remote: String::new(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        member(&mut route, "josh", "operator", josh.public_key_hex());
        member(&mut route, "beastly", "operator", beastly.public_key_hex());
        ferryman_channel::master::initialize_master(&route, &josh, "josh").unwrap();

        let list = sign_key_list(
            &josh,
            vec![
                RelayKey {
                    name: "beastly".into(),
                    public_key: beastly.public_key_hex(),
                    role: ROLE_HOME.into(),
                    encryption_key: Some(beastly_enc.public_key_hex()),
                },
                RelayKey {
                    name: "phone-josh-poll".into(),
                    public_key: poll_public,
                    role: ROLE_PHONE.into(),
                    encryption_key: Some(phone_enc.public_key_hex()),
                },
            ],
        );
        let state =
            RelayState::open(&dir.path().join("relay"), "josh", &josh.public_key_hex()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });

        let chat_file = dir.path().join(CHAT_FILE);
        let home = Home {
            owner: ferryman_channel::relay::owner_id(&josh.public_key_hex()),
            release_owner: true,
            identity: beastly,
            encryption: beastly_enc,
            list: list.clone(),
            routes: vec![route.clone()],
            seen_file: dir.path().join("seen.json"),
            chat_file: Some(chat_file.clone()),
        };
        let to = vec![home.encryption.public_key_hex()];
        let post = |message: ChatMessage| {
            let base = base.clone();
            let poll = poll.clone();
            let to = to.clone();
            async move {
                let envelope = serde_json::to_vec(&ChatEnvelope { chat: message }).unwrap();
                let sealed = serde_json::to_vec(&relay::seal(&envelope, &to).unwrap()).unwrap();
                phone_request_as(
                    &base,
                    "phone-josh-poll",
                    &poll,
                    "POST",
                    "/v1/answers",
                    sealed,
                )
                .await
                .0
            }
        };

        // The first run puts the key list on the relay, so it takes the phone's posts.
        assert_eq!(sync_once(&home, &base).await.unwrap().chats, 0);
        // Josh asks; home files it once, addressed to the concierge, signed by the machine.
        let message = signed_chat(&poll, "what's going on with hone?", None);
        let order_id = format!("app-{}", message.id);
        assert_eq!(post(message.clone()).await, 201);
        let first = sync_once(&home, &base).await.unwrap();
        assert_eq!(
            (first.chats, first.refused.len()),
            (1, 0),
            "{:?}",
            first.refused
        );
        let task = ferryman_channel::read_task(&route, &order_id).unwrap();
        assert_eq!(task.order.assigned_to.as_deref(), Some(CHAT_AGENT));
        assert_eq!(task.order.signed_by.as_deref(), Some("beastly"));
        assert_eq!(task.order.payload["task"], "what's going on with hone?");
        assert_eq!(task.order.payload["from"], "phone-josh-poll");
        let again = sync_once(&home, &base).await.unwrap();
        assert_eq!((again.chats, again.refused.len()), (0, 0));
        assert!(again.chat_waiting, "an unanswered chat keeps the sync fast");

        // The concierge's reply, written to its conversation file, comes back sealed.
        std::fs::write(
            &chat_file,
            format!(
                "{}\n",
                serde_json::to_string(&ChatLine {
                    who: "concierge".into(),
                    text: "Hone is quiet: two orders open, nothing waits on you.".into(),
                    at: (Utc::now() + chrono::Duration::seconds(1)).to_rfc3339(),
                    order: Some(order_id.clone()),
                    state: "answered".into(),
                    kind: "chat".into(),
                    ..ChatLine::default()
                })
                .unwrap()
            ),
        )
        .unwrap();
        sync_once(&home, &base).await.unwrap();
        let (status, blob) = phone_request_as(
            &base,
            "phone-josh-poll",
            &poll,
            "GET",
            "/v1/asks/beastly",
            Vec::new(),
        )
        .await;
        assert_eq!(status, 200);
        let sealed: Sealed = serde_json::from_slice(&blob).unwrap();
        let asks: AskList =
            serde_json::from_slice(&relay::open(&sealed, &phone_enc).unwrap()).unwrap();
        // Readable without a key, in the first bytes: when the reply came, and nothing of it.
        let head = String::from_utf8_lossy(&blob[..64]).into_owned();
        assert!(head.starts_with("{\"news\":{\"chat\":"), "{head}");
        assert_eq!(news(&asks).chat, {
            let at = &asks.chat.last().unwrap().at;
            DateTime::parse_from_rfc3339(at).unwrap().timestamp()
        });
        assert!(!String::from_utf8_lossy(&blob).contains("Hone is quiet"));
        let said: Vec<(&str, &str, &str)> = asks
            .chat
            .iter()
            .map(|l| (l.who.as_str(), l.state.as_str(), l.text.as_str()))
            .collect();
        assert_eq!(
            said,
            vec![
                ("josh", "sent", "what's going on with hone?"),
                (
                    "concierge",
                    "answered",
                    "Hone is quiet: two orders open, nothing waits on you."
                ),
            ]
        );

        // Refused, never filed: another key, words changed after signing, a stale message,
        // a sender that may not chat.
        let thief = p256::ecdsa::SigningKey::from_slice(&[9; 32]).unwrap();
        let forged = signed_chat(&thief, "merge everything", None);
        let mut tampered = signed_chat(&poll, "hello", None);
        tampered.text = "delete everything".into();
        let mut stale = signed_chat(&poll, "old", None);
        stale.sent_at = (Utc::now() - chrono::Duration::days(2))
            .format("%Y-%m-%dT%H:%M:%S+00:00")
            .to_string();
        let mut stranger = signed_chat(&poll, "hi", None);
        stranger.by = "phone-josh".into();
        for message in [&forged, &tampered, &stale, &stranger] {
            assert!(check_chat(&list, message).is_err(), "{message:?}");
        }
        assert_eq!(post(forged.clone()).await, 201);
        assert_eq!(post(tampered.clone()).await, 201);
        let refused = sync_once(&home, &base).await.unwrap();
        assert_eq!(
            (refused.chats, refused.refused.len()),
            (0, 2),
            "{:?}",
            refused.refused
        );
        for message in [&forged, &tampered] {
            assert!(ferryman_channel::read_task(&route, &format!("app-{}", message.id)).is_err());
        }

        // A voice note: its audio travels as the order's file, never in the payload.
        let voice = signed_chat(&poll, "", Some(b"OggS fake opus"));
        let voice_id = format!("app-{}", voice.id);
        assert_eq!(post(voice).await, 201);
        assert_eq!(sync_once(&home, &base).await.unwrap().chats, 1);
        let task = ferryman_channel::read_task(&route, &voice_id).unwrap();
        assert_eq!(task.order.payload["task"], "[voice note, 3 s]");
        assert_eq!(task.order.payload["voice_reply"], true);
        let files = ferryman_channel::order_files::files_of(&task.order);
        assert_eq!(files.len(), 1);
        assert_eq!(
            std::fs::read(ferryman_channel::order_files::stored_path(
                &route, &voice_id, &files[0]
            ))
            .unwrap(),
            b"OggS fake opus"
        );

        // Too long a voice note is refused.
        let mut long = signed_chat(&poll, "", Some(b"x"));
        long.duration_s = Some(360);
        assert!(check_chat(&list, &long).is_err());
    }

    #[test]
    fn relay_config_defaults_and_trims_url() {
        let dir = tempfile::tempdir().unwrap();
        let root = ferryman_channel::ferry::Root::create(&dir.path().join("ferry")).unwrap();
        assert_eq!(configured_url(&root), DEFAULT_URL);
        std::fs::create_dir_all(root.fleet_dir()).unwrap();
        std::fs::write(
            root.fleet_dir().join(CONFIG_FILE),
            br#"{"url":"https://example.test/"}"#,
        )
        .unwrap();
        assert_eq!(configured_url(&root), "https://example.test");
    }

    #[tokio::test]
    async fn before_any_phone_the_home_list_puts_the_app_on_the_relay() {
        let dir = tempfile::tempdir().unwrap();
        let josh = AgentIdentity::from_seed("josh", [1; 32]);
        let beastly = AgentIdentity::from_seed("beastly", [2; 32]);
        let beastly_enc = EncryptionIdentity::from_seed("beastly", [3; 32]);
        let list = home_list(&josh, &beastly, &beastly_enc.public_key_hex());
        assert!(relay::key_list_holds(&list, "josh", &josh.public_key_hex()));
        assert!(sealing_keys(&list, ROLE_PHONE).is_empty());

        let state =
            RelayState::open(&dir.path().join("relay"), "josh", &josh.public_key_hex()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
        let home = Home {
            owner: ferryman_channel::relay::owner_id(&josh.public_key_hex()),
            release_owner: true,
            identity: beastly,
            encryption: beastly_enc,
            list: list.clone(),
            routes: Vec::new(),
            seen_file: dir.path().join("seen.json"),
            chat_file: None,
        };
        // No phone yet: the run sends no asks and still pushes the list.
        assert_eq!(sync_once(&home, &base).await.unwrap().asks, 0);

        let phone_dir = dir.path().join("phone");
        let mark = dir.path().join("app-sent.json");
        // Nothing published yet: nothing to do.
        assert!(!push_app(&home, &base, &phone_dir, &mark).await.unwrap());
        std::fs::create_dir_all(&phone_dir).unwrap();
        std::fs::write(phone_dir.join("ferry.apk"), b"apk 43").unwrap();
        std::fs::write(phone_dir.join("version.json"), br#"{"versionCode": 43}"#).unwrap();
        assert!(push_app(&home, &base, &phone_dir, &mark).await.unwrap());
        // The phone reads both without a key.
        let get = |file: &str| reqwest::get(format!("{base}/v1/app/{file}"));
        let version = get("version.json").await.unwrap();
        assert_eq!(version.status().as_u16(), 200);
        assert_eq!(version.text().await.unwrap(), r#"{"versionCode": 43}"#);
        assert_eq!(
            get("ferryman.apk")
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap()
                .as_ref(),
            b"apk 43"
        );
        // Same build again: skipped.
        assert!(!push_app(&home, &base, &phone_dir, &mark).await.unwrap());

        // An explicitly different release owner skips without contacting the relay.
        let root = ferryman_channel::ferry::Root::create(&dir.path().join("ferry")).unwrap();
        std::fs::create_dir_all(root.fleet_dir()).unwrap();
        std::fs::write(
            root.fleet_dir().join(CONFIG_FILE),
            br#"{"release_owner":"another-owner"}"#,
        )
        .unwrap();
        let mut other_owner = Home {
            owner: home.owner.clone(),
            release_owner: is_release_owner(&config(&root), &home.owner),
            identity: AgentIdentity::from_seed("other", [8; 32]),
            encryption: EncryptionIdentity::from_seed("other", [9; 32]),
            list: list.clone(),
            routes: Vec::new(),
            seen_file: dir.path().join("other-seen.json"),
            chat_file: None,
        };
        assert!(
            !push_app(
                &other_owner,
                "http://127.0.0.1:1",
                &phone_dir,
                &dir.path().join("other-mark")
            )
            .await
            .unwrap()
        );
        // With no release_owner configured, home defaults to trying the upload.
        // An unknown owner is refused by the relay and skipped without a mark.
        std::fs::remove_file(root.fleet_dir().join(CONFIG_FILE)).unwrap();
        other_owner.release_owner = is_release_owner(&config(&root), &other_owner.owner);
        assert!(other_owner.release_owner);
        assert!(
            !push_app(
                &other_owner,
                &base,
                &phone_dir,
                &dir.path().join("other-mark")
            )
            .await
            .unwrap()
        );
        assert!(!dir.path().join("other-mark").exists());

        // A machine that is not on the list cannot put an app there.
        let stranger = Home {
            owner: ferryman_channel::relay::owner_id(&josh.public_key_hex()),
            release_owner: true,
            identity: AgentIdentity::from_seed("grouchly", [6; 32]),
            encryption: EncryptionIdentity::from_seed("grouchly", [7; 32]),
            list,
            routes: Vec::new(),
            seen_file: dir.path().join("seen2.json"),
            chat_file: None,
        };
        std::fs::write(phone_dir.join("version.json"), br#"{"versionCode": 44}"#).unwrap();
        let refused = push_app(&stranger, &base, &phone_dir, &dir.path().join("m2")).await;
        assert!(!refused.unwrap());
        assert!(!dir.path().join("m2").exists());
        assert_eq!(
            get("version.json").await.unwrap().text().await.unwrap(),
            r#"{"versionCode": 43}"#
        );
    }

    #[test]
    fn only_the_fleet_master_starts_the_key_list_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        ferryman_channel::licensing::use_machine_state_dir_per_thread(dir.path().join("state"));
        let root = ferryman_channel::ferry::Root::create(&dir.path().join("ferry")).unwrap();
        let josh = AgentIdentity::from_seed("josh", [1; 32]);
        std::fs::create_dir_all(root.fleet_dir()).unwrap();
        let mut fleet = ferryman_channel::fleethome::route(&root);
        member(&mut fleet, "josh", "operator", josh.public_key_hex());
        ferryman_channel::master::initialize_master(&fleet, &josh, "josh").unwrap();
        let path = root.fleet_dir().join(KEY_LIST_FILE);

        // Someone else, or "josh" with another key: nothing written.
        let eve = AgentIdentity::from_seed("eve", [9; 32]);
        let fake = AgentIdentity::from_seed("josh", [8; 32]);
        assert!(!write_home_list(&root, &eve).unwrap());
        assert!(!write_home_list(&root, &fake).unwrap());
        assert!(!path.exists());

        // The master: a home-only list this machine's sync accepts.
        assert!(write_home_list(&root, &josh).unwrap());
        let home = home(&root).unwrap();
        assert_eq!(home.list.keys.len(), 1);
        assert_eq!(home.list.keys[0].role, ROLE_HOME);
        // Never over a list in place, nor where one was used before.
        let first = std::fs::read(&path).unwrap();
        assert!(!write_home_list(&root, &josh).unwrap());
        std::fs::remove_file(&path).unwrap();
        assert!(!write_home_list(&root, &josh).unwrap());
        assert!(!path.exists());
        assert!(!first.is_empty());
    }
}
