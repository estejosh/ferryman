# Running the Telegram bridge as a service, and Charon's buttons

## Charon's switch and limits as buttons

Charon (`head.grouchly`) is controlled by plain files in the ferry root, so every surface drives it the same way:

| File | Meaning |
|---|---|
| `fleet/charon/stop` exists | Charon makes no wakes. Remove it to start again. |
| `fleet/charon/limits.json` | Overrides the limits in `fleet/names.toml`, e.g. `{"per_day_usd": 3.0}`. |

Status is `GET http://127.0.0.1:9471/status` on grouchly. It answers only there; on any other machine the card shows the switch and limits and says it has no status.

The code is `ferryman_channel::charon`; both surfaces below call it.

### Telegram (Iris, `ferry telegram`)

- Main menu: a **Charon** button (shown when the bridge finds a ferry root). It shows today's and the month's spend against the limits in force, the last wake, and the buttons **Stop Charon** / **Start Charon**, **Raise today +$1**, **Raise month +$10**.
- Only the approvers' taps count (the same check as every other button).
- When Charon posts a notice with source `charon` and subject `limit` (through `ferry notify send`), the message carries **Raise today +$1**, **Raise month +$10** and **Stop Charon**. The notices pass sends the message; the bridge answers the press, so the bridge must be running on the same bot as the notices (`TELEGRAM_BOT_TOKEN`).

### Dashboard (`ferry dashboard`)

System, then **Charon**: the same numbers and buttons. Only the project's master can press them; anyone else sees the numbers. API: `GET /api/charon`, `POST /api/charon` with `{"action": "stop" | "start" | "raise_day" | "raise_month"}`.

## The bridge as a user service on grouchly

One bot can have only one `getUpdates` reader. Iris has its own bot (made 22 Nov), so the bridge does not share a bot with the steward (Cerberus). Its token is sealed in the channel vault as `TELEGRAM_BOT_TOKEN_IRIS`; read it with `ferry channel secret get`, never print it, and write it into `iris.env` as `TELEGRAM_BOT_TOKEN`. If the bridge ever shares a bot again, do not start a second reader: compare the bot ids only (the number before the colon in each token), never print the tokens.

Running on grouchly as `ferry-iris.service` (bot @eyeofirisbot, own binary `~/.local/bin/ferry-iris` so the shared `ferry` is not replaced). Redeployed 23 Nov from this branch: before that it ran a build from before the Charon buttons and before the fix that keeps the token out of the journal. Build it on grouchly (`cargo build --release -p ferryman-cli`) and copy the binary to `~/.local/bin/ferry-iris`; the target dir there is the shared `/mnt/nvme-storage/cargo-target/ferry-shared`. The unit, `~/.config/systemd/user/ferry-iris.service`:

```ini
[Unit]
Description=Iris: Ferryman Telegram bridge (@eyeofirisbot), with Charon buttons
After=network-online.target

[Service]
WorkingDirectory=/mnt/nvme-storage/repos/ferry/repos/ferryman
Environment=FERRYMAN_ROOT=/mnt/nvme-storage/repos/ferry
EnvironmentFile=%h/.config/ferryman/iris.env
ExecStart=%h/.local/bin/ferry-iris telegram
Restart=always
RestartSec=5

[Install]
WantedBy=default.target
```

`iris.env` (mode 600) holds `TELEGRAM_BOT_TOKEN` and `TELEGRAM_APPROVER_ID`. `FERRYMAN_ROOT` must be the root Charon reads (`/mnt/nvme-storage/repos/ferry`), not `~/ferry`, or the buttons would touch a different `fleet/charon`. The working directory is a project repo because root discovery from the root itself finds no projects on this machine. The master still has to run `ferry team delegate telegram-grouchly` before the bridge can act on orders; the Charon buttons are file edits and do not need it. Notices (`ferry notify send`) must use the same bot (`TELEGRAM_BOT_TOKEN_IRIS`) for the Raise/Stop buttons on limit notices to reach this bridge.
