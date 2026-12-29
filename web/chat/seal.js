// The relay's wire formats, byte for byte the same as ferryman_channel::relay and the
// Android app's Seal.kt / Signer.kt. Pure (no DOM, no network) so `node --test` checks it.
import { ed25519, x25519 } from '@noble/curves/ed25519.js';
import { chacha20poly1305 } from '@noble/ciphers/chacha.js';
import { hkdf } from '@noble/hashes/hkdf.js';
import { sha256 } from '@noble/hashes/sha2.js';

export const FORMAT = 'ferry-seal-v1';
const enc = new TextEncoder();
const dec = new TextDecoder();
const zeroNonce = new Uint8Array(12);

export const hex = (b) => Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
export const unhex = (s) => {
  if (!/^([0-9a-fA-F]{2})*$/.test(s)) throw new Error('not hex');
  return Uint8Array.from(s.match(/../g) ?? [], (h) => parseInt(h, 16));
};
export const sha256hex = (b) => hex(sha256(typeof b === 'string' ? enc.encode(b) : b));
const rand = (n) => crypto.getRandomValues(new Uint8Array(n));
const cat = (...a) => { const o = new Uint8Array(a.reduce((n, x) => n + x.length, 0)); let i = 0; for (const x of a) { o.set(x, i); i += x.length; } return o; };

export const newX25519 = () => { const priv = rand(32); return { priv, pub: x25519.getPublicKey(priv) }; };
export const publicOf = (priv) => x25519.getPublicKey(priv);

const slotKey = (shared, epk, to) => hkdf(sha256, shared, cat(epk, to), enc.encode(FORMAT), 32);

/** Seal `plain` (Uint8Array) to each X25519 public key (hex). Returns the JSON object. */
export function seal(plain, to) {
  if (!to.length) throw new Error('sealed to nobody');
  const content = rand(32), nonce = rand(12);
  const body = chacha20poly1305(content, nonce, enc.encode(FORMAT)).encrypt(plain);
  const slots = to.map((recipient) => {
    const r = unhex(recipient);
    if (r.length !== 32) throw new Error('not a 32-byte key');
    const { priv, pub } = newX25519();
    const key = chacha20poly1305(slotKey(x25519.getSharedSecret(priv, r), pub, r), zeroNonce).encrypt(content);
    return { to: hex(r), epk: hex(pub), key: hex(key) };
  });
  return { format: FORMAT, slots, nonce: hex(nonce), body: hex(body) };
}

/** Open a sealed blob with this browser's raw X25519 private key. Throws when it is not for us. */
export function open(sealed, priv) {
  if (sealed.format !== FORMAT) throw new Error('not ' + FORMAT);
  const mine = publicOf(priv);
  const slot = sealed.slots.find((s) => s.to === hex(mine));
  if (!slot) throw new Error('not sealed to this browser');
  const epk = unhex(slot.epk);
  const content = chacha20poly1305(slotKey(x25519.getSharedSecret(priv, epk), epk, mine), zeroNonce).decrypt(unhex(slot.key));
  return chacha20poly1305(content, unhex(sealed.nonce), enc.encode(FORMAT)).decrypt(unhex(sealed.body));
}

/** relay::request_payload: what a request to the relay signs. `body` is a Uint8Array. */
export const requestPayload = (method, pathAndQuery, body, at) =>
  `ferry-relay-v1\n${method.toUpperCase()}\n${pathAndQuery}\n${sha256hex(body)}\n${at}`;

/** relay::key_list_payload: Rust writes the time with +00:00 where the JSON has Z. */
const keyListPayload = (list) =>
  `ferry-relay-keys-v1\n${list.issued_at.replace(/Z$/, '+00:00')}\n` +
  list.keys.map((k) => `${k.name}\n${k.role}\n${k.public_key}\n${k.encryption_key ?? '-'}\n`).join('');

