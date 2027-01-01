#!/usr/bin/env python3
"""Carry ferryvps steward requests into the one approval inbox, and signed answers back.

    python scripts/steward_sync.py --workspace <ferryman repo> [--loop 30]

Runs where `ssh ferryvps-ops` works. It holds no authority: the steward checks the
signature on every answer itself (deploy/steward/inbox.py).
"""
import argparse
import json
import os
import subprocess
import sys
import tempfile
import time

HIDE = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def run(cmd, input=None):
    p = subprocess.run(cmd, input=input, stdin=None if input is not None else subprocess.DEVNULL,
                       capture_output=True, text=True, encoding="utf-8", timeout=120, creationflags=HIDE)
    return p.returncode, p.stdout.strip(), p.stderr.strip()


def steward(host, command, input=None):
    return run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15", host,
                "sudo steward-ctl " + command], input)


def confirm(args, qid, *more):
    code, out, err = run([args.ferry, "channel", "head", "--workspace", args.workspace,
                          "confirm", "--id", qid, *more])
    if code:
        raise RuntimeError(f"{qid}: {err[-300:]}")
    return json.loads(out)


def once(args, steward=steward, confirm=confirm):
    code, out, err = steward(args.host, "inbox")
    if code:
        raise RuntimeError("steward inbox: " + (err or out)[-300:])
    said = []
    for r in json.loads(out):
        qid = r["question"]
        state = confirm(args, qid)
        if r["status"] != "pending":
            # Settled in the old chat (or expired): take it off the other three surfaces.
            if state["asked"] and not state["answer"] and not state["closed"]:
                confirm(args, qid, "--close", f"Settled on the server: {r['status']}.")
                said.append(f"{qid}: closed ({r['status']})")
            continue
        if not state["asked"]:
            with tempfile.TemporaryDirectory() as d:
                path = os.path.join(d, "card.txt")
                with open(path, "w", encoding="utf-8", newline="\n") as f:
                    f.write(r["card"])
                confirm(args, qid, "--text-file", path)
            said.append(f"{qid}: asked")
        elif state["answer"] and state["effect"]:
            code, out, err = steward(args.host, "inbox-answer", json.dumps(state["answer"]))
            said.append(f"{qid}: {out or err}")
    return said


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--workspace", required=True)
    ap.add_argument("--host", default="ferryvps-ops")
    ap.add_argument("--ferry", default="ferry")
    ap.add_argument("--loop", type=int, default=0, help="repeat every N seconds")
    args = ap.parse_args()
    while True:
        try:
            for line in once(args):
                print(line, flush=True)
        except Exception as e:  # a dropped link must not end the loop
            print(f"steward sync: {e}", file=sys.stderr, flush=True)
            if not args.loop:
                return 1
        if not args.loop:
            return 0
        time.sleep(args.loop)


if __name__ == "__main__":
    sys.exit(main())
