// Ferryman chat for the browser: the twin of the Android app's Chat tab.
// Everything on the wire is sealed (seal.js); this file is keys, relay calls and screen.
import * as S from './seal.js';

// The relay has no CORS, so the browser calls it through this site's own edge, which strips
// the prefix and proxies to https://relay.ferryman.im. Requests are signed over the path the
// relay sees (/v1/...?n=...), not over this prefix.
const RELAY_BASE = '/relay';
const BY = 'phone-josh-web';
const MAX_SECONDS = 300;          // a voice note is at most 5 minutes (PROTOCOL.md)
const MAX_AUDIO_BYTES = 380_000;  // the relay takes 1 MB a blob; hex-sealed base64 audio is ~2.7x its size
const POLL_MS = 3000;

const $ = (id) => document.getElementById(id);
const main = $('main'), form = $('form'), statusEl = $('status'), textEl = $('text');

// ---------- keys (IndexedDB) ----------
// ponytail: the passkey below is a gate on opening the app, not a wrapper around the keys: the
// P-256 key is non-extractable and the X25519 key sits under a non-extractable AES key, but
// both live in this browser profile. Upgrade: derive the wrap key from a passkey PRF output.
const db = new Promise((ok, no) => {
  const r = indexedDB.open('ferry-chat', 1);
  r.onupgradeneeded = () => r.result.createObjectStore('kv');
  r.onsuccess = () => ok(r.result); r.onerror = () => no(r.error);
});
const kv = async (mode, fn) => { const d = await db; return new Promise((ok, no) => { const q = fn(d.transaction('kv', mode).objectStore('kv')); q.onsuccess = () => ok(q.result); q.onerror = () => no(q.error); }); };
const get = (k) => kv('readonly', (s) => s.get(k));
const put = (k, v) => kv('readwrite', (s) => s.put(v, k));

async function loadKeys() {
  let k = await get('keys');
  if (!k) {
    const sign = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
    const wrap = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
    const x = S.newX25519();
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const ct = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, wrap, x.priv);
    k = { sign: sign.privateKey, signPub: S.hex(new Uint8Array(await crypto.subtle.exportKey('raw', sign.publicKey))), wrap, iv, ct, xPub: S.hex(x.pub) };
    await put('keys', k);
  }
  return k;
}
const xPrivate = async (k) => new Uint8Array(await crypto.subtle.decrypt({ name: 'AES-GCM', iv: k.iv }, k.wrap, k.ct));

// The passkey gate: a fingerprint / screen-lock prompt each time the app opens, where the device has one.
async function gate() {
  if (!window.PublicKeyCredential || !(await PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable().catch(() => false))) return 'none';
  const challenge = crypto.getRandomValues(new Uint8Array(32));
  let id = await get('cred');
  if (!id) {
    const c = await navigator.credentials.create({ publicKey: {
      challenge, rp: { name: 'Ferryman' }, user: { id: crypto.getRandomValues(new Uint8Array(16)), name: 'josh', displayName: 'Josh' },
      pubKeyCredParams: [{ type: 'public-key', alg: -7 }, { type: 'public-key', alg: -257 }],
      authenticatorSelection: { authenticatorAttachment: 'platform', userVerification: 'required' } } });
    await put('cred', new Uint8Array(c.rawId));
    return 'set';
  }
  await navigator.credentials.get({ publicKey: { challenge, allowCredentials: [{ type: 'public-key', id }], userVerification: 'required' } });
  return 'ok';
}

// ---------- relay ----------
// The browser does chat and nothing else: these are the only calls it will make.
const allowed = (m, p) => (m === 'GET' && (p === '/v1/asks' || /^\/v1\/asks\/[a-z0-9-]{1,64}$/.test(p))) || (m === 'POST' && p === '/v1/answers');

