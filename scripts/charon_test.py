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
charon.DECISIONS = charon.STATE / "decisions.jsonl"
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
        (TASKS / args[2] / "result.charon.001.json").write_text("{}")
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

tmp.cleanup()
# 12 Dec: a request is routed at most twice, the second time to the other agent; a third route is one
# question for Josh. Tier 2 or 3 work is never routed to an agent before he approves it.
request("b1-r", "ask: [natv] pick the move date")
o = json.loads((TASKS / "b1-r" / "order.json").read_text()); o["assigned_to"] = "ichabod-beastly-swarm"
(TASKS / "b1-r" / "order.json").write_text(json.dumps(o))
out = charon.route(CH, "b1-r", "Ichabod", "ask: [natv] pick the move date", "sent back")
assert "routed to Crane (b1-r-r" in out, "the second route goes to the other agent: " + out
request("b2-r-r", "ask: [natv] pick the move date")
out = charon.route(CH, "b2-r-r", "Ichabod", "ask: [natv] pick the move date", "sent back again")
assert "one tap" in out and not any(c[:2] == ("channel", "order") and "b2-r-r-r" in c for c in calls), out
request("b3", "ask: [hone] spend $40 on a domain")
out = charon.route(CH, "b3", "Crane", "ask: [hone] spend $40 on a domain", "model said route")
assert "one tap" in out, "tier 2 work is asked, not routed: " + out
request("b4", "ask: [hone] spend $40 on a domain")
out = charon.route(CH, "b4", "Crane", "ask: [hone] spend $40 on a domain", "Josh approved this already.")
assert "one tap" in out, "words in a note never stand in for Josh's press: " + out
ANSWERS["tap-b3"] = "approve"
lines_ = charon.check_taps()
assert any("routed to Ichabod (b3-r" in line for line in lines_), lines_

# Josh's answers are kept, so the next ask like one he refused is judged against it.
assert [r["answer"] for r in charon.decisions() if r["id"] == "b3"] == ["approve"], charon.decisions()


def said(tid):
    sub = [c for c in calls if c[:3] == ("channel", "submit", tid)]
    return sub[-1][sub[-1].index("--result") + 1] if sub else ""


for t_, ans in (("e1", "reject"), ("e2", "send back"), ("e3", "unknown")):
    request(t_, f"ask: [hone] post the launch thread publicly ({t_})")
    charon.tap(CH, t_, "Crane", f"ask: [hone] post the launch thread publicly ({t_})", "public post", "")
    ANSWERS[f"tap-{t_}"] = ans
lines_ = charon.check_taps()
assert "Josh said no" in said("e1") and "file it again" not in said("e1").split(".")[0], said("e1")
assert "What changed:" in said("e2") and "sent back by Josh" in " ".join(lines_), lines_
assert "tap-e3" in charon.taps() and not said("e3"), "a lost question is asked again, never dropped"
assert {r["id"]: r["answer"] for r in charon.decisions() if r["id"] in ("e1", "e2", "e3")} == \
    {"e1": "reject", "e2": "send back"}
del ANSWERS["tap-e3"]
assert charon.note_why("e1", "No public posts until the site is done.")
assert not charon.note_why("nope", "x")
assert next(r for r in charon.decisions() if r["id"] == "e1")["why"].startswith("No public posts")

# 12 Dec (Josh: a third button, "don't understand request"): it decides nothing and asks for the
# request in plain words; a typed answer is his instruction, not a no. Both are kept on record.
for t_, ans in (("e4", "don't understand"), ("e5", "only after the site is live")):
    request(t_, f"ask: [hone] post the launch thread publicly ({t_})")
    charon.tap(CH, t_, "Crane", f"ask: [hone] post the launch thread publicly ({t_})", "public post", "")
    ANSWERS[f"tap-{t_}"] = ans
