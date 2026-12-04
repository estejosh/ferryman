#!/usr/bin/env python3
"""Self-check for charon.py's request endings and deadlines. No network, no model, no ferry binary:
`ferry` and `decide` are replaced. Run: python3 scripts/charon_test.py (Linux; charon uses fcntl)."""
import json
import os
import sys
import tempfile
from pathlib import Path

tmp = tempfile.TemporaryDirectory()
os.environ["FERRY_ROOT"] = tmp.name
os.environ["HOME"] = tmp.name
sys.path.insert(0, str(Path(__file__).parent))
import charon  # noqa: E402

charon.STATE = Path(tmp.name) / "state"
charon.LEDGER = charon.STATE / "ledger.jsonl"
CH = "ferryman-ferryman"
TASKS = charon.COMMS / CH / "tasks"
calls = []


def fake_ferry(*args, ch=None):
    calls.append(args)
    if args[:3] == ("channel", "head", "tap") and "--text-file" not in args:
        return True, ANSWERS.get(args[4], "pending")
    if args[:2] == ("channel", "order"):
        new = args[args.index("--id") + 1]
        to = args[args.index("--to") + 1]
        (TASKS / new).mkdir(parents=True, exist_ok=True)
        (TASKS / new / "order.json").write_text(json.dumps(
            {"id": new, "assigned_to": to, "created_at": "2026-12-04T16:00:00.123456789Z", "payload": {"task": "ask: routed copy"}}))
    if args[:2] == ("channel", "submit"):
        (TASKS / args[2] / "result.charon.001.json").write_text("{}")
    return True, "ok"


ANSWERS = {}
charon.ferry = fake_ferry
charon.notify = lambda *a, **k: None


def request(tid, text, created="2026-12-04T13:00:00Z", files=()):
    (TASKS / tid).mkdir(parents=True, exist_ok=True)
    (TASKS / tid / "order.json").write_text(json.dumps(
        {"id": tid, "created_at": created, "payload": {"task": text}}))
    for f in files:
        (TASKS / tid / f).write_text("{}")


# A released claim is not work in hand; an unreleased one is.
assert not charon.held(["claim.a.json", "release.a.json"])
assert charon.held(["claim.a.json", "release.b.json"])

# Route: a new order to Crane's queue, the request closed with its place in line.
request("r1", "ask: [hone] build the thing", files=["claim.ichabod-beastly-swarm.json", "release.ichabod-beastly-swarm.json"])
assert [i[2] for i in charon.waiting()] == ["r1"], "a released claim must not hide a request"
d = {"kind": "ask", "order": "ask: [hone] build the thing", "code": False}
out = charon.act({"id": "r1", "project": CH, "verdict": "route", "to": "Crane", "note": "grouchly work"}, d, [], [])
assert "routed to Crane (r1-r, #1)" in out, out
result = next(c for c in calls if c[:2] == ("channel", "submit"))
assert "number 1 in its line" in result[result.index("--result") + 1]
assert charon.ended(CH, "r1") and not any(i[2] == "r1" for i in charon.waiting())
assert not any(i[2] == "r1-r" for i in charon.waiting()), "a routed order is not a request again"

# A route to an agent with no queue is refused and left for the deadline, never "left" quietly.
request("r2", "ask: [hone] deploy via Cerberus")
out = charon.act({"id": "r2", "project": CH, "verdict": "route", "to": "Cerberus", "note": "vps"}, d, [], [])
assert "no queue" in out and not charon.ended(CH, "r2")

# Reject ends it with the reason and the fix.
request("r3", "ask: [x] a b c")
out = charon.act({"id": "r3", "project": CH, "verdict": "reject", "note": "too vague", "fix": "say what"}, d, [], [])
assert out.endswith("rejected") and charon.ended(CH, "r3")

# Tap: one question for Josh; his approve routes it, with no one typing.
request("r4", "ask: [hone] flash tester Heltec")
out = charon.act({"id": "r4", "project": CH, "verdict": "tap", "to": "Crane", "note": "hardware"}, d, [], [])
assert "one tap" in out and charon.ended(CH, "r4")
assert charon.check_taps() == []                       # pending: nothing happens
ANSWERS["tap-r4"] = "approve"
assert "routed to Crane" in charon.check_taps()[0]
assert charon.taps() == {}

# Deadlines: the clock starts at the watchdog's first run, then lead, general, and the model-free end.
judged = []
charon.judge = lambda items, *a, **k: judged.append((k.get("reason") or a[4], [i[2] for i in items])) or {"done": []}
start = charon.now()
(charon.STATE / "deadlines.json").write_text(json.dumps({"_start": (start - charon.dt.timedelta(minutes=16)).isoformat()}))
charon.deadlines()
assert judged == [("deadline:lead", ["r2"])], judged
steps = json.loads((charon.STATE / "deadlines.json").read_text())
steps["_start"] = (start - charon.dt.timedelta(minutes=46)).isoformat()
(charon.STATE / "deadlines.json").write_text(json.dumps(steps))
charon.deadlines()
assert charon.ended(CH, "r2"), "step 3 must end it without a model"
assert any(c[:2] == ("channel", "order") and "r2-r" in c and "ichabod-beastly-swarm" in c for c in calls), "head work to Ichabod"

tmp.cleanup()
print("charon_test: ok")
