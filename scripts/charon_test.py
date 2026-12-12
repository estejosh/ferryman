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
charon.NOTES = charon.STATE / "notes.json"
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
    if args[:3] == ("channel", "head", "decide"):
        qid = args[args.index("--id") + 1]
        if qid in REFUSE:
            return False, "charon cannot answer for josh: no improve delegation"
        (charon.COMMS / ch / "questions" / f"{qid}.answer.json").write_text("{}")
        decided.append((ch, qid))
    if args[:2] == ("channel", "submit"):
        (charon.COMMS / (ch or CH) / "tasks" / args[2] / "result.charon.001.json").write_text("{}")
    return True, "ok"


ANSWERS = {}
REFUSE = set()
decided = []
real_ferry = charon.ferry
charon.ferry = fake_ferry
notes_sent = []
charon.notify = lambda text, *a, **k: notes_sent.append(text)
CAP = {}
charon.capacity = lambda: CAP                     # no ferry binary: engine capacity is stubbed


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
out = charon.act({"id": "r1", "project": CH, "verdict": "route", "to": "Crane", "note": "grouchly work"}, d, [])
assert "routed to Crane (r1-r, #1)" in out, out
result = next(c for c in calls if c[:2] == ("channel", "submit"))
assert "number 1 in its line" in result[result.index("--result") + 1]
assert charon.ended(CH, "r1") and not any(i[2] == "r1" for i in charon.waiting())
assert not any(i[2] == "r1-r" for i in charon.waiting()), "a routed order is not a request again"

def routed(out):
    return "routed to Ichabod" in out or "routed to Crane" in out


# A route to Cerberus (no queue) is never a dead end: a routine deploy goes to Ichabod instead.
request("r6", "ask: [hone] deploy via Cerberus")
d6 = {"kind": "ask", "order": "ask: [hone] deploy via Cerberus", "code": False}
out = charon.act({"id": "r6", "project": CH, "verdict": "route", "to": "Cerberus", "note": "vps"}, d6, [])
assert routed(out) and charon.ended(CH, "r6"), out

# Reject ends it with the reason and the fix.
request("r3", "ask: [x] a b c")
out = charon.act({"id": "r3", "project": CH, "verdict": "reject", "note": "too vague", "fix": "say what"}, d, [])
assert out.endswith("rejected") and charon.ended(CH, "r3")

# Tap: one question for Josh; his approve routes it, with no one typing.
request("r4", "ask: [hone] flash tester Heltec")
out = charon.act({"id": "r4", "project": CH, "verdict": "tap", "to": "Crane", "note": "hardware"}, d, [])
assert "one tap" in out and charon.ended(CH, "r4")
assert charon.check_taps() == []                       # pending: nothing happens
ANSWERS["tap-r4"] = "approve"
assert "routed to Crane" in charon.check_taps()[0]
assert charon.taps() == {}

# Replay of the four Hone items of 4 Dec as they were filed. Their recorded rejects said "Cerberus only",
# "Ash's job only" or "superseded": a routine request is routed to Ichabod instead, the superseded one closes.
HONE = {
    "h1": ("ask: [hone] for Cerberus only: deploy outsider installer, join page and package to honemesh.net",
           "Deploy to honemesh.net is Cerberus/ferryvps steward work, not Crane or Ichabod's; outside Crane and Ichabod's charter."),
    "h2": ("ask: [hone] merge ash/outsider-join-fix-1204 into hone main",
           "Merging into hone main is Ash's job only ('Only Ash commits to main')."),
    "h3": ("ask: [hone] Cerberus: deploy hone main e4e28b7c to honemesh.net node and site (Josh q9, q10)",
           "Deploy to honemesh.net node/site is Cerberus/ferryvps steward work; outside Crane and Ichabod's charter."),
    "h4": ("ask: [hone] route site deploy to Cerberus (hone main e4e28b7c)",
           "Superseded: h3 already addresses Cerberus directly for this exact deploy."),
}
for tid, (text, note) in HONE.items():
    request(tid, text)
    hd = {"kind": "ask", "order": text, "code": False}
    out = charon.act({"id": tid, "project": CH, "verdict": "reject", "note": note, "fix": "file it to Cerberus"}, hd, [])
    if tid == "h4":
        assert out.endswith("rejected") and charon.ended(CH, tid), out
    else:
        assert routed(out) and charon.ended(CH, tid), out