/** relay::key_list_holds: is this list signed by the master? `master` is {name, public_key}. */
export function keyListHolds(list, master) {
  try {
    return list.signed_by.toLowerCase() === master.name.toLowerCase()
      && new Set(list.keys.map((k) => k.name)).size === list.keys.length
      && list.keys.every((k) => (k.role === 'home' || k.role === 'delegate') && /^[a-z0-9-]+$/.test(k.name)
        && /^[0-9a-fA-F]+$/.test(k.public_key) && (k.encryption_key == null || /^[0-9a-fA-F]{64}$/.test(k.encryption_key)))
      && ed25519.verify(unhex(list.signature), enc.encode(keyListPayload(list)), unhex(master.public_key), { zip215: false });
  } catch { return false; }
}

/** The newest list the master signed, never older than `held`: an old one could bring back a removed machine. */
export const newestKeyList = (held, lists, master) =>
  [held, ...lists].filter((l) => l && keyListHolds(l, master))
    .reduce((best, l) => (!best || Date.parse(l.issued_at) > Date.parse(best.issued_at) ? l : best), null);

/** Whom to seal to: the home machines on a list. */
export const homesOf = (list) => (list?.keys ?? []).filter((k) => k.role === 'home' && k.encryption_key).map((k) => k.encryption_key);

/** The ChatEnvelope signing payload (PROTOCOL.md). `audio` is the decoded bytes or null. */
export const chatPayload = ({ id, by, sent_at, text }, audio) =>
  `ferryman-chat-v1\n${id}\n${by}\n${sent_at}\n${sha256hex(text)}\n${sha256hex(audio ?? new Uint8Array(0))}`;

const RANK = { sent: 1, read: 2, answered: 3 };
/**
 * The chat of every home machine's list as one, oldest first. Josh's message is its order: each
 * machine gives it its own time. The furthest state wins (same as Chat.kt show).
 */
export function mergeChat(lists) {
  const map = new Map();
  for (const l of lists) for (const c of l.chat ?? []) {
    const key = c.who === 'josh' && c.order ? `josh|${c.order}` : `${c.who}|${c.at}|${c.text}`;
    const old = map.get(key);
    if (!old || (RANK[c.state] ?? 0) >= (RANK[old.state] ?? 0)) map.set(key, c);
  }
  return [...map.values()].sort((a, b) => Date.parse(a.at) - Date.parse(b.at));
}

/** RFC 3339 UTC, whole seconds, +00:00 suffix. */
export const nowRfc3339 = (d = new Date()) => d.toISOString().slice(0, 19) + '+00:00';

const N = 0xffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551n;
const big = (b) => BigInt('0x' + (hex(b) || '0'));
const der = (n) => { // minimal positive DER INTEGER
  let h = n.toString(16); if (h.length % 2) h = "0" + h;
  let b = unhex(h);
  if (b[0] & 0x80) b = cat(Uint8Array.of(0), b);
  return cat(Uint8Array.of(2, b.length), b);
};
/** WebCrypto's raw r||s signature as low-S DER hex (what the relay and home take). */
export function derLowS(raw) {
  if (raw.length !== 64) throw new Error('not a P-256 signature');
  const r = big(raw.slice(0, 32));
  let s = big(raw.slice(32));
  if (s > N >> 1n) s = N - s;
  const body = cat(der(r), der(s));
  return hex(cat(Uint8Array.of(0x30, body.length), body)); // < 128 bytes, short length form
}
/** Back to r||s for WebCrypto verify (tests). */
export function rawOfDer(d) {
  const i8 = (o) => { const l = d[o + 1]; const v = d.slice(o + 2, o + 2 + l); return [BigInt('0x' + hex(v)), o + 2 + l]; };
  const [r, o] = i8(2); const [s] = i8(o);
  const p = (n) => unhex(n.toString(16).padStart(64, '0'));
  return cat(p(r), p(s));
}

export const utf8 = (s) => enc.encode(s);
export const text = (b) => dec.decode(b);
