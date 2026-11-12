//! One-tap approval for `ferry mcp serve --http` logins: the state and the rules, no I/O.
//!
//! The `/authorize` page offers "Send approval to my phone". That opens an approval here
//! for exactly the request the page validated (client, return address, PKCE challenge,
//! state, scope, identity), and the server sends the operator a Telegram message with
//! Approve and Deny buttons. The browser waits on `/authorize/wait`, holding a random wait
//! id in a cookie, never in a URL. The authorization code is issued only on the first poll
//! after an approval, once; the code is bound to the PKCE challenge of the request that
//! asked, so only the app that started the login can turn it into a token.
//!
//! An approval counts only when it comes from an approver's user id, in the chat the
//! message was sent to, for an approval that is still open and unexpired. Everything is
//! single-use and lasts at most [`APPROVAL_SECS`]. Secrets are held as hashes: the wait id
//! and the button token. Nothing here logs.

use std::collections::HashMap;

use sha2::{Digest, Sha256};

/// An approval request stays open this long.
pub const APPROVAL_SECS: i64 = 10 * 60;
/// Open approvals at once, across every app.
pub const MAX_OPEN: usize = 3;
/// New approvals in any hour.
pub const MAX_PER_HOUR: usize = 10;
/// Callback data prefix on the Telegram buttons: `fma:<tap>:y` or `fma:<tap>:n`.
pub const CALLBACK_PREFIX: &str = "fma:";

fn sha_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::Rng::fill_bytes(&mut rand::rng(), &mut buf);
    hex::encode(buf)
}

/// Exactly what the human is asked to approve, and what the code will be bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub client_id: String,
    pub client_name: String,
    pub redirect_uri: String,
    pub challenge: String,
    pub state: Option<String>,
    pub scope: String,
    /// The identity the app will act as.
    pub agent: String,
    /// How many projects, and the level in them ("member", "worker", "worker and member").
    pub projects: usize,
    pub level: String,
}

impl Request {
    /// The Telegram message: what wants to connect, as whom, to how much.
    #[must_use]
    pub fn message(&self, minutes: i64) -> String {
        let host = url::Url::parse(&self.redirect_uri)
            .ok()
            .and_then(|u| u.host_str().map(String::from))
            .unwrap_or_default();
        format!(
            "{name} wants to connect to Ferryman as {agent}, {n} project{s}, {level}.\n\
             It will be sent to {host}.\n\
             Approve only if you just started this. It expires in {minutes} minutes.",
            name = if self.client_name.is_empty() {
                "An app"
            } else {
                &self.client_name
            },
            agent = self.agent,
            n = self.projects,
            s = if self.projects == 1 { "" } else { "s" },
            level = self.level,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Pending,
    Approved,
    Denied,
    /// The code was issued.
    Spent,
}

struct Open {
    request: Request,
    /// SHA-256 of the button token.
    tap: String,
    expires: i64,
    status: Status,
    /// Where the message went, once it did: `(chat, message id)`.
    sent: Option<(i64, i64)>,
}

/// Why a new approval was not opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// This app already has one waiting.
    AlreadyWaiting,
    /// Too many at once, or too many this hour.
    TooMany,
}

/// A fresh approval: the wait id goes to the browser (cookie), the tap token on the buttons.
pub struct Opened {
    pub wait: String,
    pub tap: String,
}

/// What a poll of `/authorize/wait` finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Poll {
    Waiting {
        seconds_left: i64,
    },
    /// Approved just now: issue the code for this request. Never returned twice.
    Approved(Request),
    Denied(Request),
    Expired,
    /// Approved earlier and already turned into a code.
    AlreadyUsed,
    Unknown,
}

/// What a button tap did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tap {
    /// Approved or denied; edit the message `(chat, message)` to say so.
    Decided {
        approved: bool,
        chat: i64,
        message: i64,
        agent: String,
    },
    /// Not one of the approvers.
    NotAllowed,
    /// Pressed in another chat than the one it was sent to.
    WrongChat,
    Expired,
    AlreadyDecided,
    Unknown,
}

/// Parse `fma:<token>:y|n`.
#[must_use]
pub fn parse_callback(data: &str) -> Option<(&str, bool)> {
    let rest = data.strip_prefix(CALLBACK_PREFIX)?;
    let (token, answer) = rest.rsplit_once(':')?;
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match answer {
        "y" => Some((token, true)),
        "n" => Some((token, false)),
        _ => None,
    }
}

/// The two buttons' callback data for `tap`.
#[must_use]
pub fn buttons(tap: &str) -> [(String, String); 2] {
    [
        ("Approve".to_string(), format!("{CALLBACK_PREFIX}{tap}:y")),
        ("Deny".to_string(), format!("{CALLBACK_PREFIX}{tap}:n")),
    ]
}

#[derive(Default)]
pub struct Approvals {
    /// Keyed by SHA-256 of the wait id.
    open: HashMap<String, Open>,
    /// When each approval of the last hour was opened.
    opened_at: Vec<i64>,
}