async function relay(keys, method, path, body = new Uint8Array(0)) {
  if (!allowed(method, path)) throw new Error('This browser only does chat.');
  const full = `${path}?n=${S.hex(crypto.getRandomValues(new Uint8Array(16)))}`; // one signed request is taken once
  const at = Math.floor(Date.now() / 1000);
  const raw = new Uint8Array(await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, keys.sign, S.utf8(S.requestPayload(method, full, body, at))));
  const r = await fetch(RELAY_BASE + full, { method, body: body.length ? body : undefined, headers: { 'x-ferry-by': BY, 'x-ferry-at': String(at), 'x-ferry-signature': S.derLowS(raw) } });
  return { code: r.status, bytes: new Uint8Array(await r.arrayBuffer()) };
}

// ---------- chat ----------
const state = { keys: null, xpriv: null, lines: [], pending: [], seen: new Map(), master: null, keyList: null, homes: [], admitted: false, timer: 0, busy: false };

/**
 * The home keys come sealed in the ask list, but anyone who knows this browser's public key, the
 * relay too, can seal to it. So a list counts only with the master's signature, checked with the
 * key this site was published with (master.json, from home, never from the relay).
 */
async function takeKeyLists(lists) {
  state.master ??= await fetch('master.json').then((r) => (r.ok ? r.json() : null)).catch(() => null);
  if (!state.master) return;
  const best = S.newestKeyList(state.keyList, lists, state.master);
  if (best && best !== state.keyList) { state.keyList = best; await put('key_list', best); }
  state.homes = S.homesOf(best);
}

/** Merge the chat of every home machine's list, newest list's copy winning for the same line. */
function takeLists(lists) {
  const map = new Map();
  for (const l of lists) for (const c of l.chat ?? []) map.set(`${c.who}|${c.at}|${c.text}`, c);
  state.lines = [...map.values()].sort((a, b) => (a.at < b.at ? -1 : 1));
}

async function poll() {
  if (state.busy || document.hidden) return;
  state.busy = true;
  try {
    const slots = await relay(state.keys, 'GET', '/v1/asks');
    if (slots.code === 401) { state.admitted = false; await put("admitted", false); return render(); }
    if (slots.code === 429) { statusEl.textContent = 'Slow down, waiting a moment.'; return; }
    if (slots.code !== 200) throw new Error('relay ' + slots.code);
    if (!state.admitted) { state.admitted = true; await put('admitted', true); }
    let changed = false;
    for (const s of JSON.parse(S.text(slots.bytes))) {
      const stamp = `${s.at}/${s.size}`;
      if (state.seen.get(s.name)?.stamp === stamp) continue;
      const r = await relay(state.keys, 'GET', '/v1/asks/' + s.name);
      if (r.code !== 200) continue;
      let list;
      try { list = JSON.parse(S.text(S.open(JSON.parse(S.text(r.bytes)), state.xpriv))); } catch { continue; } // not for this browser
      state.seen.set(s.name, { stamp, list }); changed = true;
    }
    if (changed) {
      const lists = [...state.seen.values()].map((v) => v.list);
      takeLists(lists);
    }
    if (changed || !state.homes.length) await takeKeyLists([...state.seen.values()].map((v) => v.list.key_list));
    state.pending = state.pending.filter((p) => Date.now() - p.t < 120_000 && !state.lines.some((l) => l.who === 'josh' && l.at >= p.sent_at && (p.text ? l.text === p.text : true)));
    statusEl.textContent = '';
    render();
  } catch (e) {
    statusEl.textContent = navigator.onLine ? 'Cannot reach home right now.' : 'You are offline.';
  } finally { state.busy = false; }
}

const b64 = (bytes) => { let s = ''; for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000)); return btoa(s); };
const unb64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
const audioMime = (b) => (b[0] === 0x4f && b[1] === 0x67 ? 'audio/ogg' : b[0] === 0x1a && b[1] === 0x45 ? 'audio/webm' : 'audio/mpeg');