# The same four with the model giving no decision: none is left; each is routed or put to Josh.
for tid, (text, note) in HONE.items():
    request("l" + tid, text)
    out = charon.act({"id": "l" + tid, "project": CH, "verdict": "leave", "note": "unsure"},
                     {"kind": "ask", "order": text, "code": False}, [])
    assert "left" not in out and (routed(out) or "one tap" in out), out

# A hand-in Charon cannot decide goes to Josh as one tap and a notice, is kept in left.json, is re-raised
# once it is 30 minutes old, and leaves the list when the item is handed in or closed.
request("rv1", "docs: fix a link")
out =charon.act({"id": "rv1", "project": CH, "verdict": "leave", "note": "unsure"},
                 {"kind": "review", "order": "docs: fix a link", "code": False}, [])
assert "put to Josh" in out and f"{CH}/rv1" in charon.left_items(), out
left = charon.left_items()
left[f"{CH}/rv1"]["at"] = (charon.now() - charon.dt.timedelta(minutes=31)).isoformat()
(charon.STATE / "left.json").write_text(json.dumps(left))
before = len(notes_sent)
assert charon.reraise() == ["rv1: re-raised to Josh"] and len(notes_sent) == before + 1
(TASKS / "rv1" / "review.001.json").write_text("{}")
charon.reraise()
assert f"{CH}/rv1" not in charon.left_items(), "a handed-in item leaves the list"

# Deadlines: the clock starts at the watchdog's first run, then lead, general, and the model-free end.
request("r2", "ask: [hone] write the board summary")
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

# 9 Dec: a project's own request with no ask:/vps: prefix is still a request; a worker's order is not.
def aged(tid):
    old_t = charon.now().timestamp() - 3600
    for n in os.listdir(TASKS / tid):
        os.utime(TASKS / tid / n, (old_t, old_t))


request("p1", "prism-setup-1209: seat new project prism")
o = json.loads((TASKS / "p1" / "order.json").read_text()); o["issued_by"] = "claude-ai-josh"
(TASKS / "p1" / "order.json").write_text(json.dumps(o)); aged("p1")
request("w1", "Improvement 1 of 2 for ferryman")
o = json.loads((TASKS / "w1" / "order.json").read_text()); o["issued_by"] = "ichabod-grouchly-swarm"
(TASKS / "w1" / "order.json").write_text(json.dumps(o)); aged("w1")
ids = [i[2] for i in charon.waiting()]
assert "p1" in ids and "w1" not in ids, ids

# A routed order not done after ROUTED_MIN alarms Josh once a day, saying it was dropped.
request("s1-r", "routed work", created="2026-12-01T00:00:00Z", files=["release.ichabod-beastly-swarm.json"])
notes_sent.clear()
assert charon.stuck_routed() and any("s1-r" in n and "dropped" in n for n in notes_sent), notes_sent
notes_sent.clear()
assert not charon.stuck_routed() and not notes_sent, "only once a day"

# 10 Dec (Snifrig): a hand-in sent back and handed in again is waiting for review, not hidden by
# the old review; one reviewed with nothing new stays out.
request("v2", "Leak monitor: pool tag to driver", files=["result.ichabod-beastly-swarm.001.json", "review.001.json",
                                                         "result.ichabod-beastly-swarm.002.json"])
request("v1", "Bench: two more loads", files=["result.ichabod-beastly-swarm.001.json", "review.001.json"])
aged("v2"); aged("v1")
ids = [(i[0], i[2]) for i in charon.waiting()]
assert ("review", "v2") in ids and not any(t == "v1" for _, t in ids), ids
assert charon.josh_mark(CH, "v2") == "josh:2"

