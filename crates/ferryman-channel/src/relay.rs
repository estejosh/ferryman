//! The relay's wire rules (ADR 0039): how a request to `ferry relay` is signed, and the
//! master-signed list of keys the relay accepts. The server is in `ferryman-server`; the
//! home machines' sync and the phone sign with the same payload.
//!
//! The relay holds ciphertext only. Nothing here opens anything: it says who may put or
//! take a blob, never what is in it.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{AgentIdentity, AgentRoute, SignatureCheck};

/// A request signed more than this far from the relay's clock is refused (ADR 0039).
pub const MAX_SKEW_SECS: i64 = 300;
/// Request headers.
pub const HEADER_BY: &str = "x-ferry-by";
pub const HEADER_AT: &str = "x-ferry-at";
pub const HEADER_SIGNATURE: &str = "x-ferry-signature";
/// A home machine: writes asks and the app, reads answers.
pub const ROLE_HOME: &str = "home";
/// The phone: reads asks, writes answers. Same word as the roster's delegate role, so a key
/// on this list verifies P-256 exactly where the channel would.
pub const ROLE_PHONE: &str = crate::DELEGATE_ROLE;

/// What a request signs: method, path with its query, the body's SHA-256 and the time
/// (Unix seconds). The time and the body hash bind the signature to this one request.
#[must_use]
pub fn request_payload(method: &str, path_and_query: &str, body: &[u8], at: i64) -> String {
    format!(
        "ferry-relay-v1\n{}\n{path_and_query}\n{}\n{at}",
        method.to_ascii_uppercase(),
        hex::encode(Sha256::digest(body))
    )
}

/// The three headers for a request signed by `identity` now.
#[must_use]
pub fn sign_request(
    identity: &AgentIdentity,
    method: &str,
    path_and_query: &str,
    body: &[u8],
) -> [(&'static str, String); 3] {
    let at = Utc::now().timestamp();
    let signature =
        identity.sign_bytes(request_payload(method, path_and_query, body, at).as_bytes());
    [
        (HEADER_BY, identity.name().to_string()),
        (HEADER_AT, at.to_string()),
        (HEADER_SIGNATURE, signature),
    ]
}

/// Whether `signature` by `by` over `payload` verifies against `roster`.
#[must_use]
pub fn verify(roster: &[AgentRoute], by: &str, signature: &str, payload: &str) -> SignatureCheck {
    crate::check_signature(
        Some(&by.to_string()),
        Some(&signature.to_string()),
        payload,
        roster,
    )
}

/// One key the relay accepts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayKey {
    pub name: String,
    /// Hex: an Ed25519 key for a home machine, a P-256 SEC1 point for the phone.
    pub public_key: String,
    /// [`ROLE_HOME`] or [`ROLE_PHONE`].
    pub role: String,
    /// Its X25519 key (hex), for sealing to it: asks to the phone, answers to the homes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption_key: Option<String>,
}

/// The keys the relay accepts, signed by the master's operator key at admit time. The relay
/// is started knowing only that one key, so nobody else can add a writer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeyList {
    pub keys: Vec<RelayKey>,
    /// A list older than the one the relay holds is refused, so an old list cannot be
    /// replayed to bring back a revoked phone.
    pub issued_at: DateTime<Utc>,
    pub signed_by: String,
    pub signature: String,
}

fn key_list_payload(keys: &[RelayKey], issued_at: DateTime<Utc>) -> String {
    let mut payload = format!("ferry-relay-keys-v1\n{}\n", issued_at.to_rfc3339());
    for key in keys {
        payload.push_str(&format!(
            "{}\n{}\n{}\n{}\n",
            key.name,
            key.role,
            key.public_key,
            key.encryption_key.as_deref().unwrap_or("-")
        ));
    }
    payload
}

/// The master signs a key list.
#[must_use]
pub fn sign_key_list(master: &AgentIdentity, keys: Vec<RelayKey>) -> KeyList {
    let issued_at = Utc::now();
    let signature = master.sign_bytes(key_list_payload(&keys, issued_at).as_bytes());
    KeyList {
        keys,
        issued_at,
        signed_by: master.name().to_string(),
        signature,
    }
}

