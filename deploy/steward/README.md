# Another tool's approvals in the one inbox (steward)

## `ferry channel head confirm`

For a tool that needs the master's yes before it acts. The card is a `head` kind question with
Approve and Deny that only the master's phone (fingerprint) can answer: machines hold the
master's key too, and this can mean root on a server. Nobody can reword it, the lead included.
It shows on the phone, the dashboard and Telegram (as a link), and the first answer wins.

```sh
ferry channel head --workspace <repo> confirm --id confirm-<name> --text-file words.txt   # ask, once
ferry channel head --workspace <repo> confirm --id confirm-<name>                         # state, JSON
ferry channel head --workspace <repo> confirm --id confirm-<name> --close "Settled there" # asker only
```

It prints `{"asked", "closed", "effect", "answer"}`. Act only when `effect` is true, and have
whatever acts check the signature and the words itself (`inbox.py` does).

"First answer wins" is exact on one machine. Two machines that answer before they sync still
meet as a sync conflict, so the tool that acts must also refuse a second run.

At home the phone app sends other answers to the computer, which signs them with its own key.
For a `confirm-` id it signs them itself and sends them through the relay, home or away, so it
needs a build that does that.

## The steward

- `inbox.py` goes beside `/opt/steward/steward.py`; `patch.py` adds `steward-ctl inbox` and
  `inbox-answer`, and makes a chat tap and an inbox answer take turns.
- `/etc/steward/inbox.json` pins the phone that may approve. Without it, inbox answers are refused.
  Unpairing or changing the phone means updating this file (a root request); until then the
  steward still trusts the old phone, though an honest sync will not carry its answer.
- `build_request.sh inbox.json > install.sh`, then `sudo steward-ctl ask install.sh '...'`.

## Turning it on

1. The install request is approved, and a `ferry` with `head confirm` is installed where the
   sync runs, and on every machine that shows cards (so a closed one disappears).
2. Run `python scripts/steward_sync.py --workspace <ferryman repo> --loop 30` as a hidden task.
3. File a harmless request (`echo hello`) and approve it in Ferryman; file another and tap it
   in the old chat, and see the Ferryman card go away.
4. Only then, and only if wanted, turn the old chat's buttons off. Nothing here does that.

Tests: `python deploy/steward/test_inbox.py`, `python scripts/steward_sync_test.py`.