# A routed order nobody holds after ROUTED_MIN alarms Josh with the cause: no engine until when.
CAP.clear(); CAP["ichabod-beastly-swarm"] = (False, "2026-12-14 00:00 UTC")
request("q1-r", "routed work", created=(charon.now() - charon.dt.timedelta(minutes=40)).isoformat()[:19] + "Z")
o = json.loads((TASKS / "q1-r" / "order.json").read_text()); o["assigned_to"] = "ichabod-beastly-swarm"
(TASKS / "q1-r" / "order.json").write_text(json.dumps(o))
request("q2-r", "young routed work", created=(charon.now() - charon.dt.timedelta(minutes=5)).isoformat()[:19] + "Z")
request("q3-r", "held routed work", created="2026-12-01T00:00:00Z", files=["claim.ichabod-beastly-swarm.json"])
notes_sent.clear()
assert charon.stuck_routed() and len(notes_sent) == 1, notes_sent
assert "q1-r" in notes_sent[0] and "until 2026-12-14" in notes_sent[0], notes_sent
assert "q2-r" not in notes_sent[0] and "q3-r" not in notes_sent[0], notes_sent
# The answer a requester reads says when the line cannot move.
assert "No engine of ichabod-beastly-swarm" in charon.line_note("ichabod-beastly-swarm", CAP)
assert charon.line_note("ichabod-grouchly-swarm", {"ichabod-grouchly-swarm": (True, None)}) == ""
# The watchdog number per project.
u = charon.unanswered()
assert u["ferryman"]["routed"] >= 1, u

# 11 Dec (Josh: "I don't want to personally approve or deny every request"): a routine ask to Josh
# that waited ASK_MIN is decided by the lead; tier 2/3, young, non-ask and refused ones are not.
QD = charon.COMMS / "shelf-stable-ferryman" / "questions"
QD.mkdir(parents=True)
old_t = (charon.now() - charon.dt.timedelta(minutes=30)).isoformat()


def ask(qid, text, kind="ask", at=old_t):
    (QD / f"{qid}.json").write_text(json.dumps({"id": qid, "kind": kind, "text": text, "asked_at": at,
                                                "options": ["approve", "reject", "send back"]}))


ask("a1", "Where is the MEGA S4 access key for backups from Beastly?\nRecommendation: tell agents the env var name.")
ask("a2", "Top up DeepSeek: spend $20 on the paid key")
ask("a3", "Where is the thing?", at=charon.now().isoformat())
ask("a4", "Change the engine policy", kind="policy-change")
ask("a5", "Which bucket for the art backup?")
REFUSE.add("a5")
notes_sent.clear()
out = charon.decide_asks()
assert decided == [("shelf-stable-ferryman", "a1")], decided
assert out == ["a1: decided for Josh (approve, routine)"], out
assert any("decided for you" in n and "MEGA S4" in n for n in notes_sent), notes_sent
assert any("shelf-stable" in n and "every project" in n for n in notes_sent), "a refused one tells Josh the one tap"
assert ("channel", "head", "answers", "charon", "--agent", "charon") in calls, "and files the card"
assert charon.josh_only("Top up DeepSeek: spend $20") and not charon.josh_only("Where is the key?")
decided.clear(); charon.decide_asks()
assert decided == [], "a refused ask is retried hourly, not every run"

# The real ferry() puts --agent before head's subcommand, where the CLI takes it.
seen = []
charon.subprocess.run = lambda cmd, **k: seen.append(cmd) or type("P", (), {"returncode": 0, "stdout": "", "stderr": ""})()
real_ferry("channel", "head", "decide", "--id", "q1", "--answer", "approve", "--agent", "charon", ch="nope-ferryman")
assert seen[-1][1:] == ["channel", "head", "--agent", "charon", "decide", "--id", "q1", "--answer", "approve"], seen[-1]

# Shared access (Josh, 11 Dec): decided from the policy with no model, logged, granted by Ichabod.
pol = {"never": ["*PASS", "*SIGNING*"], "shared": ["GEMINI_API_KEY"], "owned": {"hone": ["AGENTMAIL_HONEHELP"]},
       "ferryvps": {"hone": "ferryvps-hone"}}