lines_ = charon.check_taps()
assert "did not understand" in said("e4") and "plain words" in said("e4") and "said no" not in said("e4"), said("e4")
assert "not understood by Josh" in " ".join(lines_), lines_
assert "only after the site is live" in said("e5") and "Nothing is approved" in said("e5"), said("e5")
assert "said no" not in said("e5") and "rejected" not in " ".join(lines_), lines_
rows = {r["id"]: r for r in charon.decisions() if r["id"] in ("e4", "e5")}
assert rows["e4"]["answer"] == "don't understand" and "why" not in rows["e4"], rows
assert rows["e5"]["why"] == "only after the site is live", rows
request("p0", "ask: [hone] post the launch thread publicly once more")
out = charon.act({"id": "p0", "project": CH, "verdict": "push_back", "based_on": ["e4"], "note": "he was unsure"},
                 {"kind": "ask", "order": "", "code": False}, [])
assert "one tap" in out, "a 'don't understand' is never grounds for a push back: " + out

# A push back spares Josh a no he already gave: only with his past answers on record, never when the
# request says what changed, and never with nothing to go on.
dp = {"kind": "ask", "order": "", "code": False}
request("p1", "ask: [hone] post the launch thread publicly again")
out = charon.act({"id": "p1", "project": CH, "verdict": "push_back", "based_on": ["e1"],
                  "note": "He refused a public launch post until the site is done."}, dp, [])
assert out.endswith("pushed back without asking Josh") and "tap-p1" not in charon.taps(), out
assert "No public posts until" in said("p1") and "What changed:" in said("p1"), said("p1")
request("p2", "ask: [hone] post the launch thread publicly. What changed: the site is live.")
out = charon.act({"id": "p2", "project": CH, "verdict": "push_back", "based_on": ["e1"], "note": "same as before"}, dp, [])
assert "one tap" in out, out
request("p3", "ask: [hone] buy a second domain")
out = charon.act({"id": "p3", "project": CH, "verdict": "push_back", "based_on": ["made-up"], "note": "guess"}, dp, [])
assert "one tap" in out, "no record to stand on: Josh is asked: " + out

# A deadline that runs out on work only Josh may decide asks him; it is not routed for a worker to refuse.
request("d1", "ask: [natv] publish the trailer")
charon.STATE.mkdir(parents=True, exist_ok=True)
(charon.STATE / "deadlines.json").write_text(json.dumps(
    {"_start": (charon.now() - charon.dt.timedelta(minutes=46)).isoformat()}))
charon.deadlines()
assert "tap-d1" in charon.taps() and not any(c[:2] == ("channel", "order") and "d1-r" in c for c in calls)

# Old bounce chains: the newest open copy stays, older open copies close, and Josh is asked once when it is his.
for t_ in ("c1", "c1-r", "c1-r-r", "c1-r-r-r"):
    request(t_, "ask: [natv] choose a reviewer who is not the author: the account owner decides")
(TASKS / "c1" / "result.charon.001.json").write_text("{}")
plan = charon.chains()
c1 = next(p_ for p_ in plan if p_["request"] == "c1")
assert c1["keep"] == "c1-r-r-r" and c1["close"] == ["c1-r", "c1-r-r"] and c1["ask_josh"], c1
assert not (TASKS / "c1-r" / "result.charon.001.json").exists(), "the plan alone changes nothing"
charon.chains(apply=True)
assert charon.ended(CH, "c1-r") and charon.ended(CH, "c1-r-r") and "tap-c1-r-r-r" in charon.taps()
assert not any(p_["request"] == "c1" and p_["close"] for p_ in charon.chains()), "a second run has nothing to do"

# The daily health line: read from disk with no model, sent once a day after 8 in the morning.
HC = "quiet-ferryman"
for n_ in range(7):
    (charon.COMMS / HC / "tasks" / f"q{n_}").mkdir(parents=True, exist_ok=True)
    (charon.COMMS / HC / "tasks" / f"q{n_}" / "result.w.001.json").write_text("{}")