impl Approvals {
    fn prune(&mut self, now: i64) {
        // Keep finished ones a little past expiry so a late poll is told what happened.
        self.open.retain(|_, o| o.expires + APPROVAL_SECS > now);
        self.opened_at.retain(|t| *t + 3600 > now);
    }

    fn pending(&self, now: i64) -> impl Iterator<Item = &Open> {
        self.open
            .values()
            .filter(move |o| o.status == Status::Pending && o.expires > now)
    }

    /// Open an approval for `request`, rate limited: one waiting per app, [`MAX_OPEN`] at
    /// once, [`MAX_PER_HOUR`] an hour.
    ///
    /// # Errors
    /// See [`Refusal`].
    pub fn open(&mut self, request: Request, now: i64) -> Result<Opened, Refusal> {
        self.prune(now);
        if self
            .pending(now)
            .any(|o| o.request.client_id == request.client_id)
        {
            return Err(Refusal::AlreadyWaiting);
        }
        if self.pending(now).count() >= MAX_OPEN || self.opened_at.len() >= MAX_PER_HOUR {
            return Err(Refusal::TooMany);
        }
        let (wait, tap) = (random_hex(24), random_hex(12));
        self.open.insert(
            sha_hex(&wait),
            Open {
                request,
                tap: sha_hex(&tap),
                expires: now + APPROVAL_SECS,
                status: Status::Pending,
                sent: None,
            },
        );
        self.opened_at.push(now);
        Ok(Opened { wait, tap })
    }

    /// The message for `tap` went to `chat` as `message`. Only now can it be approved.
    pub fn sent(&mut self, tap: &str, chat: i64, message: i64) {
        let hash = sha_hex(tap);
        if let Some(open) = self.open.values_mut().find(|o| o.tap == hash) {
            open.sent = Some((chat, message));
        }
    }

    /// Withdraw an approval whose message could not be sent.
    pub fn withdraw(&mut self, wait: &str) {
        self.open.remove(&sha_hex(wait));
    }

    /// A button was pressed: `from` is the Telegram user, `chat` where it was pressed.
    pub fn tap(
        &mut self,
        tap: &str,
        approve: bool,
        from: i64,
        chat: i64,
        approvers: &[i64],
        now: i64,
    ) -> Tap {
        if !approvers.contains(&from) {
            return Tap::NotAllowed;
        }
        let hash = sha_hex(tap);
        let Some(open) = self.open.values_mut().find(|o| o.tap == hash) else {
            return Tap::Unknown;
        };
        let Some((sent_chat, message)) = open.sent else {
            return Tap::Unknown;
        };
        if sent_chat != chat {
            return Tap::WrongChat;
        }
        if open.status != Status::Pending {
            return Tap::AlreadyDecided;
        }
        if open.expires <= now {
            return Tap::Expired;
        }
        open.status = if approve {
            Status::Approved
        } else {
            Status::Denied
        };
        Tap::Decided {
            approved: approve,
            chat,
            message,
            agent: open.request.agent.clone(),
        }
    }

    /// The browser asks how it went. An approval turns into [`Poll::Approved`] exactly once.
    pub fn poll(&mut self, wait: &str, now: i64) -> Poll {
        let Some(open) = self.open.get_mut(&sha_hex(wait)) else {
            return Poll::Unknown;
        };
        match open.status {
            Status::Spent => Poll::AlreadyUsed,
            Status::Denied => Poll::Denied(open.request.clone()),
            _ if open.expires <= now => Poll::Expired,
            Status::Pending => Poll::Waiting {
                seconds_left: open.expires - now,
            },
            Status::Approved => {
                open.status = Status::Spent;
                Poll::Approved(open.request.clone())
            }
        }
    }