dec = lambda k, w, p: charon.access_decide(k, w, p, pol)[0]
assert dec("secret", "GEMINI_API_KEY", "quantly") == "grant"
assert dec("secret", "AGENTMAIL_HONEHELP", "hone") == "grant"
assert dec("secret", "AGENTMAIL_HONEHELP", "quantly") == "tap", "another project's key is one tap"
assert dec("secret", "DEEPSEEK_API_KEY_PAID", "hone") == "tap", "unlisted (paid) is one tap"
assert dec("secret", "HONE_KEYS_RAR_PASS", "hone") == "refuse", "passphrases never"
assert dec("ferryvps", "hone", "hone") == "grant"
assert dec("ferryvps", "root", "hone") == "refuse" and dec("ferryvps", "birderlands", "hone") == "refuse"
assert dec("ferryvps", "quantly", "quantly") == "tap", "no deploy user yet: the steward makes one"
CHH = "hone-ferryman"
TH = charon.COMMS / CHH / "tasks"
def areq(tid, text, by="hone-agent"):
    (TH / tid).mkdir(parents=True, exist_ok=True)
    (TH / tid / "order.json").write_text(json.dumps({"id": tid, "issued_by": by, "created_at": "2026-12-11T13:00:00Z",
                                                      "payload": {"task": text}}))
areq("x1", "access: secret AGENTMAIL_HONEHELP\nfor the help inbox")
areq("x2", "access: secret DEEPSEEK_API_KEY_PAID")
areq("x3", "access: ferryvps root")
areq("x4", "access: secret GEMINI_API_KEY", by="evil; rm -rf /")
assert not any(i[0] == "access" for i in charon.waiting()), "access requests never reach the model"
calls.clear()
out = charon.access_pass()
assert any(l.startswith("x1: access grant") for l in out), out
assert any(l.startswith("x2: access tap") for l in out) and any(l.startswith("x3: access refuse") for l in out), out
assert any(l.startswith("x4: access refuse") for l in out), "an agent name that is not a name is refused"
seal = next(c for c in calls if c[:2] == ("channel", "order") and c[c.index("--id") + 1] == "x1-r")
assert "ichabod-beastly-swarm" in seal
log = [json.loads(l) for l in charon.ACCESS_LOG.read_text().splitlines()]
assert {r["order"]: r["verdict"] for r in log} == {"x1": "grant", "x2": "tap", "x3": "refuse", "x4": "refuse"}
assert any("AGENTMAIL_HONEHELP" in r["request"] for r in log) and all("value" not in r for r in log)
assert charon.access_pass() == [], "each request is decided once"

# Josh, 11 Dec: SAM's work runs on SAM's own AI, never on Josh's engines.
request("s1", "ask: [sam] redeploy the dashboard assistant")
calls.clear()
out = charon.route(CH, "s1", "Ichabod", "ask: [sam] redeploy the dashboard assistant", "deploy")
assert "routed to SAM (s1-r" in out, out
order = next(c for c in calls if c[:2] == ("channel", "order"))
assert order[order.index("--to") + 1] == "sam-own-ai"
said = next(c for c in calls if c[:2] == ("channel", "submit"))
assert "SAM's own AI account" in said[said.index("--result") + 1]

# Josh, 11 Dec: cards in plain words; a repeat request is answered from the first, never queued twice.
assert charon.plain("ask: [sam] run add_pb_ids.py on beastly (o-claude-ai-josh-1797020022925)") == "Run add_pb_ids.py on beastly"
assert "refused-vps" not in charon.scrub("Charon could not decide refused-vps-hone-heard-readonly-1125 now")
def creq(tid, text, created, by="claude-ai-josh"):
    (TASKS / tid).mkdir(parents=True, exist_ok=True)
    (TASKS / tid / "order.json").write_text(json.dumps({"id": tid, "issued_by": by, "created_at": created,
                                                         "payload": {"task": text}}))
