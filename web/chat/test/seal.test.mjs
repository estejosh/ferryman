// Run: node --import ./test/register.mjs --test test/   (from web/chat)
// vectors.json comes from the Rust crate (see X:\ferrytmp\concierge\vectors, `vectors gen`).
// Set FERRY_JS_OUT=<file> to also write what Rust must open/verify (`vectors check <file>`).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { ed25519 } from '@noble/curves/ed25519.js';
import * as S from '../seal.js';

const V = JSON.parse(readFileSync(new URL('./vectors.json', import.meta.url), 'utf8'));
const subtle = globalThis.crypto.subtle;
const out = { signed: [] };

test('opens a blob sealed by the Rust code', () => {
  const priv = S.unhex(V.x_seed_hex);
  assert.equal(S.hex(S.publicOf(priv)), V.x_public_hex);
  assert.equal(S.text(S.open(V.sealed, priv)), V.plaintext);
});

test('a stranger cannot open it, and a changed body does not open', () => {
  assert.throws(() => S.open(V.sealed, S.newX25519().priv), /not sealed/);
  const bad = structuredClone(V.sealed);
  bad.body = (bad.body.startsWith('00') ? '01' : '00') + bad.body.slice(2);
  assert.throws(() => S.open(bad, S.unhex(V.x_seed_hex)));
});

test('seals to every recipient; the blob opens for each (and Rust opens it: see check)', () => {
  const a = S.newX25519(), b = S.newX25519();
  const sealed = S.seal(S.utf8('josh: hello'), [S.hex(a.pub), S.hex(b.pub)]);
  assert.equal(sealed.format, 'ferry-seal-v1');
  assert.equal(S.text(S.open(sealed, a.priv)), 'josh: hello');
  assert.equal(S.text(S.open(sealed, b.priv)), 'josh: hello');
  assert.throws(() => S.seal(S.utf8('x'), []), /nobody/);
  // The one Rust opens in `vectors check`.
  const me = S.unhex(V.x_seed_hex);
  out.seed_hex = V.x_seed_hex;
  out.plaintext = '{"chat":{"id":"00","text":"from the browser"}}';
  out.sealed = S.seal(S.utf8(out.plaintext), [S.hex(S.publicOf(me))]);
});

test('request payload equals Rust, and the Rust signature verifies over it', () => {
  const r = V.request;
  const payload = S.requestPayload(r.method, r.path, S.utf8(r.body_utf8), r.at);
  assert.equal(payload, r.payload);
  assert.ok(ed25519.verify(S.unhex(r.ed25519_signature_hex), S.utf8(payload), S.unhex(r.ed25519_public_hex)));
});

async function webKey() {
  const pair = await subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
  const pub = new Uint8Array(await subtle.exportKey('raw', pair.publicKey));
  return { pair, pub };
}

test('chat payload string, and a low-S DER signature that WebCrypto verifies', async () => {
  const env = { id: 'ab'.repeat(16), by: 'phone-josh-web', sent_at: '2026-12-14T01:02:03+00:00', text: 'Hello' };
  const payload = S.chatPayload(env, null);
  assert.equal(payload,
    `ferryman-chat-v1\n${env.id}\nphone-josh-web\n2026-12-14T01:02:03+00:00\n` +
    '185f8db32271fe25f561a6fc938b2e264306ec304eda518007d1764826381969\n' +   // sha256("Hello")
    'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855');      // sha256("")
  const withAudio = S.chatPayload(env, Uint8Array.of(1, 2, 3));
  assert.notEqual(withAudio, payload);
  assert.match(S.nowRfc3339(new Date(1765000000123)), /^2025-12-06T05:46:40\+00:00$/);
  const { pair, pub } = await webKey();
  assert.equal(pub.length, 65); assert.equal(pub[0], 4); // uncompressed SEC1, as the key list holds
  for (let i = 0; i < 30; i++) { // both halves of the curve order get exercised
    const raw = new Uint8Array(await subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, pair.privateKey, S.utf8(payload)));
    const der = S.derLowS(raw);
    const back = S.rawOfDer(S.unhex(der));
    assert.ok(await subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, pair.publicKey, back, S.utf8(payload)));
    assert.ok(BigInt('0x' + S.hex(back.slice(32))) <= 0x7fffffff800000007fffffffffffffffde737d56d38bcf4279dce5617e3192a8n, 'low-S');
  }
  const raw = new Uint8Array(await subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, pair.privateKey, S.utf8(payload)));
  out.signed.push({ what: 'chat envelope', by: 'phone-josh-web', public_hex: S.hex(pub), payload, signature_hex: S.derLowS(raw) });
  // A different payload does not verify under the same signature: the text is bound.
  const other = S.chatPayload({ ...env, text: 'Hullo' }, null);
  assert.equal(await subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, pair.publicKey, S.rawOfDer(S.unhex(S.derLowS(raw))), S.utf8(other)), false);
  // The request signature the relay checks: method, path with ?n=, body hash, time.
  const rp = S.requestPayload('POST', '/v1/answers?n=' + 'cd'.repeat(16), S.utf8('{}'), 1765000000);
  const rraw = new Uint8Array(await subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, pair.privateKey, S.utf8(rp)));
  out.signed.push({ what: 'relay request', by: 'phone-josh-web', public_hex: S.hex(pub), payload: rp, signature_hex: S.derLowS(rraw) });
  out.stranger_public_hex = S.hex((await webKey()).pub);
});

