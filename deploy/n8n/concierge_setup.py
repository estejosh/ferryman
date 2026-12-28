#!/usr/bin/env python3
"""Put the concierge's mail and calendar into n8n on grouchly, up to Josh's Google sign-in. Safe to run
again: it never replaces the Google login once there is one, nor the shared key.

    python3 deploy/n8n/concierge_setup.py

Makes: the key the concierge and n8n share (channel secret CONCIERGE_MAIL_HOOK and an n8n header login;
random, never printed), an empty Google login that asks for three permissions only, and the two workflows,
switched off. What is left for Josh is in docs/CONCIERGE.md, "Mail and calendar: what Josh does"."""
import json
import os
import secrets
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = Path(os.environ.get("FERRY_ROOT", "/mnt/nvme-storage/repos/ferry"))
BOX = os.environ.get("CONCIERGE_N8N", "n8n")
SCOPES = " ".join("https://www.googleapis.com/auth/" + s for s in ("gmail.readonly", "gmail.send", "calendar.events.readonly"))
GOOGLE = {"id": "conciergeGoogle1", "name": "Google for the concierge (Josh)", "type": "googleOAuth2Api"}
HOOK = {"id": "conciergeHook001", "name": "Concierge mail hook", "type": "httpHeaderAuth"}


def run(*cmd, text=None, **kw):
    r = subprocess.run(cmd, input=text, capture_output=True, text=True, timeout=180, **kw)
    if r.returncode:
        sys.exit(f"{' '.join(cmd[:5])} failed: {r.stderr.strip()[-400:]}")
    return r.stdout


def load(what, rows):
    """Through a file only this container's user can read, removed at once: n8n imports from files only."""
    run("docker", "exec", "-i", BOX, "sh", "-c",
        f'umask 077; f=$(mktemp) && cat > "$f" && n8n import:{what} --input="$f"; c=$?; rm -f "$f"; exit $c', text=json.dumps(rows))


def there(what):
    r = subprocess.run(["docker", "exec", BOX, "n8n", f"export:{what}", "--all"], capture_output=True, text=True, timeout=180)
    return {x["id"] for x in json.loads(r.stdout[r.stdout.index("["):])} if "[" in r.stdout else set()


def main():
    ferry = os.environ.get("FERRY_BIN", str(Path.home() / ".local/bin/ferry"))
    channel = dict(cwd=ROOT / "repos" / "concierge", env={**os.environ, "FERRYMAN_AS": "concierge"})
    have = there("credentials")
    if HOOK["id"] not in have:
        key = secrets.token_urlsafe(32)
        run(ferry, "channel", "secret", "set", "CONCIERGE_MAIL_HOOK", "--to", "concierge", text=key, **channel)
        load("credentials", [{**HOOK, "data": {"name": "X-Concierge-Key", "value": key}}])
        print("made the shared key")
    if GOOGLE["id"] not in have:
        load("credentials", [{**GOOGLE, "data": {"scope": SCOPES}}])
        print("made the empty Google login")
    flows = there("workflow")
    for name in ("concierge-inbox", "concierge-send-mail"):
        w = json.loads((HERE / f"{name}.json").read_text())
        if w["id"] in flows:
            print(f"kept {w['name']}: already there")
            continue
        load("workflow", [w])
        print(f"added {w['name']} (off)")


if __name__ == "__main__":
    main()