creq("d1", "ask: [sam] deploy the dashboard assistant upgrade to the server", "2026-12-11T10:00:00Z")
creq("d1-r", "deploy", "2026-12-11T10:01:00Z", by="charon")
(TASKS / "d1-r" / "result.ichabod-beastly-swarm.001.json").write_text(json.dumps({"payload": {"text": "Deployed, smoke test passed."}}))
(TASKS / "d1-r" / "review.001.json").write_text(json.dumps({"accepted": True}))
creq("d2", "ask: [sam] deploy the dashboard assistant upgrade to the server", "2026-12-11T12:00:00Z")
calls.clear()
out = charon.route(CH, "d2", "Ichabod", "deploy", "note")
assert out.endswith("answered from d1"), out
said = next(c for c in calls if c[:2] == ("channel", "submit"))
assert "Deployed, smoke test passed." in said[said.index("--result") + 1]
assert not any(c[:2] == ("channel", "order") for c in calls), "a done repeat is never queued again"
(TASKS / "d1-r" / "review.001.json").unlink()
creq("d3", "ask: [sam] deploy the dashboard assistant upgrade to the server", "2026-12-11T13:00:00Z")
assert charon.route(CH, "d3", "Ichabod", "deploy", "note").endswith("same as d1")
creq("d4", "ask: [hone] something else entirely different here", "2026-12-11T14:00:00Z")
assert "routed to Ichabod" in charon.route(CH, "d4", "Ichabod", "x", "note")
# A routed order accepted: the chat that asked is told, in the channel.
calls.clear()
(TASKS / "d1-r" / "review.001.json").write_text(json.dumps({"accepted": True}))
charon.tell_requester(CH, "d1-r")
msg = next(c for c in calls if c[:2] == ("channel", "send"))
assert "claude-ai-josh" in msg and "smoke test passed" in msg[msg.index("--body") + 1]
# Charon calling something routine routes it; Josh is not asked.
creq("jr1", "read the hone logs on ferryvps", "2026-12-11T15:00:00Z", by="hone-agent")
notes_sent.clear()
assert "routed to" in charon.ask_josh(CH, "jr1", "it IS routine for Ichabod, read-only")
assert not notes_sent
# Josh's answer on a could-not-decide card is carried out, not re-raised forever.
creq("jr2", "check the backups on ferryvps", "2026-12-11T15:00:00Z", by="hone-agent")
charon.ask_josh(CH, "jr2", "unsure who should")
ANSWERS["left-jr2"] = "approve"
assert any("jr2" in l and "routed" in l for l in charon.reraise())
assert "ferryman-ferryman/jr2" not in charon.left_items()

# 12 Dec: ferryvps work carries the way in, so "ssh ferryvps refused" is never read as the server being down.
how = charon.vps_howto("hone-ferryman", "host the 4th voter node on ferryvps")
assert "ssh ferryvps-hone" in how and "steward-ctl ask" in how and "never means the server is down" in how, how
assert "ferryvps-ops" in charon.vps_howto("quantly-ferryman", "deploy on ferryvps"), "no deploy user: steward login"
assert charon.vps_howto("hone-ferryman", "build the radio firmware") == ""
tasks_seen = []
def peek_ferry(*args, ch=None):
    if args[:2] == ("channel", "order") and "--task-file" in args:
        tasks_seen.append(Path(args[args.index("--task-file") + 1]).read_text())
    return fake_ferry(*args, ch=ch)
charon.ferry = peek_ferry
areq("v1", "ask: [hone] host 4th Hone voter node on ferryvps", by="hone-chat")
assert "routed to Ichabod" in charon.route(CHH, "v1", "Ichabod", "ask: [hone] host 4th Hone voter node on ferryvps", "vps work")
assert "ssh ferryvps-hone" in tasks_seen[-1], tasks_seen[-1]
calls.clear()
dv = {"kind": "review", "order": "host the voter node on ferryvps", "code": False}
charon.act({"id": "v1-r", "project": CHH, "verdict": "send_back", "note": "ferryvps refused ssh; nothing done"}, dv, [])
rv = next(c for c in calls if c[:2] == ("channel", "review"))
assert "ssh ferryvps-hone" in rv[rv.index("--notes") + 1], "a send-back on ferryvps carries the way in"
charon.ferry = fake_ferry

tmp.cleanup()
print("charon_test: ok")
