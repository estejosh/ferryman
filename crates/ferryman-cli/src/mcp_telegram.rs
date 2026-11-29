//! Telegram for the MCP login's one-tap approval: settings, the Bot API calls it needs, and
//! the bridge hand-off.
//!
//! The server sends the operator a message with Approve and Deny buttons and, while an
//! approval is waiting, reads the bot's button presses itself. A bot has one reader of its
//! updates: when `ferry telegram` (the bridge) is running on the same bot, Telegram refuses
//! the server's read (409), the bridge receives the press instead and leaves the answer in
//! the server's state directory ([`hand_off`]), where the server picks it up. Either way the
//! server checks the answer itself: the user must be an approver, the chat the one the
//! message went to.
//!
//! The bot token is never logged: errors from the HTTP client are stripped of their URL,
//! which carries it.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Who may approve, and where the message goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub approvers: Vec<i64>,
    /// A group (`TELEGRAM_CHAT_ID`), or else the first approver's private chat.
    pub chat: i64,
}

/// What the server needs to send and edit messages. Tests use a fake.
pub trait Notifier: Send + Sync {
    /// Send `text` with one row of `(label, callback data)` buttons; the message id.
    fn send(
        &self,
        chat: i64,
        text: String,
        buttons: Vec<(String, String)>,
    ) -> BoxFut<'_, Result<i64>>;
    /// Replace a message's text and drop its buttons.
    fn edit(&self, chat: i64, message: i64, text: String) -> BoxFut<'_, Result<()>>;
}

/// Read `name` from the environment, else from `env_file` (`NAME=value` lines).
fn setting(name: &str, env_file: Option<&Path>) -> Option<String> {
    if let Ok(value) = std::env::var(name)
        && !value.trim().is_empty()
    {
        return Some(value.trim().to_string());
    }
    let text = std::fs::read_to_string(env_file?).ok()?;
    text.lines().find_map(|line| {
        let line = line.trim_start_matches('\u{feff}').trim();
        let (key, value) = line.split_once('=')?;
        (key.trim() == name)
            .then(|| {
                value
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .to_string()
            })
            .filter(|v| !v.is_empty())
    })
}

fn ids(raw: &str) -> Result<Vec<i64>> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<i64>()
                .with_context(|| format!("'{s}' is not a numeric Telegram id"))
        })
        .collect()
}

/// `TELEGRAM_BOT_TOKEN`, `TELEGRAM_APPROVERS` (or `TELEGRAM_APPROVER_ID`) and optionally
/// `TELEGRAM_CHAT_ID`, the same settings `ferry telegram` reads, from the environment or the
/// root's `secrets/.env`. `Ok(None)` when no token is set: one-tap approval is off.
///
/// # Errors
/// A token is set but no approver is, or an id is not a number: refusing beats a bot anyone
/// could approve through.
pub fn load(env_file: Option<&Path>) -> Result<Option<(String, Settings)>> {
    let Some(token) = setting("TELEGRAM_BOT_TOKEN", env_file) else {
        return Ok(None);
    };
    let raw = setting("TELEGRAM_APPROVERS", env_file)
        .or_else(|| setting("TELEGRAM_APPROVER_ID", env_file))
        .unwrap_or_default();
    let approvers = ids(&raw)?;
    if approvers.is_empty() {
        bail!(
            "TELEGRAM_BOT_TOKEN is set but TELEGRAM_APPROVERS is not: list the numeric Telegram \
             user ids allowed to approve logins"
        );
    }
    let chat = match setting("TELEGRAM_CHAT_ID", env_file) {
        Some(raw) => raw
            .parse::<i64>()
            .context("TELEGRAM_CHAT_ID must be a numeric chat id")?,
        None => approvers[0],
    };
    Ok(Some((token, Settings { approvers, chat })))
}