test('one message told by two home machines is one line, with the furthest state', () => {
  const g = { chat: [{ who: 'josh', text: 'hone?', at: '2026-12-24T02:55:50+00:00', order: 'app-1', state: 'answered' },
    { who: 'concierge', text: 'Quiet.', at: '2026-12-24T02:55:56+00:00', order: 'app-1', state: 'answered' }] };
  const b = { chat: [{ who: 'josh', text: 'hone?', at: '2026-12-24T02:55:55.373499100+00:00', order: 'app-1', state: 'sent' }] };
  for (const lists of [[g, b], [b, g]]) assert.deepEqual(S.mergeChat(lists).map((l) => [l.who, l.state]), [['josh', 'answered'], ['concierge', 'answered']]);
  assert.equal(S.mergeChat([b, { chat: [{ ...b.chat[0], order: 'app-2' }] }, {}]).length, 2, 'really sent twice');
});

test('a key list counts only with the master signature, unchanged, and never an older one', () => {
  const { list, master } = V.key_list;                    // signed by the Rust code
  assert.ok(S.keyListHolds(list, master));
  assert.deepEqual(S.homesOf(list), [list.keys[0].encryption_key]);
  const changed = (f) => { const l = structuredClone(list); f(l); return l; };
  const evil = 'ee'.repeat(32);
  for (const bad of [
    changed((l) => { l.keys[0].encryption_key = evil; }), // the relay swaps in its own key
    changed((l) => { l.keys.push({ name: 'evil', role: 'home', public_key: evil, encryption_key: evil }); }),
    changed((l) => { l.issued_at = '2030-01-01T00:00:00Z'; }),
    changed((l) => { l.signature = ''; }), changed((l) => { delete l.signature; }), {}, null,
  ]) assert.equal(S.keyListHolds(bad, master), false);
  // Signed properly, but by someone else calling himself the master.
  assert.equal(S.keyListHolds(V.key_list.forged, master), false);
  assert.equal(S.keyListHolds(V.key_list.forged, { ...master, public_key: V.key_list.forger_public_hex }), true);
  const newer = V.key_list.newer;
  assert.equal(S.newestKeyList(null, [list, newer], master), newer);
  assert.equal(S.newestKeyList(newer, [list], master), newer, 'an older list is not taken');
  assert.equal(S.newestKeyList(null, [V.key_list.forged, undefined], master), null);
  assert.equal(S.newestKeyList(list, [V.key_list.forged], master), list);
});

test('an unadmitted browser key is refused by the relay key list (Rust `check` proves it)', async () => {
  // The browser cannot test the relay's key list; `vectors check` verifies each signature above
  // against a list holding some other key under the name phone-josh-web and refuses it.
  assert.notEqual(out.stranger_public_hex, out.signed[0].public_hex);
});

test.after(() => { if (process.env.FERRY_JS_OUT) writeFileSync(process.env.FERRY_JS_OUT, JSON.stringify(out)); });