/// Whether `list` is signed by the master: `master` is their name, `master_key` their
/// Ed25519 public key (hex), both given to the relay when it starts.
#[must_use]
pub fn key_list_holds(list: &KeyList, master: &str, master_key: &str) -> bool {
    let roster = [AgentRoute {
        name: master.to_string(),
        role: "operator".into(),
        capabilities: Vec::new(),
        public_key: Some(master_key.to_string()),
        encryption_key: None,
    }];
    let mut names: Vec<&str> = list.keys.iter().map(|key| key.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    list.signed_by.eq_ignore_ascii_case(master)
        && names.len() == list.keys.len()
        && list.keys.iter().all(|key| {
            (key.role == ROLE_HOME || key.role == ROLE_PHONE)
                && !key.name.is_empty()
                && key
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && key.public_key.bytes().all(|b| b.is_ascii_hexdigit())
                && key
                    .encryption_key
                    .as_ref()
                    .is_none_or(|k| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        && verify(
            &roster,
            &list.signed_by,
            &list.signature,
            &key_list_payload(&list.keys, list.issued_at),
        ) == SignatureCheck::Valid
}

/// The owner's id: the SHA-256 of their master's Ed25519 public key, in hex (ADR 0039
/// amendment, 8 Dec 2026). A mailbox on the shared relay is named by it; nobody registers,
/// and nobody but that key can change who writes there. Hashes the key's bytes, not its
/// hex: the app and the server must agree bit for bit.
#[must_use]
pub fn owner_id(master_public_key_hex: &str) -> String {
    let bytes = hex::decode(master_public_key_hex.trim()).unwrap_or_default();
    hex::encode(Sha256::digest(&bytes))
}

/// The list as a roster, to verify requests against.
#[must_use]
pub fn roster_of(list: &KeyList) -> Vec<AgentRoute> {
    list.keys
        .iter()
        .map(|key| AgentRoute {
            name: key.name.clone(),
            role: key.role.clone(),
            capabilities: Vec::new(),
            public_key: Some(key.public_key.clone()),
            encryption_key: None,
        })
        .collect()
}

/// What goes in a mailbox: a blob sealed to one or more X25519 keys (the phone's, or every
/// home machine's roster `encryption_key`). ChaCha20-Poly1305 with a 12-byte nonce and
/// HKDF-SHA256 rather than XChaCha as in `secrets`, because Android has those built in.
///
/// A random content key seals the body; each recipient gets that key sealed under
/// HKDF(X25519(ephemeral, recipient)), salt = ephemeral || recipient, info = [`SEAL_FORMAT`].
pub const SEAL_FORMAT: &str = "ferry-seal-v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SealedSlot {
    /// The recipient's X25519 public key, hex.
    pub to: String,
    /// The ephemeral public key, hex.
    pub epk: String,
    /// The content key sealed for this recipient (zero nonce: each slot key is used once).
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Sealed {
    pub format: String,
    pub slots: Vec<SealedSlot>,
    pub nonce: String,
    pub body: String,
}

fn slot_key(
    shared: &[u8; 32],
    epk: &[u8; 32],
    to: &[u8; 32],
) -> chacha20poly1305::ChaCha20Poly1305 {
    use chacha20poly1305::KeyInit;
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(epk);
    salt[32..].copy_from_slice(to);
    let mut key = [0u8; 32];
    hkdf::Hkdf::<Sha256>::new(Some(&salt), shared)
        .expand(SEAL_FORMAT.as_bytes(), &mut key)
        .expect("32 bytes is a valid HKDF-SHA256 length");
    chacha20poly1305::ChaCha20Poly1305::new(&key.into())
}

fn key32(hex_key: &str) -> anyhow::Result<[u8; 32]> {
    hex::decode(hex_key)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("not a 32-byte key"))
}

/// Seal `plain` to each X25519 public key (hex) in `to`.
///
/// # Errors
/// A recipient key that is not 32 bytes of hex, or no recipients at all.
pub fn seal(plain: &[u8], to: &[String]) -> anyhow::Result<Sealed> {
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use x25519_dalek::{PublicKey, StaticSecret};
    anyhow::ensure!(!to.is_empty(), "sealed to nobody");
    let mut content = [0u8; 32];
    rand::Rng::fill_bytes(&mut rand::rng(), &mut content);
    let mut nonce = [0u8; 12];
    rand::Rng::fill_bytes(&mut rand::rng(), &mut nonce);
    let body = chacha20poly1305::ChaCha20Poly1305::new(&content.into())
        .encrypt(
            &nonce.into(),
            Payload {
                msg: plain,
                aad: SEAL_FORMAT.as_bytes(),
            },
        )
        .map_err(|_| anyhow::anyhow!("could not seal"))?;
    let mut slots = Vec::with_capacity(to.len());
    for recipient in to {
        let recipient_bytes = key32(recipient)?;
        let mut seed = [0u8; 32];
        rand::Rng::fill_bytes(&mut rand::rng(), &mut seed);
        let ephemeral = StaticSecret::from(seed);
        let epk = PublicKey::from(&ephemeral).to_bytes();
        let shared = ephemeral.diffie_hellman(&PublicKey::from(recipient_bytes));
        let key = slot_key(shared.as_bytes(), &epk, &recipient_bytes)
            .encrypt(&[0u8; 12].into(), content.as_slice())
            .map_err(|_| anyhow::anyhow!("could not seal"))?;
        slots.push(SealedSlot {
            to: hex::encode(recipient_bytes),
            epk: hex::encode(epk),
            key: hex::encode(key),
        });
    }
    Ok(Sealed {
        format: SEAL_FORMAT.into(),
        slots,
        nonce: hex::encode(nonce),
        body: hex::encode(body),
    })
}

/// Open `sealed` with this machine's X25519 key.
///
/// # Errors
/// Not sealed to this key, or tampered with.
pub fn open(sealed: &Sealed, key: &crate::secrets::EncryptionIdentity) -> anyhow::Result<Vec<u8>> {
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    anyhow::ensure!(sealed.format == SEAL_FORMAT, "not {SEAL_FORMAT}");
    let mine = key.public_key_bytes();
    let slot = sealed
        .slots
        .iter()
        .find(|slot| key32(&slot.to).is_ok_and(|to| to == mine))
        .ok_or_else(|| anyhow::anyhow!("not sealed to this machine"))?;
    let epk = key32(&slot.epk)?;
    let shared = key.agree(&epk);
    let content: [u8; 32] = slot_key(&shared, &epk, &mine)
        .decrypt(&[0u8; 12].into(), hex::decode(&slot.key)?.as_slice())
        .map_err(|_| anyhow::anyhow!("the key slot does not open"))?
        .try_into()
        .map_err(|_| anyhow::anyhow!("the key slot does not open"))?;
    let nonce: [u8; 12] = hex::decode(&sealed.nonce)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("bad nonce"))?;
    chacha20poly1305::ChaCha20Poly1305::new(&content.into())
        .decrypt(
            &nonce.into(),
            Payload {
                msg: &hex::decode(&sealed.body)?,
                aad: SEAL_FORMAT.as_bytes(),
            },
        )
        .map_err(|_| anyhow::anyhow!("the body does not open"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(name: &str, seed: u8) -> (AgentIdentity, RelayKey) {
        let identity = AgentIdentity::from_seed(name, [seed; 32]);
        let key = RelayKey {
            name: name.into(),
            public_key: identity.public_key_hex(),
            role: ROLE_HOME.into(),
            encryption_key: None,
        };
        (identity, key)
    }

    #[test]
    fn a_key_list_holds_only_with_the_masters_signature_and_unchanged() {
        let (josh, _) = home("josh", 1);
        let (wisp, _) = home("wisp", 2);
        let (_, beastly) = home("beastly", 3);
        let list = sign_key_list(&josh, vec![beastly.clone()]);
        assert!(key_list_holds(&list, "josh", &josh.public_key_hex()));
        // Signed by someone else under the master's name.
        let mut forged = sign_key_list(&wisp, vec![beastly.clone()]);
        forged.signed_by = "josh".into();
        assert!(!key_list_holds(&forged, "josh", &josh.public_key_hex()));
        // A key added after signing.
        let mut added = list.clone();
        added.keys.push(RelayKey {
            name: "wisp".into(),
            public_key: wisp.public_key_hex(),
            role: ROLE_HOME.into(),
            encryption_key: None,
        });
        assert!(!key_list_holds(&added, "josh", &josh.public_key_hex()));
        // A role the relay does not know.
        let odd = sign_key_list(
            &josh,
            vec![RelayKey {
                role: "operator".into(),
                ..beastly
            }],
        );
        assert!(!key_list_holds(&odd, "josh", &josh.public_key_hex()));
    }

    #[test]
    fn a_request_signature_binds_method_path_body_and_time() {
        let (beastly, key) = home("beastly", 3);
        let roster = roster_of(&sign_key_list(&beastly, vec![key]));
        let [(_, by), (_, at), (_, signature)] =
            sign_request(&beastly, "put", "/v1/asks/beastly", b"x");
        let at: i64 = at.parse().unwrap();
        let holds = |method: &str, path: &str, body: &[u8], at: i64| {
            verify(
                &roster,
                &by,
                &signature,
                &request_payload(method, path, body, at),
            ) == SignatureCheck::Valid
        };
        assert!(holds("PUT", "/v1/asks/beastly", b"x", at));
        assert!(!holds("GET", "/v1/asks/beastly", b"x", at));
        assert!(!holds("PUT", "/v1/asks/grouchly", b"x", at));
        assert!(!holds("PUT", "/v1/asks/beastly", b"y", at));
        assert!(!holds("PUT", "/v1/asks/beastly", b"x", at + 1));
    }

    #[test]
    fn a_sealed_blob_opens_for_each_recipient_and_nobody_else() {
        use crate::secrets::EncryptionIdentity;
        let beastly = EncryptionIdentity::from_seed("beastly", [5; 32]);
        let grouchly = EncryptionIdentity::from_seed("grouchly", [6; 32]);
        let stranger = EncryptionIdentity::from_seed("stranger", [7; 32]);
        let sealed = seal(
            b"josh: approve",
            &[beastly.public_key_hex(), grouchly.public_key_hex()],
        )
        .unwrap();
        assert_eq!(open(&sealed, &beastly).unwrap(), b"josh: approve");
        assert_eq!(open(&sealed, &grouchly).unwrap(), b"josh: approve");
        assert!(open(&sealed, &stranger).is_err());
        // A changed body, or a slot moved to another recipient, does not open.
        let mut changed = sealed.clone();
        changed.body.replace_range(
            0..2,
            if &changed.body[0..2] == "00" {
                "01"
            } else {
                "00"
            },
        );
        assert!(open(&changed, &beastly).is_err());
        let mut moved = sealed.clone();
        moved.slots[1].to = moved.slots[0].to.clone();
        moved.slots.remove(0);
        assert!(open(&moved, &beastly).is_err());
        assert!(seal(b"x", &[]).is_err());
    }
}

#[cfg(test)]
mod vectors {
    //! Fixed inputs the phone app's own test checks against (android `SealTest`).
    use super::*;

    #[test]
    fn the_shown_hash_is_the_one_the_phone_computes() {
        let q = crate::questions::Question {
            id: "q1".into(),
            text: "Ship under MIT?".into(),
            options: vec!["Yes".into(), "No".into()],
            project_id: "demo".into(),
            kind: "license".into(),
            order_id: None,
            asked_by: "wisp".into(),
            asked_at: Utc::now(),
            signed_by: "wisp".into(),
            signature: String::new(),
        };
        assert_eq!(
            crate::questions::shown_hash(&q),
            "262a768f96106c35400423f697006be38f19cdac95e7fdd0978ac16f7a4a271a"
        );
    }

    /// Run with `--ignored --nocapture` to print a fresh sealed vector for the phone test.
    #[test]
    #[ignore = "prints vectors"]
    fn print_vectors_for_the_phone() {
        let phone = crate::secrets::EncryptionIdentity::from_seed("phone", [7; 32]);
        println!("phone public {}", phone.public_key_hex());
        let sealed = seal(b"hello phone", &[phone.public_key_hex()]).unwrap();
        println!("sealed {}", serde_json::to_string(&sealed).unwrap());
    }
}
