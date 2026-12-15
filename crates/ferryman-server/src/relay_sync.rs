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
    /// `project/id` of what is over here: answered, or closed by the lead. Each home machine
    /// sends its own list and they sync a moment apart, so a phone that joined the lists got an
    /// answered card back from the machine that had not heard yet. One machine saying it is
    /// over is enough.
    #[serde(default)]
    pub settled: Vec<String>,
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
}

/// Everything a run needs, gathered by [`home`] from the ferry root, or by a test.
pub struct Home {
    pub identity: AgentIdentity,
    pub encryption: EncryptionIdentity,
    pub list: KeyList,
    pub routes: Vec<ProjectRoute>,
    /// Answers already taken, by name: kept so a run does not fetch them again.
    pub seen_file: PathBuf,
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
    Ok(Home {
        identity,
        encryption,
        list,
        routes,
        seen_file: root.fleet_local().join("relay-seen.json"),
    })
}

/// How long a settled ask is named in the list, counted from when it was asked.
const SETTLED_DAYS: i64 = 45;

/// The open asks of every project: the dashboard's list, without the digest.
#[must_use]
pub fn ask_list(machine: &str, routes: &[ProjectRoute]) -> AskList {
    let mut asks: Vec<Ask> = routes
        .iter()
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

    // 1. The key list. 409 means the relay already holds this one or a newer one.
    let (status, _) = client
        .send("PUT", "/v1/keys", serde_json::to_vec(&home.list)?)
        .await?;
    if !matches!(status, 204 | 409) {
        bail!("the relay refused the key list ({status})");
    }

    // 2. Asks, sealed to the phone.
    let phones = sealing_keys(&home.list, ROLE_PHONE);
    if !phones.is_empty() {
        let asks = ask_list(&machine, &home.routes);
        report.asks = asks.asks.len();
        let sealed = relay::seal(&serde_json::to_vec(&asks)?, &phones)?;
        let (status, _) = client
            .send(
                "PUT",
                &format!("/v1/asks/{machine}"),
                serde_json::to_vec(&sealed)?,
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
        let opened = (blob.len() <= crate::relay::MAX_BLOB)
            .then(|| serde_json::from_slice::<Sealed>(&blob).ok())
            .flatten()
            .and_then(|sealed| relay::open(&sealed, &home.encryption).ok())
            .and_then(|plain| serde_json::from_slice::<AnswerEnvelope>(&plain).ok());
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
/// The relay refuses an upload, or cannot be reached.
pub async fn push_app(home: &Home, base: &str, dir: &Path, mark: &Path) -> Result<bool> {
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
            .header(relay::HEADER_BY, "phone-josh")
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
            identity: beastly,
            encryption: beastly_enc,
            list,
            routes: vec![route.clone()],
            seen_file: dir.path().join("seen.json"),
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
            identity: beastly,
            encryption: beastly_enc,
            list: list.clone(),
            routes: Vec::new(),
            seen_file: dir.path().join("seen.json"),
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

        // A machine that is not on the list cannot put an app there.
        let stranger = Home {
            identity: AgentIdentity::from_seed("grouchly", [6; 32]),
            encryption: EncryptionIdentity::from_seed("grouchly", [7; 32]),
            list,
            routes: Vec::new(),
            seen_file: dir.path().join("seen2.json"),
        };
        std::fs::write(phone_dir.join("version.json"), br#"{"versionCode": 44}"#).unwrap();
        let refused = push_app(&stranger, &base, &phone_dir, &dir.path().join("m2")).await;
        assert!(refused.is_err(), "{refused:?}");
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