async function send(text, audio, mime, seconds) {
  if (!state.homes.length && [...state.seen.values()].some((v) => v.list.key_list)) { say('Not sent: this browser could not check that the home machines are really yours.', true); return false; }
  if (!state.homes.length) { say('Not connected to home yet. Wait for the first message from your concierge, then try again.', true); return false; }
  const env = { id: S.hex(crypto.getRandomValues(new Uint8Array(16))), text, sent_at: S.nowRfc3339(), by: BY };
  const raw = new Uint8Array(await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, state.keys.sign, S.utf8(S.chatPayload(env, audio))));
  const chat = { ...env, signature: S.derLowS(raw), voice_reply: false };
  if (audio) Object.assign(chat, { audio: b64(audio), audio_mime: mime, duration_s: seconds });
  const sealed = S.utf8(JSON.stringify(S.seal(S.utf8(JSON.stringify({ chat })), state.homes)));
  if (sealed.length > 1_000_000) { say('That message is too big to send. Try a shorter voice note.', true); return false; }
  const r = await relay(state.keys, 'POST', '/v1/answers', sealed);
  if (r.code !== 201) { say(`Home did not take that (code ${r.code}). Try again.`, true); return false; }
  state.pending.push({ text, sent_at: env.sent_at, t: Date.now(), voice: !!audio, seconds });
  render();
  return true;
}

// ---------- voice ----------
let rec = null;
async function toggleMic() {
  if (rec) { rec.stop(); return; }
  const mime = ['audio/ogg;codecs=opus', 'audio/webm;codecs=opus'].find((m) => window.MediaRecorder && MediaRecorder.isTypeSupported(m));
  if (!mime) return say('This browser cannot record voice notes. Type instead.', true);
  let stream;
  try { stream = await navigator.mediaDevices.getUserMedia({ audio: true }); } catch { return say('Microphone not allowed. Allow it in the browser settings to send voice notes.', true); }
  const parts = [], t0 = Date.now();
  const r = new MediaRecorder(stream, { mimeType: mime, audioBitsPerSecond: 8000 }); // speech at 8 kbit/s keeps 5 minutes under the relay's blob limit
  rec = r; $('mic').textContent = 'Stop'; $('mic').classList.add('rec');
  const cap = setTimeout(() => { say('A voice note can be 5 minutes at most. Sending what you have.', true); r.stop(); }, MAX_SECONDS * 1000);
  r.ondataavailable = (e) => parts.push(e.data);
  r.onstop = async () => {
    clearTimeout(cap); stream.getTracks().forEach((t) => t.stop()); rec = null;
    $('mic').textContent = 'Voice'; $('mic').classList.remove('rec');
    const bytes = new Uint8Array(await new Blob(parts).arrayBuffer());
    const seconds = Math.min(MAX_SECONDS, Math.max(1, Math.round((Date.now() - t0) / 1000)));
    if (bytes.length > MAX_AUDIO_BYTES) return say('That voice note is too long to send. Keep it shorter.', true);
    await send('', bytes, mime.startsWith('audio/ogg') ? 'audio/ogg' : 'audio/webm', seconds);
  };
  r.start(1000);
}

// ---------- screen ----------
function say(msg, bad) { statusEl.textContent = msg; statusEl.className = bad ? 'err' : ''; }
const el = (tag, cls, txt) => { const e = document.createElement(tag); if (cls) e.className = cls; if (txt != null) e.textContent = txt; return e; };
const STATE = { sent: 'Sent', read: 'Seen', answered: 'Answered', notice: '' };
const clock = (iso) => { const d = new Date(iso); return isNaN(d) ? '' : d.toLocaleString([], { weekday: 'short', hour: '2-digit', minute: '2-digit' }); };

