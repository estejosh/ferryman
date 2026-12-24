# Concierge chat protocol (shared by relay sync, concierge.py, Android app, PWA)

Code: crates/ferryman-server/src/relay_sync.rs (ChatEnvelope, check_chat, file_chat,
conversation), scripts/concierge.py, android/.../Chat.kt, web/chat/.

Owner: claude-ai-josh session, 13-14 Dec 2026. Branches: feat/concierge-relay-chat (Rust),
feat/concierge-brain (Python), feat/concierge-app-chat (Android), feat/concierge-pwa (PWA).

## Phone/browser -> home: ChatEnvelope

Sealed with the existing `relay::seal` format to every key with role `home` on the relay key
list, POSTed to `/v1/answers` exactly like an AnswerEnvelope. The HTTP request is signed by the
sender's relay key as today (`x-ferry-by: phone-josh-poll` for the APK, `phone-josh-web` for
the PWA).

Plaintext JSON (top-level key `chat`, so it never parses as an AnswerEnvelope, which needs `answer`):

```json
{"chat": {
  "id": "32 lowercase hex chars (random 128-bit)",
  "text": "Josh's words (may be empty when audio is present)",
  "sent_at": "2026-12-14T01:02:03+00:00",
  "by": "phone-josh-poll",
  "audio": "base64 of OGG/Opus bytes, optional",
  "audio_mime": "audio/ogg, optional",
  "duration_s": 12,
  "voice_reply": false,
  "signature": "hex DER P-256 ECDSA, low-S"
}}
```

Signed payload (UTF-8, `\n` separated, no trailing newline):

```
ferryman-chat-v1
{id}
{by}
{sent_at}
{sha256 hex of text UTF-8 bytes}
{sha256 hex of the decoded audio bytes, or sha256 of empty input when no audio}
```

`sent_at` is RFC 3339 UTC, whole seconds, `+00:00` suffix, exactly as in the JSON.
Home checks: `by` is a key on the relay key list with role `delegate` (phone) whose name is
`phone-josh-poll` or `phone-josh-web`; signature verifies with that key; `sent_at` within 24 h;
audio at most 360 KB decoded (a sealed blob is about 2.7x the audio; the relay takes 1 MB) and duration at most 300 s. Refused envelopes are never filed.

Filed as a new order in project `concierge`, id `app-<id>`, kind `chat`, signed by the home
machine's own key, with `from: <by>` in the payload; first machine wins by id. Audio is an order file
(`payload.files`, stored at `<comms>/concierge-ferryman/files/orders/app-<id>/voice.ogg`, or `voice.webm`
when `audio_mime` is webm; never in a message); the order task text is the
typed text, or `[voice note, N s]` until the transcript exists. Flag `voice_reply` true means
answer by voice too.

## Home -> phone/browser: AskList.chat

`AskList` gains `chat: Vec<ChatLine>` (serde default, skip if empty). Sealed with the asks to
every `delegate` key that has an encryption key (APK and PWA both).

```json
{"who": "josh" | "concierge",
 "text": "...",
 "at": "RFC 3339",
 "order": "app-... (the concierge order the line belongs to, optional)",
 "state": "sent" | "read" | "answered" | "notice",
 "kind": "chat" | "brief" | "checkin" | "notice" | "draft",
 "transcript": "optional, for Josh's voice notes",
 "audio": "optional base64 OGG (concierge voice replies only; budget below)",
 "duration_s": 0,
 "buttons": [{"label": "Approve", "project": "...", "question": "...", "answer": "Approve"}]}
```

Last 100 lines, oldest first. Total base64 audio in one list at most 300 KB: newest first wins,
older lines drop their `audio` (keep `duration_s`). `buttons` point at an existing ask in the
same AskList (`project` + `question` id); the client answers them through the existing
fingerprint answer path, never through chat.

Source of the lines: `<ferry root>/fleet/concierge/conversation.jsonl`, one JSON ChatLine per
line, appended by concierge.py (Josh's message when it claims the order, its reply, every
notice, brief, check-in and draft). Relay sync also shows chat orders not yet in that file as
`state: sent`, and marks Josh's line `read` once claimed, `answered` once a result exists.

## Alerts while the app is closed

The blob a home machine PUTs to `/v1/asks/<machine>` starts with a readable `news` object, before the
sealed fields: `{"news":{"chat":<unix s>,"brief":<bool>,"ask":<unix s>},"format":...}`. `chat` is the
newest concierge line that is not a `notice`, `ask` the newest open ask, 0 for none. Opening a list needs
Josh's fingerprint, so the Android background check (every 15 minutes) goes by these times alone, reading
only the first 256 bytes with the poll key. The relay learns when something came, never what.

## Cadence

Relay sync runs every 5 s while any concierge chat order is unanswered (up to 2 min after the
newest one), otherwise every 60 s. The key list PUT is skipped when unchanged since the last
accepted PUT in this process (rate limit 60 requests/min per key).

## Concierge STATE

`<ferry root>/fleet/concierge/`: conversation.jsonl, log.jsonl, memory.md, tasks.json,
watch.json, outbox.jsonl (alias of conversation lines it sent unprompted), inbox.json,
calendar.json, drafts.json, voice/ (TTS output, deleted after 30 days).

## On grouchly

- Project id `concierge`; workspace `/mnt/nvme-storage/repos/ferry/repos/concierge`; channel
  `/mnt/nvme-storage/repos/ferry/comms/concierge-ferryman`; STATE `/mnt/nvme-storage/repos/ferry/fleet/concierge/`.
- Agent `concierge` (key pinned in `fleet/local/agents-pinned/concierge.pub`), member on every live
  project's roster. Chat orders `app-<id>` are addressed to `concierge` and signed by the home
  machine that filed them (beastly or grouchly).
- Browser admit: `POST /api/phone/web` `{signer_key, encryption_key}` on the home dashboard with the
  master's session (from the phone, fingerprint); `DELETE` revokes. AskList carries `key_list` so the
  browser learns the home keys.
  The browser takes that list only with the master's signature, never one older than it holds. The
  master's public key is `master.json` beside the page, written by the deployer from the fleet folder
  (`{"name", "public_key"}`), so it never comes from the relay. Without it nothing is sent.