/// The root's secrets file, when there is a root.
#[must_use]
pub fn root_env_file() -> Option<PathBuf> {
    std::env::var("FERRYMAN_ROOT")
        .ok()
        .map(PathBuf::from)
        .or_else(|| ferryman_channel::ferry::find_root().map(|root| root.path))
        .map(|root| root.join("secrets").join(".env"))
        .filter(|path| path.is_file())
}

/// One button press, as the server needs it.
#[derive(Debug, Clone)]
pub struct Press {
    pub callback_id: String,
    pub data: String,
    pub from: i64,
    pub chat: i64,
}

/// What reading the bot's updates found.
pub enum Updates {
    Presses {
        next_offset: i64,
        presses: Vec<Press>,
    },
    /// Another process (the bridge) reads this bot's updates.
    Taken,
}

/// Telegram's Bot API over HTTPS.
pub struct Bot {
    http: reqwest::Client,
    token: String,
}

impl Bot {
    /// # Errors
    /// The HTTP client could not be built.
    pub fn new(token: String) -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(40))
                .build()
                .context("build the Telegram client")?,
            token,
        })
    }

    async fn call(&self, method: &str, body: &Value) -> Result<(u16, Value)> {
        let response = self
            .http
            .post(format!(
                "https://api.telegram.org/bot{}/{method}",
                self.token
            ))
            .json(body)
            .send()
            .await
            // The URL holds the token: never let it into an error message.
            .map_err(|e| anyhow::anyhow!("telegram {method}: {}", e.without_url()))?;
        let status = response.status().as_u16();
        let value: Value = response
            .json()
            .await
            .map_err(|e| anyhow::anyhow!("telegram {method}: {}", e.without_url()))?;
        Ok((status, value))
    }

    async fn ok(&self, method: &str, body: &Value) -> Result<Value> {
        let (_, value) = self.call(method, body).await?;
        if value["ok"] != true {
            bail!(
                "telegram {method}: {}",
                value["description"].as_str().unwrap_or("refused")
            );
        }
        Ok(value["result"].clone())
    }

    /// Button presses since `offset`, waiting up to `wait` seconds for one.
    ///
    /// # Errors
    /// Telegram could not be reached or refused for another reason than a second reader.
    pub async fn presses(&self, offset: i64, wait: u64) -> Result<Updates> {
        let (status, value) = self
            .call(
                "getUpdates",
                &json!({ "offset": offset, "timeout": wait, "allowed_updates": ["callback_query"] }),
            )
            .await?;
        if status == 409 {
            return Ok(Updates::Taken);
        }
        if value["ok"] != true {
            bail!(
                "telegram getUpdates: {}",
                value["description"].as_str().unwrap_or("refused")
            );
        }
        let mut next_offset = offset;
        let mut presses = Vec::new();
        for update in value["result"].as_array().cloned().unwrap_or_default() {
            if let Some(id) = update["update_id"].as_i64() {
                next_offset = next_offset.max(id + 1);
            }
            let callback = &update["callback_query"];
            if let (Some(id), Some(data), Some(from)) = (
                callback["id"].as_str(),
                callback["data"].as_str(),
                callback["from"]["id"].as_i64(),
            ) {
                presses.push(Press {
                    callback_id: id.to_string(),
                    data: data.to_string(),
                    from,
                    chat: callback["message"]["chat"]["id"].as_i64().unwrap_or(0),
                });
            }
        }
        Ok(Updates::Presses {
            next_offset,
            presses,
        })
    }

    /// The little notice on the presser's screen.
    pub async fn answer(&self, callback_id: &str, text: &str) {
        let _ = self
            .ok(
                "answerCallbackQuery",
                &json!({ "callback_query_id": callback_id, "text": text }),
            )
            .await;
    }
}