function bubble(line, mine) {
  const row = el('div', 'row' + (mine ? ' josh' : ''));
  const col = el('div');
  const b = el('div', 'bubble');
  const text = line.text || line.transcript || (line.audio ? '' : '');
  if (text) b.append(text);
  if (line.transcript && line.text) b.append(el('div', 'meta', 'Heard: ' + line.transcript));
  if (line.audio) {
    try {
      const bytes = unb64(line.audio);
      const a = el('audio'); a.controls = true; a.src = URL.createObjectURL(new Blob([bytes], { type: audioMime(bytes) }));
      b.append(a);
    } catch { b.append(el('div', 'note', 'Voice note could not be played.')); }
  } else if (line.duration_s && !text) b.append(el('span', 'note', `Voice note, ${line.duration_s} s`));
  if (line.buttons?.length) b.append(el('div', 'meta', 'Answer this on your phone.'));
  col.append(b, el('div', 'meta', [clock(line.at), mine ? STATE[line.state] : ''].filter(Boolean).join(' · ')));
  row.append(col);
  return row;
}

let lastSig = "";
function render() {
  // Redraw only on a change, so a voice note that is playing is not cut off by the 3 s read.
  const sig = JSON.stringify([state.admitted, state.lines.map((l) => [l.at, l.state, l.text, l.audio?.length]), state.pending.length]);
  if (sig === lastSig) return;
  lastSig = sig;
  main.replaceChildren();
  form.hidden = !state.admitted;
  if (!state.admitted) return renderAdmit();
  for (const l of state.lines) main.append(bubble(l, l.who === 'josh'));
  for (const p of state.pending) main.append(bubble({ text: p.text || (p.voice ? `Voice note, ${p.seconds} s` : ''), at: p.sent_at, state: 'sent' }, true));
  if (!state.lines.length && !state.pending.length) main.append(el('p', 'note', 'No messages yet. Say hello.'));
  main.scrollTop = main.scrollHeight;
}

async function code() {
  const h = S.sha256hex(`${state.keys.signPub}:${state.keys.xPub}`);
  const n = (parseInt(h.slice(0, 8), 16) % 1_000_000).toString().padStart(6, '0');
  return n.slice(0, 3) + ' ' + n.slice(3);
}

async function renderAdmit() {
  const card = el('div', 'card');
  card.append(el('h2', null, 'Add this browser'),
    el('p', null, 'On your phone, open Ferryman, choose Add a browser, and paste the text below. Check that the code on your phone matches this one, then approve with your fingerprint.'),
    el('div', 'code', await code()));
  const blob = el('textarea', 'blob'); blob.readOnly = true; blob.rows = 4;
  blob.value = `ferry-web-v1:${BY}:${state.keys.signPub}:${state.keys.xPub}`;
  const copy = el('button', null, 'Copy the text');
  copy.onclick = async () => { blob.select(); try { await navigator.clipboard.writeText(blob.value); copy.textContent = 'Copied'; } catch { /* selected: copy by hand */ } };
  card.append(blob, copy, el('p', 'note', 'Waiting for your phone to approve. This page checks every few seconds.'));
  main.append(card);
}

// ---------- start ----------
async function start() {
  if ('serviceWorker' in navigator) navigator.serviceWorker.register('sw.js').catch(() => {});
  try { await gate(); } catch { main.append(el('p', 'err card', 'Unlock this device to open the chat, then reload.')); return; }
  state.keys = await loadKeys();
  state.xpriv = await xPrivate(state.keys);
  state.keyList = (await get('key_list')) ?? null;
  await takeKeyLists([]); // the kept list is checked again too
  state.admitted = !!(await get('admitted')); // confirmed again by the first poll
  render();
  $('mic').onclick = toggleMic;
  form.onsubmit = async (e) => {
    e.preventDefault();
    const t = textEl.value.trim();
    if (!t) return;
    $('send').disabled = true;
    if (await send(t, null)) textEl.value = '';
    $('send').disabled = false;
  };
  textEl.onkeydown = (e) => { if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); form.requestSubmit(); } };
  poll();
  setInterval(poll, POLL_MS);
  document.addEventListener('visibilitychange', poll);
}
start();