    /// Open approvals whose message has gone out and that expired unanswered, with where the
    /// message is, so it can be edited to say so. Each is reported once.
    pub fn expired_messages(&mut self, now: i64) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        for open in self.open.values_mut() {
            if open.status == Status::Pending
                && open.expires <= now
                && let Some(sent) = open.sent.take()
            {
                out.push(sent);
            }
        }
        out
    }

    /// Whether anything is waiting on a tap (the Telegram poller runs only then).
    #[must_use]
    pub fn waiting(&self, now: i64) -> bool {
        self.pending(now).next().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JOSH: i64 = 1001;
    const CHAT: i64 = 1001;

    fn request(client: &str) -> Request {
        Request {
            client_id: client.into(),
            client_name: "Claude".into(),
            redirect_uri: "https://claude.ai/api/mcp/auth_callback".into(),
            challenge: "c".repeat(43),
            state: Some("st".into()),
            scope: "ferry:read ferry:write".into(),
            agent: "claude-ai-josh".into(),
            projects: 20,
            level: "member".into(),
        }
    }

    fn opened(a: &mut Approvals, client: &str, now: i64) -> Opened {
        let o = a.open(request(client), now).unwrap();
        a.sent(&o.tap, CHAT, 77);
        o
    }

    #[test]
    fn the_message_says_who_as_whom_and_how_much() {
        let text = request("c1").message(10);
        assert!(text.starts_with(
            "Claude wants to connect to Ferryman as claude-ai-josh, 20 projects, member."
        ));
        assert!(text.contains("claude.ai") && text.contains("10 minutes"));
    }

    #[test]
    fn approve_issues_once_and_deny_refuses() {
        let mut a = Approvals::default();
        let o = opened(&mut a, "c1", 0);
        assert_eq!(a.poll(&o.wait, 5), Poll::Waiting { seconds_left: 595 });
        assert!(matches!(
            a.tap(&o.tap, true, JOSH, CHAT, &[JOSH], 10),
            Tap::Decided {
                approved: true,
                chat: CHAT,
                message: 77,
                ..
            }
        ));
        assert_eq!(a.poll(&o.wait, 11), Poll::Approved(request("c1")));
        // Replay: the code is issued once.
        assert_eq!(a.poll(&o.wait, 12), Poll::AlreadyUsed);
        assert_eq!(
            a.tap(&o.tap, true, JOSH, CHAT, &[JOSH], 13),
            Tap::AlreadyDecided
        );

        let d = opened(&mut a, "c2", 20);
        assert!(matches!(
            a.tap(&d.tap, false, JOSH, CHAT, &[JOSH], 21),
            Tap::Decided {
                approved: false,
                ..
            }
        ));
        assert_eq!(a.poll(&d.wait, 22), Poll::Denied(request("c2")));
        assert_eq!(
            a.tap(&d.tap, true, JOSH, CHAT, &[JOSH], 23),
            Tap::AlreadyDecided
        );
    }

    #[test]
    fn only_an_approver_in_the_chat_it_went_to_can_answer() {
        let mut a = Approvals::default();
        let o = opened(&mut a, "c1", 0);
        assert_eq!(a.tap(&o.tap, true, 666, CHAT, &[JOSH], 1), Tap::NotAllowed);
        assert_eq!(a.tap(&o.tap, true, JOSH, 4242, &[JOSH], 1), Tap::WrongChat);
        assert_eq!(a.tap("abcdef", true, JOSH, CHAT, &[JOSH], 1), Tap::Unknown);
        assert_eq!(a.poll(&o.wait, 2), Poll::Waiting { seconds_left: 598 });
        // An approval whose message never went out cannot be tapped.
        let unsent = a.open(request("c2"), 3).unwrap();
        assert_eq!(
            a.tap(&unsent.tap, true, JOSH, CHAT, &[JOSH], 4),
            Tap::Unknown
        );
    }

    #[test]
    fn approvals_expire_after_ten_minutes() {
        let mut a = Approvals::default();
        let o = opened(&mut a, "c1", 0);
        assert_eq!(
            a.tap(&o.tap, true, JOSH, CHAT, &[JOSH], APPROVAL_SECS),
            Tap::Expired
        );
        assert_eq!(a.poll(&o.wait, APPROVAL_SECS), Poll::Expired);
        assert_eq!(a.expired_messages(APPROVAL_SECS), vec![(CHAT, 77)]);
        assert!(a.expired_messages(APPROVAL_SECS + 1).is_empty());
        // An approval that came in time but was polled late is still expired: no code.
        let late = opened(&mut a, "c2", 1000);
        a.tap(&late.tap, true, JOSH, CHAT, &[JOSH], 1001);
        assert_eq!(a.poll(&late.wait, 1000 + APPROVAL_SECS), Poll::Expired);
        assert_eq!(a.poll("nope", 1), Poll::Unknown);
    }

    #[test]
    fn requests_are_rate_limited() {
        let mut a = Approvals::default();
        opened(&mut a, "c1", 0);
        assert_eq!(
            a.open(request("c1"), 1).err(),
            Some(Refusal::AlreadyWaiting)
        );
        opened(&mut a, "c2", 1);
        opened(&mut a, "c3", 1);
        assert_eq!(a.open(request("c4"), 2).err(), Some(Refusal::TooMany));
        // Hourly cap: even with nothing open.
        let mut b = Approvals::default();
        for i in 0..MAX_PER_HOUR {
            let o = b.open(request(&format!("x{i}")), i as i64).unwrap();
            b.withdraw(&o.wait);
        }
        assert_eq!(b.open(request("y"), 100).err(), Some(Refusal::TooMany));
        assert!(b.open(request("y"), 3700).is_ok());
    }

    #[test]
    fn callback_data_parses_strictly() {
        let [(_, yes), (_, no)] = buttons("0a1b");
        assert_eq!(parse_callback(&yes), Some(("0a1b", true)));
        assert_eq!(parse_callback(&no), Some(("0a1b", false)));
        assert!(yes.len() <= 64, "Telegram's callback_data limit");
        assert_eq!(parse_callback("fma:zz:y"), None);
        assert_eq!(parse_callback("fma:0a1b:maybe"), None);
        assert_eq!(parse_callback("ok:0a1b:y"), None);
    }
}