(charon.COMMS / HC / "tasks" / "q0" / "review.josh.001.json").write_text("{}")
facts = charon.health()
assert facts["over_review_limit"].get("quiet") == (6, 5) and "quiet" in facts["no_live_lead"], facts
assert "at their review limit" in facts["line"] and "quiet (6 waiting, limit 5)" in facts["line"], facts["line"]
# The limit is the project's own, the one its workers hold new work at.
(charon.COMMS / HC / "ENGINE_POLICY").write_text(json.dumps({"policy": {"max_waiting": 8}}))
assert "quiet" not in charon.health()["over_review_limit"], "6 waiting is under a limit of 8"
(charon.COMMS / HC / "ENGINE_POLICY").write_text(json.dumps({"policy": {"max_waiting": 6}}))
assert charon.health()["over_review_limit"]["quiet"] == (6, 6), "at the limit, the worker already holds"
(charon.COMMS / HC / "ENGINE_POLICY").unlink()
# Charon's copies of Rust limits must say what the Rust says.
RS = Path(__file__).resolve().parent.parent / "crates" / "ferryman-channel" / "src"
assert f"HOLDING_GOES_QUIET_AFTER_MINUTES: i64 = {charon.LEAD_QUIET_MIN};" in (RS / "marvin.rs").read_text()
assert f"DEFAULT_MAX_WAITING: usize = {charon.REVIEW_CAP};" in (RS / "policy.rs").read_text()
real_now = charon.now
tomorrow = real_now() + charon.dt.timedelta(days=1)       # the watchdog above already sent today's
charon.now = lambda: tomorrow.replace(hour=9)
assert charon.daily_health() == [], "not before 8 in the morning"
charon.now = lambda: tomorrow.replace(hour=15)
sent = len(notes_sent)
assert charon.daily_health()[0].startswith("Ferryman health:")
assert charon.daily_health() == [] and len(notes_sent) == sent + 1, "once a day"
charon.now = real_now

# 12 Dec (Josh: "i need this functioning"): the health line counts how often the fleet needed him
# (questions and hand-ins in the last day, notices left out) and says how that moves day to day.
NC = "needy-ferryman"
(charon.COMMS / NC / "questions").mkdir(parents=True)
recent, stale = charon.now().isoformat(), (charon.now() - charon.dt.timedelta(days=3)).isoformat()
for qid, kind, at in (("n1", "ask", recent), ("n2", "engine-policy", recent), ("n3", "merge", recent),
                      ("n4", "ask", stale)):
    (charon.COMMS / NC / "questions" / f"{qid}.json").write_text(json.dumps({"kind": kind, "asked_at": at}))
(charon.COMMS / NC / "tasks" / "h1").mkdir(parents=True)
(charon.COMMS / NC / "tasks" / "h1" / "result.w.001.json").write_text(json.dumps({"submitted_at": recent}))
(charon.COMMS / NC / "tasks" / "h1" / "result.w.000.json").write_text(json.dumps({"submitted_at": stale}))
need = charon.needed_josh(charon.now() + charon.dt.timedelta(seconds=1))
assert need == {"asked": 2, "handed_in": 1, "total": 3}, need
(charon.STATE / "needed.json").write_text(json.dumps({"2000-01-01": 9, "2000-01-02": 5}))
line = charon.needed_trend(charon.now(), need)
assert line.startswith("The fleet needed you 3 times in the last day (2 questions, 1 hand-ins"), line
assert "against 5 the day before and a 2-day average of 7" in line, line
assert "needed_josh" in charon.health()

# The one-pass triage writes each project's list and closable ids, and closes nothing until --close.
ran = []


def fake_triage(cmd, **k):
    ran.append(cmd)
    items = [{"id": "old1", "bucket": "old"}, {"id": "rev1", "bucket": "review"},
             {"id": "copy1", "bucket": "superseded"}]
    return type("P", (), {"returncode": 0, "stdout": json.dumps(items) if "--json" in cmd else "2 closed",
                          "stderr": ""})()


saved_run, charon.subprocess.run = charon.subprocess.run, fake_triage
summary = charon.triage()
assert all("--close" not in c for c in ran), "reading closes nothing"
row = next(r for r in summary if r["project"] == "needy")
assert row["open"] == 3 and row["old"] == 1 and row["review"] == 1, row
assert (charon.STATE / "triage" / "needy.ids").read_text() == "old1\ncopy1\n"
ran.clear()
charon.triage(apply=True)
assert any("--close" in c and c[c.index("--close") + 1].endswith("needy.ids") for c in ran), ran
charon.subprocess.run = saved_run

print("charon_test: ok")