impl Notifier for Bot {
    fn send(
        &self,
        chat: i64,
        text: String,
        buttons: Vec<(String, String)>,
    ) -> BoxFut<'_, Result<i64>> {
        Box::pin(async move {
            let row: Vec<Value> = buttons
                .into_iter()
                .map(|(label, data)| json!({ "text": label, "callback_data": data }))
                .collect();
            let result = self
                .ok(
                    "sendMessage",
                    &json!({
                        "chat_id": chat,
                        "text": text,
                        "reply_markup": { "inline_keyboard": [row] },
                    }),
                )
                .await?;
            result["message_id"]
                .as_i64()
                .context("telegram sendMessage: no message id")
        })
    }

    fn edit(&self, chat: i64, message: i64, text: String) -> BoxFut<'_, Result<()>> {
        Box::pin(async move {
            self.ok(
                "editMessageText",
                &json!({ "chat_id": chat, "message_id": message, "text": text }),
            )
            .await
            .map(|_| ())
        })
    }
}

// ---------------------------------------------------------------------------------------
// The bridge hand-off

/// The folder, in a server's state directory, where the bridge leaves presses.
pub const HANDOFF_DIR: &str = "approvals";

/// A press the bridge received for a login approval.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HandedOff {
    /// The button token, as pressed. Single-use and short-lived; the file is private and
    /// removed when read.
    pub tap: String,
    pub approve: bool,
    pub from: i64,
    pub chat: i64,
}

/// Called by `ferry telegram` for a login button: leave the press for every MCP server on
/// this machine. Returns what to show the presser.
#[must_use]
pub fn hand_off(tap: &str, approve: bool, from: i64, chat: i64) -> String {
    let press = HandedOff {
        tap: tap.to_string(),
        approve,
        from,
        chat,
    };
    let Ok(bytes) = serde_json::to_vec(&press) else {
        return "Could not pass that on".into();
    };
    let name = format!("{}.json", &tap[..tap.len().min(16)]);
    let mut delivered = 0;
    for dir in ferryman_channel::mcp_pairing::known_server_dirs(None) {
        if ferryman_channel::mcp_pairing::write_private(&dir.join(HANDOFF_DIR).join(&name), &bytes)
            .is_ok()
        {
            delivered += 1;
        }
    }
    if delivered == 0 {
        "No Ferryman login server on this machine".into()
    } else if approve {
        "Approving".into()
    } else {
        "Denying".into()
    }
}

/// Take every press the bridge left in `state_dir` (each file is removed as it is read).
#[must_use]
pub fn take_handed_off(state_dir: &Path) -> Vec<HandedOff> {
    let Ok(entries) = std::fs::read_dir(state_dir.join(HANDOFF_DIR)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "json") {
            if let Some(press) = std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
            {
                out.push(press);
            }
            let _ = std::fs::remove_file(&path);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_come_from_the_secrets_file_and_need_an_approver() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".env");
        // Names this test owns, so a real environment cannot answer for the file.
        std::fs::write(&file, "\u{feff}OTHER=1\n").unwrap();
        assert!(setting("FM_TEST_TELEGRAM_UNSET", Some(&file)).is_none());
        std::fs::write(&file, "FM_TEST_TG_TOKEN=\"abc\"\nFM_TEST_TG_IDS= 12, 34\n").unwrap();
        assert_eq!(
            setting("FM_TEST_TG_TOKEN", Some(&file)).as_deref(),
            Some("abc")
        );
        assert_eq!(
            ids(&setting("FM_TEST_TG_IDS", Some(&file)).unwrap()).unwrap(),
            vec![12, 34]
        );
        assert!(ids("12,abc").is_err());
    }

    #[test]
    fn the_bridge_leaves_a_press_the_server_takes_once() {
        let dir = tempfile::tempdir().unwrap();
        let press = HandedOff {
            tap: "00ff".into(),
            approve: true,
            from: 1,
            chat: 1,
        };
        ferryman_channel::mcp_pairing::write_private(
            &dir.path().join(HANDOFF_DIR).join("00ff.json"),
            &serde_json::to_vec(&press).unwrap(),
        )
        .unwrap();
        assert_eq!(take_handed_off(dir.path()), vec![press]);
        assert!(take_handed_off(dir.path()).is_empty());
    }
}
