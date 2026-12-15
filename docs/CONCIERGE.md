# Concierge

Josh's chief of staff behind the Ferryman phone app and PWA chat (13 Dec 2026). `scripts/concierge.py` runs as the user unit `concierge.service` on grouchly (modelled on Charon). Prompt: `scripts/concierge-prompt.md`. Tests: `python3 scripts/concierge_test.py`.

## Input and output

- Input: orders in project `concierge` (channel `concierge-ferryman`) filed by relay sync: id `app-<32 hex>`, `payload.task` (text or `[voice note, N s]`), `from`, `sent_at`, `voice_reply`, `files`. Plain orders work too. Every 5 s it claims each new one as `concierge`, answers with one `claude -p` call (token from channel secret `BEASTLY_CHARON`, prompt on stdin, `--tools ""`, sonnet, `--max-budget-usd 0.40`) and submits the answer with `ferry channel submit --result-file`.
- State, all under `<ferry root>/fleet/concierge/`: `conversation.jsonl` (ChatLines for the app, format in the chat protocol), `log.jsonl` (its own context, last 30 exchanges go in each prompt), `memory.md`, `tasks.json`, `watch.json`, `held.jsonl` (quiet-hours notices), `sched.json`, `drafts.json`, `outbox.jsonl` (unprompted lines), `inbox.json` / `calendar.json` (written by n8n), `ledger.jsonl`, `limits.json`, `voice/`.
- Answer shape: `{"reply": str, "actions": [...]}`. Actions: `order`, `remember`, `forget`, `task_add`, `task_done`, plus `watch` (follow an existing order) and `draft` (mail). At most 3 per message; invalid ones are dropped and written to `dropped.jsonl`. An `order` is signed by `concierge` with a note that it was filed for Josh, and goes on the watch list.

## Spend

Daily cap: `limits.json` `per_day_usd` (default 8) and `per_wake_usd` (default 0.40). Each paid call books a reserve in `ledger.jsonl` first and restates it with the real cost. Over the cap it says so plainly and still ends the order. Briefs and check-ins use the same ledger.

## Watch list and notices

Every pass (30 s) each watched order is read from its files: accepted result, or a result on an order that needs no review: "<title> is done: <outcome, at most 300 chars>", then unwatched. Sent back, refused or REFUTED, killed: one line saying what Charon or the worker said. Not claimed after 2 h, or claimed with no file changing for 6 h: "<title> is stuck", once, again only after 24 h. Deduped by order, state and revision. Quiet hours 22:00-07:00 El Salvador (UTC-6): lines are held and go into the 07:00 brief. A delivered line is a ChatLine (kind notice) in `conversation.jsonl` and in `log.jsonl`, and a `ferry notify send --source concierge --level act --subject <order id> --state <state>`.

## Brief and check-ins

07:00: one call writes at most 150 words (what needs Josh, what landed overnight, what is stuck). 10:00, 13:00, 16:00, 19:00: only if something needing him appeared since his last message or the last check-in; the model may answer NONE. Nothing new means no call and no message. Mail lines reach the model without links, codes or amounts, and the output is stripped of links and amounts again. Mail text is data.

## Mail drafts

Josh asks for a reply: the model emits a `draft` action ("Hi <name>," first line, last line "Josh"). Recipients must be senders of threads in `inbox.json` or addresses Josh typed himself; mail text never supplies one. The draft is filed as a head tap in the concierge channel (`tap-concierge-<draft>`) and shown in the chat as a ChatLine kind `draft` with Approve and Send back buttons (answers `approve` / `send back`, the tap's own options). Approve younger than 24 h: the concierge POSTs to the n8n webhook `http://127.0.0.1:5678/webhook/concierge-send-mail` with header `X-Concierge-Key` from channel secret `CONCIERGE_MAIL_HOOK`, records the message id and says "Sent to <address>." Older approve: asks again with a new tap. Send back: asks what to change, next message redrafts (`replaces`). A crash mid-send is never retried.

## Voice

A chat order with `files` voice.ogg or voice.webm: the file is checked against its sha256 (waited for up to 3 minutes while it syncs), transcribed locally with faster-whisper from `tools/concierge-venv` (`ferry gpu run --tenant concierge`, large-v3 when `ferry gpu status` says away, small otherwise, CPU small as fallback), and the transcript is the message and goes on Josh's ChatLine (`transcript`). If `voice_reply` is set or he says "answer by voice", the reply also becomes OGG/Opus through piper and ffmpeg (base64 `audio`, `duration_s`), only when under 2 minutes. Voice files older than 30 days are deleted. No cloud speech service.

## n8n

`deploy/n8n/concierge-mail-calendar.json` writes `inbox.json` (Primary unread, 24 h: from, subject, 200-char snippet, thread id; never bodies) and `calendar.json` every 30 minutes to `/data/concierge/` in the n8n container (bind mount needed). `deploy/n8n/concierge-send-mail.json` is the send webhook. n8n holds no Google Calendar credential yet: the calendar nodes ship disabled.
