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
REAL_DECIDE = charon.decide

charon.STATE = Path(tmp.name) / "state"
charon.LEDGER = charon.STATE / "ledger.jsonl"
charon.NOTES = charon.STATE / "notes.json"
charon.PARKED, charon.DENIED = charon.STATE / "parked.json", charon.STATE / "denied.json"
charon.STATE.mkdir(parents=True, exist_ok=True)
charon.try_machine = lambda: None
charon.DECISIONS = charon.STATE / "decisions.jsonl"
charon.SETTLED = charon.STATE / "settled.jsonl"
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
REAL_CAPACITY = charon.capacity
charon.capacity = lambda: CAP                     # no ferry binary: engine capacity is stubbed
REAL_TITLE = charon.card_title
charon.card_title = lambda ch, qid: "A card in plain words"   # only a card he can read is nagged about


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
request("rs", "ask: [hone] a chat seat's request whose close was refused")
assert any(i[2] == "rs" for i in charon.waiting())
request("rs-r", "the copy an agent has")
assert not any(i[2] == "rs" for i in charon.waiting()), "given to an agent: never asked about again (22 Dec)"
for t_ in ("rs", "rs-r"):
    __import__("shutil").rmtree(charon.COMMS / CH / "tasks" / t_)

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

# 13 Dec (Josh): a hand-in Charon cannot decide reaches Josh only when it is his (releases, money,
# hardware or root, legal or client); anything else goes back to its worker to be made clear.
request("rv0", "docs: fix a link")
calls.clear()
out = charon.act({"id": "rv0", "project": CH, "verdict": "leave", "note": "unsure"},
                 {"kind": "review", "order": "docs: fix a link", "code": False}, [])
rv = next(c for c in calls if c[:2] == ("channel", "review"))
assert "sent back to be made clear" in out and f"{CH}/rv0" not in charon.left_items(), out
assert "--accept" not in rv and "Say plainly" in rv[rv.index("--notes") + 1], rv
# Merging is not his (Josh, 12 Dec): an undecided merge request goes to the agent that merges, checks
# first and never forced; a merge hand-in goes back to its worker, not to Josh.
assert not charon.josh_only("merge the reviewed branch into main")
sent_tasks = []
def peek(*args, ch=None):
    if args[:2] == ("channel", "order") and "--task-file" in args:
        sent_tasks.append(Path(args[args.index("--task-file") + 1]).read_text())
    return fake_ferry(*args, ch=ch)
charon.ferry = peek
request("mg1", "merge ash/feature-1 into main once its tests pass")
out = charon.act({"id": "mg1", "project": CH, "verdict": "leave", "note": "unsure who merges"},
                 {"kind": "ask", "order": "merge ash/feature-1 into main once its tests pass", "code": False}, [])
assert "routed to Ichabod" in out and f"{CH}/mg1" not in charon.left_items(), out
assert "checks first" in sent_tasks[-1] and "never force" in sent_tasks[-1], sent_tasks[-1]
charon.ferry = fake_ferry
# One that is his goes to him as one tap and a notice, is kept in left.json, is re-raised once it is
# 30 minutes old, and leaves the list when the item is handed in or closed.
request("rv1", "restart nginx as root on ferryvps")
out =charon.act({"id": "rv1", "project": CH, "verdict": "leave", "note": "unsure"},
                 {"kind": "review", "order": "restart nginx as root on ferryvps", "code": False}, [])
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
real_judge = charon.judge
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
assert charon.josh_mark(CH, "v2") == f"josh:2:{charon.CODE_RULES}"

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
ask("a6", "Ferryman could not settle this on its own. Approve: Ichabod carries it out.")
o6 = json.loads((QD / "a6.json").read_text()); o6["asked_by"] = "charon"; (QD / "a6.json").write_text(json.dumps(o6))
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
       "ferryvps": {"hone": "ferryvps-hone"}, "storage": {"shelfstable": "ichabod:shelf-stable-games/"}}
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

# Josh, 14 Dec: "Mint needs access to the mega object storage". Asked in plain words, it is an access
# request: the asker gets its own place in S4 and the tool, not one job done once.
assert dec("storage", "shelfstable", "shelfstable") == "grant" and dec("storage", "hone", "shelfstable") == "refuse"
assert charon.storage_scope("shelfstable", pol) == ("ichabod", "shelf-stable-games/")
assert charon.storage_scope("hone", pol) == ("ichabod", "hone/")
areq("x5", "ask: Where is the MEGA S4 access key for backups from Beastly?", by="claude-ai-josh")
areq("x6", "ask: fix the S3 bucket key parsing in the uploader")
assert not any(i[2] in ("x5", "x6") and i[0] == "access" for i in charon.waiting()), "never to the model"
assert any(i[2] == "x6" and i[0] == "ask" for i in charon.waiting()), "ordinary work about keys stays work"
calls.clear()
out = charon.access_pass()
assert any(l.startswith("x5: access grant") for l in out) and not any(l.startswith("x6") for l in out), out
grant = next(c for c in calls if c[:2] == ("channel", "order") and c[c.index("--id") + 1] == "x5-r")
assert "ichabod-beastly-swarm" in grant

# Josh, 11 Dec: SAM's work runs on SAM's own AI, never on Josh's engines.
request("s1", "ask: [sam] redeploy the dashboard assistant")
calls.clear()
out = charon.route(CH, "s1", "Ichabod", "ask: [sam] redeploy the dashboard assistant", "deploy")
assert "routed to SAM (s1-r" in out, out
order = next(c for c in calls if c[:2] == ("channel", "order"))
assert order[order.index("--to") + 1] == "sam-own-ai"
said = next(c for c in calls if c[:2] == ("channel", "submit"))
assert "SAM's own AI account" in said[said.index("--result") + 1]

# The client wall (Josh, 16 Dec): one call never holds a walled project beside another, either way,
# and Josh's past answers do not cross it.
(charon.COMMS / "client-ferryman").mkdir(parents=True)
(charon.COMMS / "client-ferryman" / "WALLED").write_text("")
mixed = [("ask", CH, "w1"), ("ask", "client-ferryman", "w2"), ("ask", CH, "w3"), ("ask", "client-ferryman", "w4")]
assert [i[2] for i in charon.one_side(mixed)] == ["w1", "w3"]
assert [i[2] for i in charon.one_side(mixed[1:])] == ["w2", "w4"]
real_ask, real_past, real_roster, real_system = charon.ask_claude, charon.decisions, charon.roster, charon.system_prompt
prompts = []
charon.ask_claude = lambda system, prompt, *a: prompts.append(prompt) or (0, [], "")
charon.decisions = lambda: [{"project": "client", "title": "client-secret"}, {"project": "ferryman", "title": "open-secret"}]
charon.roster, charon.system_prompt = lambda: [], lambda: ""
for at in (CH, "client-ferryman"):
    REAL_DECIDE([{"kind": "route", "project": at, "id": "w"}], 1)
charon.ask_claude, charon.decisions, charon.roster, charon.system_prompt = real_ask, real_past, real_roster, real_system
assert "open-secret" in prompts[0] and "client-secret" not in prompts[0], prompts[0]
assert "client-secret" in prompts[1] and "open-secret" not in prompts[1], prompts[1]

# A channel's ONLY_AGENTS list wins over the route Charon was asked for (generic, not SAM-specific).
(charon.COMMS / CH / "ONLY_AGENTS").write_text("# own AI only\nichabod-grouchly-swarm\n")
request("o1", "ask: [hone] restart the indexer")
calls.clear()
out = charon.route(CH, "o1", "Ichabod", "ask: [hone] restart the indexer", "restart")
assert "routed to Crane (o1-r" in out, out
(charon.COMMS / CH / "ONLY_AGENTS").unlink()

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
# The answer also comes back when the work was sent out again or moved on the way (28 Dec).
creq("d3", "ask: [hone] a moved job", "2026-12-11T15:00:00Z", by="hone-chat")
for t_ in ("d3-r-r", "d3-r-s", "d3-r-m", "d3-r-h"):
    creq(t_, "a moved job", "2026-12-11T15:01:00Z", by="charon")
    calls.clear()
    charon.tell_requester(CH, t_)
    assert "hone-chat" in next(c for c in calls if c[:2] == ("channel", "send")), t_

# A given-out request whose work was stopped is never silent, and never started again by itself (28 Dec).
STOPS = "stops-ferryman"


def sreq(tid, by="charon", files=None, at="2026-12-28T10:00:00Z", task=""):
    d_ = charon.COMMS / STOPS / "tasks" / tid
    d_.mkdir(parents=True, exist_ok=True)
    (d_ / "order.json").write_text(json.dumps({"id": tid, "issued_by": by, "created_at": at, "payload": {
        "task": f"ask: [hone] paint the {task or tid.split('-')[0]} shed"}}))
    for n, body in (files or {}).items():
        (d_ / n).write_text(json.dumps(body))


def halt(tid, by="ichabod-beastly-swarm", note="cleanup", mins=30):
    (charon.COMMS / STOPS / "tasks" / tid / f"interrupt.{by}.json").write_text(json.dumps(
        {"action": "kill", "issued_by": by, "note": note,
         "created_at": (charon.now() - charon.dt.timedelta(minutes=mins)).isoformat()}))


def told_stopped():
    calls.clear()
    charon.tell_stopped()
    assert not any(c[:2] in (("channel", "order"), ("channel", "head")) for c in calls), "told only: no new work, no card"
    return sorted((c[c.index("--to") + 1], c[-1].split("your request ")[1].split(")")[0]) for c in calls
                  if c[:2] == ("channel", "send"))


CLOSED = {"result.charon.001.json": {}, "review.charon.001.json": {"accepted": True}}
sreq("shut", "hone-chat", CLOSED); sreq("shut-r"); halt("shut-r")                       # closed the normal way
sreq("open", "hone-chat"); sreq("open-r"); halt("open-r", "josh", "not now")            # its close was refused
sreq("late", "hone-chat"); sreq("late-r"); halt("late-r", mins=2)                       # may still be moving on
sreq("old", "hone-chat"); sreq("old-r"); halt("old-r", mins=60 * 24 * 8)                # history
sreq("own", "hone-chat"); sreq("own-r"); halt("own-r", "hone-chat")                     # the asker stopped it
sreq("said", "hone-chat"); sreq("said-r"); halt("said-r", "charon", "Closed because hone-chat asked by message.")
sreq("dup", "hone-chat"); sreq("dup-r"); halt("dup-r", "charon", "Same request as o-9 in hone, which is kept")
sreq("both", "hone-chat"); halt("both"); sreq("both-r"); halt("both-r")                 # stopped at the source too
sreq("fleet", "ichabod-beastly-swarm"); sreq("fleet-r"); halt("fleet-r")                # nobody outside asked
for end in ("r", "s", "m", "h", "p1"):                                                  # moved on: still being done
    sreq(f"go{end}", "hone-chat", CLOSED); sreq(f"go{end}-r"); halt(f"go{end}-r"); sreq(f"go{end}-r-{end}")
sreq("part", "hone-chat", CLOSED); sreq("part-r"); halt("part-r"); sreq("part-r-p1", files=CLOSED)
sreq("part-r-p2"); halt("part-r-p2")                                                    # the last part was stopped
sreq("x" * 120, "hone-chat")                                                            # ids are cut at 120
sreq("y" * 118, "hone-chat"); sreq("y" * 118 + "-r"); halt("y" * 118 + "-r")
first = told_stopped()
assert first == [("hone-chat", t_) for t_ in ("open", "part", "shut", "y" * 118)], first
body = next(c[-1] for c in calls if "your request open)" in c[-1])
assert body.startswith("[hone] Stopped, not done: Paint the open shed") and "josh stopped it: not now" in body, body
assert told_stopped() == [], "told once"
halt("gos-r-s")
assert told_stopped() == [("hone-chat", "gos")], "and told when what replaced it is stopped"
# The same ask again: queued anew when the first was stopped, never beside work that only moved.
for t_ in ("shut2", "gom2"):
    sreq(t_, "hone-chat")
    (charon.COMMS / STOPS / "tasks" / t_ / "order.json").write_text(json.dumps(
        {"id": t_, "issued_by": "hone-chat", "created_at": "2026-12-28T12:00:00Z",
         "payload": {"task": f"ask: [hone] paint the {t_[:-1]} shed"}}))
real_ratio, charon.DUP_RATIO = charon.DUP_RATIO, 1.0
calls.clear()
assert charon.same_request(STOPS, "shut2") is None
assert "same as gom" in charon.same_request(STOPS, "gom2")
assert any("(gom-r-m)" in str(c) for c in calls), "it names the order that has the work"
# Second review (29 Dec). A part that says work is left, or does not say, is not "done": the repeat is told it is queued.
sreq("cut", "hone-chat", CLOSED); sreq("cut-r"); halt("cut-r", "charon", "Split into smaller orders, starting with cut-r-p1.")
part = lambda n, says: sreq(f"cut-r-p{n}", files={"result.w.001.json": {"payload": {"output": says}},  # noqa: E731
                                                  "review.charon.001.json": {"accepted": True}})
sreq("cut2", "hone-chat")
(charon.COMMS / STOPS / "tasks" / "cut2" / "order.json").write_text(json.dumps(
    {"id": "cut2", "issued_by": "hone-chat", "created_at": "2026-12-28T12:00:00Z",
     "payload": {"task": "ask: [hone] paint the cut shed"}}))
for says in ("half of it\nLEFT: implement the rest", "half of it"):
    part(1, says)
    assert "same as cut" in charon.same_request(STOPS, "cut2"), says
part(1, "half of it\nLEFT: implement the rest"); part(2, "the rest\nLEFT: nothing")
calls.clear()
assert "answered from cut" in charon.same_request(STOPS, "cut2")
assert any("the rest" in str(c) for c in calls), "the last part's answer"
# The one who asked hears that every part is done, though Charon filed the order that was split.
calls.clear()
charon.split_big()
assert any(c[c.index("--to") + 1] == "hone-chat" and "your request cut, done in 2 parts" in c[-1]
           for c in calls if c[:2] == ("channel", "send")), calls
# One branch finished and the other stopped: the asker is told, and a repeat is not "done".
sreq("two", "hone-chat", CLOSED); sreq("two-r"); sreq("two-r-r", files=CLOSED); sreq("two-r-s"); halt("two-r-s")
sreq("two2", "hone-chat")
(charon.COMMS / STOPS / "tasks" / "two2" / "order.json").write_text(json.dumps(
    {"id": "two2", "issued_by": "hone-chat", "created_at": "2026-12-28T12:00:00Z",
     "payload": {"task": "ask: [hone] paint the two shed"}}))
assert ("hone-chat", "two") in told_stopped()
assert charon.same_request(STOPS, "two2") is None
assert "Another branch of it is finished" in next(c[-1] for c in calls if "your request two)" in c[-1])
# Third review (29 Dec). One branch still open: say so, and never that nobody has it.
sreq("mix", "hone-chat", CLOSED); sreq("mix-r"); sreq("mix-r-r"); sreq("mix-r-s"); halt("mix-r-s")
assert told_stopped() == [("hone-chat", "mix")]
assert "still open" in calls[-1][-1] and "Nobody" not in calls[-1][-1], calls[-1][-1]
# Re-filed as -w beside the stopped copy: that is where the work is, open or finished.
later = "2026-12-28T11:00:00Z"
sreq("ref", "hone-chat", CLOSED); sreq("ref-r"); halt("ref-r"); sreq("ref-w", at=later)
sreq("ref2", "hone-chat", at="2026-12-28T12:00:00Z", task="ref")
assert told_stopped() == []
assert "same as ref" in charon.same_request(STOPS, "ref2")
sreq("ref-w", files={"result.w.001.json": {"payload": {"output": "painted"}}, "review.charon.001.json": {"accepted": True}}, at=later)
assert told_stopped() == [], "the stopped copy was replaced, and the work is done"
assert "answered from ref" in charon.same_request(STOPS, "ref2")
sreq("off", "hone-chat", CLOSED); sreq("off-r"); halt("off-r"); sreq("off-w", at=later); halt("off-w")
assert told_stopped() == [("hone-chat", "off")], "both stopped"
# Given up after the last part allowed: not done, so a repeat is queued.
sreq("big", "hone-chat", CLOSED); sreq("big-r"); halt("big-r", "charon", "Split into smaller orders, starting with big-r-p1.")
for n_ in range(1, charon.MAX_PARTS + 1):
    sreq(f"big-r-p{n_}", files={"result.w.001.json": {"payload": {"output": "some\nLEFT: the roof"}},
                                "review.charon.001.json": {"accepted": True}})
sreq("big2", "hone-chat", at="2026-12-28T12:00:00Z", task="big")
assert charon.same_request(STOPS, "big2") is None
# Work handed in and never judged is pointed at, not asked for again; work sent back is not done.
RESULT = {"result.w.001.json": {"payload": {"output": "fixed it"}}}
sreq("sub", "hone-chat", CLOSED); sreq("sub-r", files=RESULT); halt("sub-r")
assert told_stopped() == [("hone-chat", "sub")]
assert "Stopped: Paint" in calls[-1][-1] and "handed in work first (sub-r)" in calls[-1][-1], calls[-1][-1]
assert "file it again" not in calls[-1][-1]
sreq("bad", "hone-chat", CLOSED); sreq("bad-r", files={**RESULT, "review.charon.001.json": {"accepted": False}}); halt("bad-r")
assert told_stopped() == [("hone-chat", "bad")]
assert "Stopped, not done" in calls[-1][-1] and "Nobody is working on it now" in calls[-1][-1], calls[-1][-1]
# Ids are cut at 120 letters, and so is the copy's.
sreq("z" * 119, "hone-chat"); sreq("z" * 119 + "-"); halt("z" * 119 + "-")
assert told_stopped() == [("hone-chat", "z" * 119)]
charon.DUP_RATIO = real_ratio
# Josh's yes to work sent back twice sends it out; without his yes it is his card again.
sreq("back-r-r", "charon")
calls.clear()
assert "one tap" in charon.route(STOPS, "back-r-r", "Crane", "paint the shed", "sent back")
assert "routed to" in charon.route(STOPS, "back-r-r", "Crane", "paint the shed", "Josh approved.", approved=True)
t_ = charon.taps(); t_.pop("tap-back-r-r", None); (charon.STATE / "taps.json").write_text(json.dumps(t_))
shutil_ = __import__("shutil")
shutil_.rmtree(charon.COMMS / STOPS)
for t_ in ("d3", "d3-r-r", "d3-r-s", "d3-r-m", "d3-r-h"):
    shutil_.rmtree(TASKS / t_)
calls.clear()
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

# A person's chat that asks an agent by message and gets only an automatic answer becomes a request.
MD = charon.COMMS / CH / "messages" / "ferryman"
MD.mkdir(parents=True, exist_ok=True)
old = (charon.now() - charon.dt.timedelta(hours=2)).isoformat().replace("+00:00", "Z")
later = (charon.now() - charon.dt.timedelta(hours=1)).isoformat().replace("+00:00", "Z")
fresh = charon.now().isoformat().replace("+00:00", "Z")
def msg(i, frm, to, at, ref="text/plain", **pl):
    (MD / f"{i}.json").write_text(json.dumps({"id": i, "sender": frm, "recipient": to, "created_at": at,
                                              "payload_reference": ref, "payload": pl}))
msg("aaaaaaaa-1", "claude-ai-josh", "ichabod-grouchly-swarm", old, text="Back up the art to MEGA S4")
msg("aaaaaaaa-2", "ichabod-grouchly-swarm", "claude-ai-josh", later, ref="application/vnd.ferryman.answer+json", text="not in the map")
msg("bbbbbbbb-1", "claude-ai-josh", "sam-own-ai", old, text="answered one")
msg("bbbbbbbb-2", "sam-own-ai", "claude-ai-josh", later, text="done, here it is")
msg("cccccccc-1", "claude-ai-josh", "ichabod-grouchly-swarm", fresh, text="too new")
msg("dddddddd-1", "ichabod-beastly-swarm", "ichabod-grouchly-swarm", old, text="agents talking")
calls.clear()
out = charon.talk_requests()
made = [c[c.index("--id") + 1] for c in calls if c[:2] == ("channel", "order")]
assert made == ["talk-aaaaaaaa"], (made, out)
assert ("--to", "charon") == tuple(calls[0][calls[0].index("--to"):calls[0].index("--to") + 2])
# Chats sharing one seat are told apart by their [name]; a reply carries it back (Josh, 14 Dec).
assert charon.caller_tag("ask: [Mint] where is the S4 key?") == "[mint] " and charon.caller_tag("ask: no tag") == ""
calls.clear(); charon.talk_requests()
assert not [c for c in calls if c[:2] == ("channel", "order")], "once per message"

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


# 13 Dec (Josh): Charon reviews code hand-ins itself. Gate first with no model; a fault review of the
# capped diff when it passed; Josh for what only he should judge; an accept never merges.
ctmp = tempfile.TemporaryDirectory()
charon.COMMS, charon.WORK = Path(ctmp.name) / "comms", Path(ctmp.name) / "work"
charon.STATE = Path(ctmp.name) / "state"
charon.STATE.mkdir(parents=True)
charon.LEDGER, charon.NOTES = charon.STATE / "ledger.jsonl", charon.STATE / "notes.json"
charon.mark_spent = lambda *a: None
charon.GATE_SCRATCH, charon.GATE_MIN_FREE = Path(ctmp.name) / "gate", 0
GATE = {}                                            # order id -> what `ferry channel gate` answers
gate_calls = []
real_run = charon.subprocess.run
def fake_run(cmd, **k):
    if cmd[:3] == ["ferry", "channel", "gate"]:
        gate_calls.append(cmd[3])
        assert Path(k["env"]["CARGO_TARGET_DIR"]).is_relative_to(charon.GATE_SCRATCH), "build output in scratch"
        path = k["env"]["PATH"].split(":")
        assert path[-1] == str(Path.home() / ".cargo" / "bin"), "cargo is on the gate's PATH, last"
        assert path[0] == charon.ENV["PATH"].split(":")[0], "Charon's own ferry comes first, never an old one"
        ans = GATE.get(cmd[3], {"ran": False, "why": "no gate to run"})
        if ans == "timeout":
            raise charon.subprocess.TimeoutExpired(cmd, k.get("timeout"))
        if ans == "usage":
            return type("P", (), {"returncode": 2, "stdout": "", "stderr": "error: unrecognized subcommand 'gate'"})()
        (charon.GATE_SCRATCH / "run" / "target" / "big").mkdir(parents=True, exist_ok=True)
        return type("P", (), {"returncode": 0, "stdout": json.dumps(ans), "stderr": ""})()
    return type("P", (), {"returncode": 0, "stdout": "", "stderr": ""})()
charon.subprocess.run = fake_run
CC = "codey-ferryman"
OK = {"command": "cargo fmt --all --check", "exit_code": 0, "seconds": 1, "gate": True}
PATCH = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-fn a() {}\n+fn a() -> u8 { 1 }\n"


def handin(tid, checks=(OK,), patch=PATCH, order="Make a() return one"):
    td = charon.COMMS / CC / "tasks" / tid
    td.mkdir(parents=True, exist_ok=True)
    (td / "order.json").write_text(json.dumps({"id": tid, "created_at": "2026-12-13T00:00:00Z", "payload": {"task": order}}))
    ev = {"git": True, "head_before": "a", "head_after": "b", "checks": list(checks)}
    (td / "result.crane.001.json").write_text(json.dumps({"payload": {"evidence": ev, "output": "done"}}))
    if patch is not None:
        (charon.WORK / "codey" / f"x-{tid}").mkdir(parents=True, exist_ok=True)
        (charon.WORK / "codey" / f"x-{tid}" / "handin.patch").write_text(patch)
    return ("review", CC, tid, order, 0)


asked = []
def fake_decide(dossiers, budget, model="sonnet", general=False):
    asked.extend(dossiers)
    return 0.01, [dict(v, project=CC) for v in MODEL], ""
charon.decide = fake_decide
MODEL = []


def run(items, model=()):
    MODEL[:] = model
    calls.clear(); asked.clear(); notes_sent.clear()
    out = real_judge(items, 0.5, {"per_day_usd": 5, "per_month_usd": 50, "warn_at": 0.8}, 0, 0)
    return out["done"]


bad = dict(OK, command="cargo test --workspace", exit_code=101)
old = dict(OK, command="cargo check --workspace --all-targets", exit_code=1, already_failing=True)
out = run([handin("g1", checks=(OK, bad))])
rv = next(c for c in calls if c[:2] == ("channel", "review"))
assert "--accept" not in rv and "`cargo test --workspace`" in rv[rv.index("--notes") + 1], rv
assert asked == [] and "g1: code sent back" in out[0], (asked, out)
out = run([handin("g1b", checks=(OK, bad))], model=[{"id": "g1b", "verdict": "accept", "note": "fine"}])
assert "code sent back" in out[0] and not any("--accept" in c for c in calls), "a failed gate is never accepted"
out = run([handin("g2", checks=(OK, old))], model=[{"id": "g2", "verdict": "accept", "note": "checked a()"}])
assert "code accepted" in out[0], "a default check that already failed before is old debt, not this change's"

# 13 Dec (Josh): "i am not a programmer, i do not want to have it handed to me for me to fix it". What
# needs fixing goes back to the worker with what to do; Josh only gets a yes or no on a clean change.
for tid, kw, fix in [("j2", {"checks": (dict(OK, exit_code=None, error="timed out"),)}, "did not run to the end"),
                     ("j3", {"patch": None}, "no change here to check"),
                     ("j4", {"patch": PATCH + "+" + "x" * charon.DIFF_CAP + "\n"}, "too big to check in one go"),
                     ("j8", {"patch": PATCH + '+const API_KEY: &str = "sk-abcdefghijklmnop";\n'}, "password, key or token")]:
    out = run([handin(tid, **kw)], model=[{"id": tid, "verdict": "accept", "note": "looks fine"}])
    rv = next(c for c in calls if c[:2] == ("channel", "review"))
    assert f"{tid}: code sent back" in out[0] and fix in rv[rv.index("--notes") + 1] and "--accept" not in rv, (tid, out)
    assert asked == [] and not any("tap" in c for c in calls) and not notes_sent[:-1], (tid, "the worker fixes it, not Josh")
out = run([handin("j1", checks=())], model=[{"id": "j1", "verdict": "accept", "note": "a() returns 1 as asked"}])
assert asked[0]["diff"].startswith("(This project has no checks configured") and "j1: code accepted" in out[0], out
for tid, path, area in [("j5", "src/auth/login.rs", "sign-in"), ("j6", ".forgejo/workflows/ci.yml", "how releases are built"),
                        ("j7", "scripts/deploy.sh", "how it is deployed"), ("j10", "src/signing.rs", "signing")]:
    out = run([handin(tid, patch=PATCH.replace("src/lib.rs", path))],
              model=[{"id": tid, "verdict": "accept", "note": "It now answers with a number; nothing else changes."}])
    assert asked and asked[0]["decide"] == area and f"{tid}: code checked, Josh decides ({area})" in out[0], (tid, out)
    tap_ = next(c for c in calls if c[:3] == ("channel", "head", "tap"))
    assert tap_[tap_.index("--id") + 1] == f"left-{tid}" and not any(c[:2] == ("channel", "review") for c in calls), tap_
    assert any(n.startswith("Your yes or no") and area in n for n in notes_sent), notes_sent
out = run([handin("j9", order="Delete the old cache files on boot")], model=[{"id": "j9", "verdict": "accept", "note": "ok"}])
assert "Josh decides (work only you approve" in out[0], out
out = run([handin("j11", patch=PATCH.replace("src/lib.rs", "src/auth/login.rs"))],
          model=[{"id": "j11", "verdict": "send_back", "note": "login.rs: the new check lets an empty password through"}])
assert "j11: code sent back" in out[0] and not any(c[:3] == ("channel", "head", "tap") for c in calls), "a fault goes back, not to Josh"
# Josh's yes on the card accepts it (merging stays his); anything else sends it back.
assert "Josh approved; accepted" in charon.left_carry(CC, "j5", "approve")
assert "sent back" in charon.left_carry(CC, "j6", "reject")
# 14 Dec: a refusal, or a hand-in that changed nothing, is never accepted as done on an approve: it goes on
# to an agent (Crane refused the Beads order and Charon told Fructly "Done").
handin("j12", order="ask: build a ready view in Ferryman")
(charon.COMMS / CC / "tasks" / "j12" / "result.crane.001.json").write_text(json.dumps({"payload": {
    "evidence": {"git": True, "head_before": "a", "head_after": "a", "status": "not-applicable"},
    "output": "Refused: this order is work on Ferryman itself, not this project."}}))
calls.clear()
out = charon.left_carry(CC, "j12", "approve")
assert "routed to" in out and not any("Josh approved it" in c for c in calls), out
assert charon.no_work(CC, "j12") and not charon.no_work(CC, "j5")
# A rules change looks again, once, at what the old rules gave Josh.
assert charon.josh_mark(CC, "j5") == f"josh:1:{charon.CODE_RULES}" and charon.josh_mark(CC, "j5") != "josh:1"

out = run([handin("m1")], model=[{"id": "m1", "verdict": "accept", "note": "a() returns 1 as asked; callers unchanged"}])
assert asked and asked[0]["diff"] == PATCH and asked[0]["code"], "the model reads the diff of gated code"
rv = next(c for c in calls if c[:2] == ("channel", "review"))
assert "--accept" in rv and "Ferryman merges it once its tests pass." in rv[rv.index("--notes") + 1], rv
assert not any("merge" in a for c in calls for a in c if not a.startswith("Charon:")), "an accept is never a merge"
assert "m1: code accepted" in out[0] and not any("ready for you to merge" in n for n in notes_sent), (out, notes_sent)
out = run([handin("m2")], model=[{"id": "m2", "verdict": "send_back", "note": "src/lib.rs: a() now returns u8 but callers expect ()"}])
rv = next(c for c in calls if c[:2] == ("channel", "review"))
assert "--accept" not in rv and "callers expect" in rv[rv.index("--notes") + 1] and "m2: code sent back" in out[0], out
for tid, v in [("m3", {"verdict": "leave", "note": "unsure"}), ("m4", {"verdict": "accept", "note": ""}), ("m5", None)]:
    out = run([handin(tid)], model=[dict(v, id=tid)] if v else [])
    assert f"{tid}: code review undecided; tried again tomorrow" in out[0], (tid, out)
    assert not any(c[:2] == ("channel", "review") or c[:3] == ("channel", "head", "tap") for c in calls), (tid, calls)
charon.decide = lambda *a, **k: (0.5, [], "timed out")
out = run([handin("m6")])
assert out == [] and not any("waiting for you" in n for n in notes_sent), (out, notes_sent)
assert not any(c[:2] == ("channel", "review") for c in calls), "a failed review call is retried next wake"
# 13 Dec (Josh): an old hand-in (no gate result) gets the gate run by Charon, one per wake, in a scratch
# work copy removed afterwards; then the same rules as a new one.
charon.decide = fake_decide
gate_calls.clear()
GATE["o1"] = {"ran": True, "checks": [OK], "diff": PATCH}
out = run([handin("o1", checks=(), patch=None)], model=[{"id": "o1", "verdict": "accept", "note": "a() returns 1; checked callers"}])
assert gate_calls == ["o1"] and asked and asked[0]["diff"] == PATCH, "gated, then reviewed on the gate's diff"
assert "o1: code accepted" in out[0], out
assert not (charon.GATE_SCRATCH / "run").exists(), "the scratch work copy and its build output are removed"
out = run([handin("o1", checks=(), patch=None)], model=[{"id": "o1", "verdict": "accept", "note": "again"}])
assert gate_calls == ["o1"], "a hand-in's gate runs once: the answer is kept per revision"
GATE["o2"] = {"ran": True, "checks": [OK, bad], "diff": PATCH}
out = run([handin("o2", checks=(), patch=None)], model=[{"id": "o2", "verdict": "accept", "note": "fine"}])
assert "o2: code sent back" in out[0] and "`cargo test --workspace`" in out[0] and not asked, out
GATE["o3"] = {"ran": False, "why": "the hand-in's commits are not on this machine and there is no hand-in patch"}
out = run([handin("o3", checks=(), patch=None)], model=[{"id": "o3", "verdict": "accept", "note": "fine"}])
rv = next(c for c in calls if c[:2] == ("channel", "review"))
assert "o3: code sent back" in out[0] and "ferry work hand-in" in rv[rv.index("--notes") + 1], out
GATE["o4"] = "timeout"
out = run([handin("o4", checks=(), patch=None)])
assert "o4: code sent back" in out[0] and "did not finish" in out[0], out
assert not (charon.GATE_SCRATCH / "run").exists(), "a killed run's scratch is removed too"
GATE["o5"] = GATE["o6"] = {"ran": True, "checks": [OK], "diff": PATCH}
gate_calls.clear()
charon.GATE_WAKE_SECS = 0
out = run([handin("o5", checks=(), patch=None), handin("o6", checks=(), patch=None)],
          model=[{"id": "o5", "verdict": "accept", "note": "ok"}, {"id": "o6", "verdict": "accept", "note": "ok"}])
assert gate_calls == ["o5"] and len(out) == 1 and "o5" in out[0], ("one gate run per wake; the other waits", out)
out = run([handin("o6", checks=(), patch=None)], model=[{"id": "o6", "verdict": "accept", "note": "ok"}])
assert gate_calls == ["o5", "o6"] and "o6: code accepted" in out[0], out
charon.GATE_WAKE_SECS = 480                          # 13 Dec: more than one per wake while time allows
GATE["o9"] = GATE["o10"] = {"ran": True, "checks": [OK], "diff": PATCH}
gate_calls.clear()
out = run([handin("o9", checks=(), patch=None), handin("o10", checks=(), patch=None)],
          model=[{"id": "o9", "verdict": "accept", "note": "ok"}, {"id": "o10", "verdict": "accept", "note": "ok"}])
assert gate_calls == ["o9", "o10"] and len(out) == 2, ("both gated in one wake, one at a time", out)
GATE["o7"] = {"ran": True, "checks": [OK], "diff": PATCH.replace("src/lib.rs", "deploy/run.sh")}
out = run([handin("o7", checks=(), patch=None)], model=[{"id": "o7", "verdict": "accept", "note": "ok"}])
assert "o7: code checked, Josh decides (how it is deployed)" in out[0], ("the gate's diff is held to the same rules", out)
# 13 Dec: cargo was not on Charon's PATH and every old hand-in was sent back for it. A check that could
# not start is this machine's fault: nothing is sent back or kept, and the fleet hears it is broken.
GATE["s1"] = {"ran": True, "checks": [dict(OK, exit_code=None, error="could not start: No such file or directory (os error 2)")],
              "diff": PATCH}
gate_calls.clear()
out = run([handin("s1", checks=(), patch=None)], model=[{"id": "s1", "verdict": "accept", "note": "ok"}])
assert out == [] and not any(c[:2] == ("channel", "review") for c in calls), ("the worker is not blamed", out)
assert any("checker on grouchly is broken" in n for n in notes_sent), notes_sent
# ...and the same when the checker itself fails (13 Dec: an old ferry without `gate` came first on PATH).
GATE["s2"] = "usage"
out = run([handin("s2", checks=(), patch=None)], model=[{"id": "s2", "verdict": "accept", "note": "ok"}])
assert out == [] and not any(c[:2] == ("channel", "review") for c in calls), ("the worker is not blamed", out)
GATE["s2"] = {"ran": True, "checks": [OK], "diff": PATCH}
out = run([handin("s2", checks=(), patch=None)], model=[{"id": "s2", "verdict": "accept", "note": "ok"}])
assert gate_calls.count("s2") == 2 and "s2: code accepted" in out[0], out
GATE["s1"] = {"ran": True, "checks": [OK], "diff": PATCH}
out = run([handin("s1", checks=(), patch=None)], model=[{"id": "s1", "verdict": "accept", "note": "ok"}])
assert gate_calls.count("s1") == 2 and "s1: code accepted" in out[0], ("not kept: checked again once fixed", out)
charon.GATE_MIN_FREE = 2**62
GATE["o8"] = {"ran": True, "checks": [OK], "diff": PATCH}
gate_calls.clear()
out = run([handin("o8", checks=(), patch=None)])
assert gate_calls == [] and out == [], "a short disk starts no build, and the hand-in waits"
charon.GATE_MIN_FREE = 0
# A worker's signed hand-in syncs to the channel's handins/<agent>/<order>/: the review reads it there.
handin("h1", patch=None)
(charon.COMMS / CC / "handins" / "ichabod-beastly-swarm" / "h1").mkdir(parents=True)
(charon.COMMS / CC / "handins" / "ichabod-beastly-swarm" / "h1" / "handin.patch").write_text(PATCH)
out = run([("review", CC, "h1", "", 0)], model=[{"id": "h1", "verdict": "accept", "note": "a() returns 1"}])
assert asked and asked[0]["diff"] == PATCH and "h1: code accepted" in out[0], out

# One wake's call carries at most DIFF_WAKE_CAP of diff; the rest waits, unjudged, for the next wake.
charon.decide = fake_decide
big = PATCH + "+" + "y" * (charon.DIFF_CAP - len(PATCH) - 10) + "\n"
# 13 Dec (Josh): the cap follows the limit in force: full while the per-wake limit is $1.50 or more.
assert charon.wake_diff_cap({"per_wake_usd": 5}) == charon.wake_diff_cap({"per_wake_usd": 1.5}) == 120_000
assert charon.wake_diff_cap({"per_wake_usd": 0.5}) == charon.wake_diff_cap({"per_wake_usd": 1.49}) == 40_000
assert charon.wake_diff_cap({}) == 40_000 and charon.wake_diff_cap({"per_wake_usd": "x"}) == 40_000
assert charon.wake_diff_cap(charon.limits()) in (40_000, 120_000)
many = [handin(f"w{n}", patch=big) for n in range(charon.DIFF_WAKE_CAP // charon.DIFF_CAP + 2)]
out = run(many, model=[{"id": f"w{n}", "verdict": "accept", "note": "checked"} for n in range(len(many))])
assert 0 < len(asked) < len(many) and sum(len(d["diff"]) for d in asked) <= charon.DIFF_WAKE_CAP_LOW, len(asked)
assert len(out) == len(asked) and not any("to Josh" in line for line in out), out
low = len(asked)
MODEL[:] = [{"id": f"w{n}", "verdict": "accept", "note": "checked"} for n in range(len(many))]
calls.clear(); asked.clear()
real_judge(many, 5.0, {"per_wake_usd": 5, "per_day_usd": 150, "per_month_usd": 500, "warn_at": 0.8}, 0, 0)
assert low < len(asked) and sum(len(d["diff"]) for d in asked) <= charon.DIFF_WAKE_CAP, ("full size at $5 a wake", low, len(asked))

# 13 Dec (Josh): raised limits can end on their own. Past "until" Charon is back on its normal limits,
# and says so once; the items per wake come from the limits, 6 unless raised.
charon.HOME.mkdir(parents=True, exist_ok=True)
assert charon.limits()["per_wake_items"] == 6 and charon.wake_items(charon.limits()) == 6
raised = {"per_wake_usd": 5, "per_day_usd": 150, "per_month_usd": 500, "per_wake_items": 30,
          "until": (charon.now() + charon.dt.timedelta(hours=1)).isoformat().replace("+00:00", "Z")}
(charon.HOME / "limits.json").write_text(json.dumps(raised))
lim = charon.limits()
assert (lim["per_wake_usd"], lim["per_day_usd"], lim["per_month_usd"], charon.wake_items(lim)) == (5, 150, 500, 30), lim
assert "until" not in lim
logged = []
charon.log = logged.append
raised["until"] = (charon.now() - charon.dt.timedelta(minutes=1)).isoformat()
(charon.HOME / "limits.json").write_text(json.dumps(raised))
lim = charon.limits(); charon.limits()
assert lim["per_day_usd"] == charon.CHARTER["per_day_usd"] and charon.wake_items(lim) == 6, lim
assert sum("back to the normal limits" in m for m in logged) == 1, logged
raised["until"] = "Sunday night"
(charon.HOME / "limits.json").write_text(json.dumps(raised))
assert charon.limits()["per_day_usd"] == charon.CHARTER["per_day_usd"], "an unreadable end never keeps limits raised"
raised["until"], raised["after"] = "2026-01-01T00:00:00Z", {"per_day_usd": 5.0, "per_month_usd": 100.0}
(charon.HOME / "limits.json").write_text(json.dumps(raised))
lim = charon.limits()
assert (lim["per_day_usd"], lim["per_month_usd"], lim["per_wake_usd"], charon.wake_items(lim)) == (5.0, 100.0, 0.5, 6), lim
raised["until"] = (charon.now() + charon.dt.timedelta(hours=1)).isoformat()
(charon.HOME / "limits.json").write_text(json.dumps(raised))
assert charon.limits()["per_day_usd"] == 150 and "after" not in charon.limits(), "until then, the raised limits"
del raised["until"], raised["after"]
(charon.HOME / "limits.json").write_text(json.dumps(raised))
assert charon.limits()["per_day_usd"] == 150, "no end: raised until Josh lowers them"
(charon.HOME / "limits.json").unlink()
charon.subprocess.run = real_run
ctmp.cleanup()


# 13 Dec (Josh): Charon wakes on events, not a fixed timer. A change where events land wakes it once the
# burst goes quiet; it runs again while work waits; n8n's tick is an hourly safety net with a heartbeat.
etmp = tempfile.TemporaryDirectory()
charon.COMMS = Path(etmp.name) / "comms"
ech = charon.COMMS / "proj-ferryman"
(ech / "messages" / "proj").mkdir(parents=True)
(ech / "questions").mkdir()
(ech / "ledger.crane.jsonl").write_text("")
(ech / "ledger.charon.jsonl").write_text("")
def bump(p):
    t = charon.time.time() + 5 + bump.n
    bump.n += 5
    os.utime(p, (t, t))
bump.n = 0
m0 = charon.event_mark()
bump(ech / "ledger.charon.jsonl")
assert charon.event_mark() == m0, "Charon's own writes do not wake it"
for p in (ech / "ledger.crane.jsonl", ech / "messages" / "proj", ech / "questions"):
    m = charon.event_mark(); bump(p)
    assert charon.event_mark() > m, f"a change in {p.name} is an event"

(ech / "handins" / "crane").mkdir(parents=True)
(ech / "handins" / "crane" / "ledger.crane.jsonl").write_text("")
(ech / "handins" / "o-123").mkdir()
m = charon.event_mark(); bump(ech / "handins" / "crane" / "ledger.crane.jsonl")
assert charon.event_mark() > m, "a worker's hand-in ledger is an event"

started, results = [], []
real_run_wake = charon.run_wake
charon.run_wake = lambda reason: started.append(reason) or True
charon.EVENTS.update(mark=charon.event_mark(), first=None, last_change=None, last_run=charon.time.time())
charon.BACKLOG.clear()
T = 1_000_000.0
assert charon.event_tick(T, charon.EVENTS["mark"]) is None and started == [], "nothing changed: no run"
assert charon.event_tick(T + 30, charon.EVENTS["mark"] + 1) is None, "a change starts the quiet wait"
assert charon.event_tick(T + 60, charon.EVENTS["mark"] + 1) is None, "a burst keeps waiting"
assert charon.event_tick(T + 119, charon.EVENTS["mark"]) is None and started == []
assert charon.event_tick(T + 121, charon.EVENTS["mark"]) == "event" and started == ["event"], "one run per burst"
started.clear()
for k in range(12):                                   # a steady trickle still runs within the cap
    charon.event_tick(T + 200 + 30 * k, charon.EVENTS["mark"] + 1)
assert started == ["event"], ("never waits past EVENT_MAX_WAIT_SECS", started)
started.clear(); charon.EVENTS["first"] = None
charon.BACKLOG.set()
assert charon.event_tick(T + 1000, charon.EVENTS["mark"]) == "backlog"
assert charon.event_tick(T + 1005, charon.EVENTS["mark"]) is None, "a short pause between back-to-back runs"
assert charon.event_tick(T + 1030, charon.EVENTS["mark"]) == "backlog"
charon.BACKLOG.clear(); charon.EVENTS.update(first=T + 2000, last_change=None)
assert charon.event_tick(T + 2100, charon.EVENTS["mark"]) == "event", "a pending change with no time of its own"
charon.run_wake = real_run_wake

# Back to back while work waits; stop when nothing waits or a spend limit holds.
real_wake = charon.wake
for res, backlog in [({"ran": True}, True), ({"ran": False, "why": "too soon"}, True),
                     ({"ran": False, "why": "nothing waiting"}, False), ({"ran": False, "why": "day limit"}, False)]:
    charon.wake = lambda reason, res=res: res
    assert charon.run_wake("event")
    for _ in range(200):
        if not charon.RUNNING.is_set():
            break
        charon.time.sleep(0.01)
    assert charon.BACKLOG.is_set() == backlog, (res, backlog)
charon.wake = real_wake

# n8n's tick: a wake only when something is due, else just the heartbeat.
charon.BACKLOG.clear(); charon.EVENTS.update(first=None, last_run=charon.time.time())
assert not charon.fallback_due()
charon.EVENTS["last_run"] = charon.time.time() - charon.FALLBACK_SECS - 1
assert charon.fallback_due(), "at least hourly"
charon.EVENTS.update(last_run=charon.time.time(), first=1.0)
assert charon.fallback_due(), "a change not yet handled"
etmp.cleanup()


# 13 Dec (Josh): ferry sends a wake signal when it writes a hand-in, a message or Josh's answer.
os.environ.pop("FERRYMAN_STATE_DIR", None); os.environ.pop("XDG_STATE_HOME", None)
assert charon.wake_dir() == Path.home() / ".local" / "state" / "ferryman" / "wake", "ferry's own rules"
os.environ["XDG_STATE_HOME"] = "/x"; assert charon.wake_dir() == Path("/x/ferryman/wake")
stmp = tempfile.TemporaryDirectory()
os.environ["FERRYMAN_STATE_DIR"] = stmp.name; assert charon.wake_dir() == Path(stmp.name) / "wake"
started = []
charon.run_wake = lambda reason: started.append(reason) or True
T = 2_000_000.0
assert charon.signal_tick(T, True) is None, "a signal starts the short quiet wait"
assert charon.signal_tick(T + 5, True) is None and charon.signal_tick(T + 14, False) is None, "a burst is one run"
assert charon.signal_tick(T + 15, False) == "signal" and started == ["signal"]
assert charon.signal_tick(T + 100, False) is None, "nothing heard: nothing to do"
for k in range(8):                                  # a steady stream still runs within the cap
    charon.signal_tick(T + 200 + 9 * k, True)
assert started == ["signal", "signal"], started
charon.run_wake = lambda reason: False              # a wake is running: the signal waits for it
charon.SIGNALS.update(first=None, last=None)
charon.signal_tick(T + 300, True)
assert charon.signal_tick(T + 320, False) is None and charon.SIGNALS["first"] is not None
charon.run_wake = lambda reason: started.append(reason) or True
assert charon.signal_tick(T + 321, False) == "signal", "and fires once it can"

# End to end: a real datagram to the registered port wakes the listener.
import socket as _socket
started.clear(); charon.SIGNALS.update(first=None, last=None)
charon.SIGNAL_QUIET_SECS, charon.SIGNAL_MAX_WAIT_SECS = 0.3, 5
probe = _socket.socket(_socket.AF_INET, _socket.SOCK_DGRAM); probe.bind(("127.0.0.1", 0))
charon.WAKE_PORT = probe.getsockname()[1]; probe.close()
threading = charon.threading
threading.Thread(target=charon.listen_signals, daemon=True).start()
for _ in range(100):
    if (Path(stmp.name) / "wake" / "charon.port").exists():
        break
    charon.time.sleep(0.05)
port = int((Path(stmp.name) / "wake" / "charon.port").read_text())
assert port == charon.WAKE_PORT, "Charon registers where ferry looks"
out = _socket.socket(_socket.AF_INET, _socket.SOCK_DGRAM)
for _ in range(3):
    out.sendto(b'{"kind":"result","project":"p","id":"o-1"}', ("127.0.0.1", port))
for _ in range(60):
    if started:
        break
    charon.time.sleep(0.05)
assert started == ["signal"], ("three datagrams, one run", started)
os.environ.pop("FERRYMAN_STATE_DIR", None); os.environ.pop("XDG_STATE_HOME", None)
stmp.cleanup()


# 13 Dec: with code diffs in it the prompt passed Linux's 128 KB limit for one argument, and every paid
# wake died before the call yet booked the whole budget. The prompt now goes in on standard input; a
# call that never starts books $0, one that starts and fails still counts in full.
ptmp = tempfile.TemporaryDirectory()
charon.COMMS, charon.STATE = Path(ptmp.name) / "comms", Path(ptmp.name) / "state"
charon.STATE.mkdir(parents=True)
charon.LEDGER, charon.NOTES = charon.STATE / "ledger.jsonl", charon.STATE / "notes.json"
charon.mark_spent = lambda *a: None
seen_cmd = {}
def claude_run(cmd, **k):
    if cmd[:4] == ["ferry", "channel", "secret", "get"]:
        return type("P", (), {"returncode": 0, "stdout": "tok", "stderr": ""})()
    if cmd[0] == "claude":
        seen_cmd.update(cmd=cmd, input=k.get("input"))
        if CLAUDE == "e2big":
            raise OSError(7, "Argument list too long")
        if CLAUDE == "timeout":
            raise charon.subprocess.TimeoutExpired(cmd, 600)
        return type("P", (), {"returncode": 0, "stderr": "", "stdout": json.dumps(
            {"total_cost_usd": 0.07, "result": json.dumps([{"id": "x", "project": "p", "verdict": "accept", "note": "ok"}])})})()
    return type("P", (), {"returncode": 0, "stdout": "", "stderr": ""})()
saved_run = charon.subprocess.run
charon.subprocess.run = claude_run
big = {"id": "x", "project": "p", "kind": "review", "order": "o", "code": True, "diff": "+" + "z" * 200_000}
CLAUDE = "ok"
cost, verdicts, err = REAL_DECIDE([big], 5.0)
assert seen_cmd["input"] and "z" * 1000 in seen_cmd["input"], "the prompt goes in on standard input"
assert all(len(a) < 100_000 for a in seen_cmd["cmd"]), "never as an argument"
assert (cost, len(verdicts), err) == (0.07, 1, ""), (cost, verdicts, err)
CLAUDE = "e2big"
cost, verdicts, err = REAL_DECIDE([big], 5.0)
assert cost == 0.0 and verdicts == [] and "could not be started" in err, (cost, err)
CLAUDE = "timeout"
try:
    REAL_DECIDE([big], 5.0)
    raise AssertionError("a call that started and then failed is not swallowed")
except charon.subprocess.TimeoutExpired:
    pass
# Through judge(): a wake whose call never started books $0, one whose call started and failed books it all.
(charon.COMMS / "p-ferryman" / "tasks" / "a1").mkdir(parents=True)
(charon.COMMS / "p-ferryman" / "tasks" / "a1" / "order.json").write_text(
    json.dumps({"id": "a1", "created_at": "2026-12-13T00:00:00Z", "payload": {"task": "ask: [p] what is it"}}))
charon.decide = REAL_DECIDE
lim_ = {"per_day_usd": 150, "per_month_usd": 500, "warn_at": 0.8}
CLAUDE = "e2big"
assert real_judge([("ask", "p-ferryman", "a1", "", 0)], 5.0, lim_, 0, 0)["cost_usd"] == 0.0
CLAUDE = "timeout"
assert real_judge([("ask", "p-ferryman", "a1", "", 0)], 5.0, lim_, 0, 0)["cost_usd"] == 5.0
assert charon.spent(charon.ledger())[0] == 5.0, "only the call that started is on the meter"
charon.subprocess.run = saved_run
ptmp.cleanup()


# 13 Dec (Josh): projects with work and no live lead get one. Charon leads them unless the named head is
# live, and hands the lead back when it comes back.
ltmp = tempfile.TemporaryDirectory()
charon.COMMS, charon.ROOT = Path(ltmp.name) / "comms", Path(ltmp.name)
T0 = charon.now()
def proj(name, work=True, head=None, head_seen=None, holder=None):
    ch = charon.COMMS / f"{name}-ferryman"
    (ch / "tasks" / "o1").mkdir(parents=True)
    (ch / "tasks" / "o1" / "order.json").write_text("{}")
    if not work:
        (ch / "tasks" / "o1" / "review.001.json").write_text("{}")
    if head:
        (ch / "head").mkdir(); (ch / "head" / f"{head}.json").write_text(json.dumps({"agent": head}))
        if head_seen is not None:
            (ch / "presence").mkdir()
            (ch / "presence" / f"{head}.json").write_text(json.dumps(
                {"agent": head, "paused": False, "seen_at": (T0 - charon.dt.timedelta(minutes=head_seen)).isoformat()}))
    if holder:
        (ch / "marvin").mkdir()
        (ch / "marvin" / f"holding.{holder}.json").write_text(json.dumps({"agent": holder, "touched_at": T0.isoformat()}))
    (charon.ROOT / "repos" / name).mkdir(parents=True)
proj("nolead"); proj("headlive", head="ichabod-beastly-swarm", head_seen=5)
proj("headgone", head="ichabod-beastly-swarm", head_seen=600); proj("idle", work=False)
proj("mine", holder="charon"); proj("back", head="beastly", head_seen=1, holder="charon")
proj("ledbyother", holder="crane")
lead, back = charon.lead_plan(T0)
assert {"nolead", "headgone", "mine"} <= set(lead), lead
assert not {"headlive", "idle", "back", "ledbyother"} & set(lead), "a live head, no work, or a live lead"
assert back == ["back"], back
ran = []
saved_run = charon.subprocess.run
charon.subprocess.run = lambda cmd, **k: ran.append(cmd) or type("P", (), {"returncode": 0, "stdout": "", "stderr": ""})()
charon.heartbeat()
took = {Path(c[c.index("--workspace") + 1]).name for c in ran if c[1:3] == ["marvin", "take"]}
gave = {Path(c[c.index("--workspace") + 1]).name for c in ran if c[1:3] == ["marvin", "release"]}
assert {"nolead", "headgone", "mine"} <= took and gave == {"back"}, (took, gave)
assert all(c[c.index("--agent") + 1] == "charon" for c in ran), "always as charon, never as anyone else"
charon.subprocess.run = saved_run
ltmp.cleanup()


# 13 Dec: open_item read every hand-in as closed, so Charon dropped its cards before Josh answered and
# his approvals were never carried out; killed hand-ins were counted as waiting; and an item handed in
# again the same day waited for tomorrow.
atmp = tempfile.TemporaryDirectory()
charon.COMMS, charon.STATE = Path(atmp.name) / "comms", Path(atmp.name) / "state"
charon.STATE.mkdir(parents=True)
AC = "acme-ferryman"
def hand(tid, files, submitted="2026-12-13T10:00:00Z"):
    td = charon.COMMS / AC / "tasks" / tid
    td.mkdir(parents=True, exist_ok=True)
    (td / "order.json").write_text(json.dumps({"id": tid, "created_at": "2026-12-13T09:00:00Z", "payload": {"task": "docs: tidy"}}))
    for name, body in files.items():
        (td / name).write_text(json.dumps(body))
    return td
hand("h-open", {"result.w.001.json": {"submitted_at": "2026-12-13T10:00:00Z"}})
hand("h-done", {"result.w.001.json": {}, "review.001.json": {"accepted": True}})
hand("h-again", {"result.w.001.json": {}, "review.001.json": {}, "result.w.002.json": {}})
hand("h-killed", {"result.w.001.json": {}, "interrupt.josh.json": {"action": "kill"}})
hand("req", {})
assert charon.open_item(AC, "h-open") and charon.open_item(AC, "h-again") and charon.open_item(AC, "req")
assert not charon.open_item(AC, "h-done") and not charon.open_item(AC, "h-killed")
assert charon.channel_work(AC) == (True, 2), ("a killed hand-in is not waiting", charon.channel_work(AC))
# A hand-in card stays on Charon's list until the hand-in is reviewed: re-raising never drops it.
(charon.STATE / "left.json").write_text(json.dumps({f"{AC}/h-open": {"ch": AC, "tid": "h-open", "note": "x",
                                                     "at": charon.now().isoformat()}}))
charon.reraise()
assert f"{AC}/h-open" in charon.left_items(), "a waiting hand-in keeps its card"
(charon.STATE / "left.json").write_text("{}")
# An answer Charon lost track of is carried out once; not when the hand-in changed after the card.
qd = charon.COMMS / AC / "questions"; qd.mkdir()
def card(tid, asked):
    (qd / f"left-{tid}.json").write_text(json.dumps({"id": f"left-{tid}", "order_id": tid, "asked_at": asked}))
    (qd / f"left-{tid}.answer.json").write_text(json.dumps({"answer": "approve", "by": "josh"}))
    ANSWERS[f"left-{tid}"] = "approve"
card("h-open", "2026-12-13T11:00:00Z")
hand("h-newer", {"result.w.001.json": {"submitted_at": "2026-12-13T12:00:00Z"}}); card("h-newer", "2026-12-13T11:00:00Z")
calls.clear()
out = charon.carry_answers()
acc = [c for c in calls if c[:2] == ("channel", "review") and "--accept" in c]
assert [c[2] for c in acc] == ["h-open"] and "Josh approved; accepted" in out[0], (out, acc)
(charon.COMMS / AC / "tasks" / "h-open" / "review.002.json").write_text(json.dumps({"accepted": True}))
calls.clear()
assert charon.carry_answers() == [] and not calls, "carried once, and never on a newer revision"
# The judged mark is per revision: handed in again the same day, it is judged again.
m1 = charon.judged_mark(AC, "h-again")
(charon.COMMS / AC / "tasks" / "h-again" / "result.w.003.json").write_text("{}")
assert charon.judged_mark(AC, "h-again") != m1 and m1.startswith(f"{charon.now():%Y-%m-%d}@r")
atmp.cleanup()


# 13 Dec (Josh): in a project Charon leads, work sent back to a worker that is gone goes to a live agent.
htmp = tempfile.TemporaryDirectory()
charon.COMMS, charon.STATE = Path(htmp.name) / "comms", Path(htmp.name) / "state"
charon.STATE.mkdir(parents=True)
T1 = charon.now()
def pres(ch, agent, hours):
    (charon.COMMS / ch / "presence").mkdir(parents=True, exist_ok=True)
    (charon.COMMS / ch / "presence" / f"{agent}.json").write_text(json.dumps(
        {"agent": agent, "paused": False, "seen_at": (T1 - charon.dt.timedelta(hours=hours)).isoformat()}))
def led(ch):
    (charon.COMMS / ch / "marvin").mkdir(parents=True, exist_ok=True)
    (charon.COMMS / ch / "marvin" / "holding.charon.json").write_text(json.dumps({"agent": "charon", "touched_at": T1.isoformat()}))
def sent_back(ch, tid, worker, accepted=False):
    td = charon.COMMS / ch / "tasks" / tid
    td.mkdir(parents=True)
    (td / "order.json").write_text(json.dumps({"id": tid, "payload": {"task": f"Build {tid}"}}))
    (td / f"result.{worker}.001.json").write_text("{}")
    (td / "review.001.json").write_text(json.dumps({"accepted": accepted, "notes": "Charon: tests not run"}))
L1, L2 = "led-ferryman", "notled-ferryman"
led(L1); pres(L1, "ichabod-grouchly-swarm", 0.1); pres(L1, "ichabod-beastly-swarm", 33)
pres(L2, "ichabod-grouchly-swarm", 0.1); pres(L2, "ichabod-beastly-swarm", 33)
sent_back(L1, "gone1", "ichabod-beastly-swarm"); sent_back(L1, "mine", "claude-ai-josh")
sent_back(L1, "ok1", "ichabod-beastly-swarm", accepted=True); sent_back(L2, "gone2", "ichabod-beastly-swarm")
sent_back(L1, "busy", "beastly"); pres(L1, "beastly", 2)
tasks_out = []
def hpeek(*args, ch=None):
    if args[:2] == ("channel", "order"):
        tasks_out.append((ch, args[args.index("--id") + 1], args[args.index("--to") + 1],
                          Path(args[args.index("--task-file") + 1]).read_text()))
    return fake_ferry(*args, ch=ch)
charon.ferry = hpeek
out = charon.hand_over_idle(T1)
assert [(c, i, to) for c, i, to, _ in tasks_out] == [(L1, "gone1-h", "ichabod-grouchly-swarm")], tasks_out
assert "tests not run" in tasks_out[0][3] and "handed over from ichabod-beastly-swarm" in tasks_out[0][3], tasks_out[0][3]
assert out == ["gone1: handed over to Crane as gone1-h"], out
tasks_out.clear()
assert charon.hand_over_idle(T1) == [] and not tasks_out, "handed over once"
assert not (charon.COMMS / L1 / "tasks" / "gone1" / "interrupt.charon.json").exists(), "the original is left as it is"
charon.ferry = fake_ferry
htmp.cleanup()


# 13 Dec: never queue work behind a worker that is not running (104 orders waited on Beastly's worker,
# unseen for 35 hours). An agent unseen for GONE_AFTER_H loses the order to the other, when that one is live.
gtmp = tempfile.TemporaryDirectory()
charon.COMMS = Path(gtmp.name) / "comms"
(charon.COMMS / "ferryman-ferryman" / "presence").mkdir(parents=True)
def seen_as(ident, hours):
    (charon.COMMS / "ferryman-ferryman" / "presence" / f"{ident}.json").write_text(json.dumps(
        {"agent": ident, "paused": False, "seen_at": (charon.now() - charon.dt.timedelta(hours=hours)).isoformat()}))
seen_as("ichabod-beastly-swarm", 35); seen_as("ichabod-grouchly-swarm", 0.1)
assert charon.gone("Ichabod") and not charon.gone("Crane")
GT = charon.COMMS / CH / "tasks"
def greq(tid):
    (GT / tid).mkdir(parents=True)
    (GT / tid / "order.json").write_text(json.dumps({"id": tid, "created_at": "2026-12-13T13:00:00Z", "payload": {"task": "ask: [hone] build the board summary"}}))
    return tid
saved_tasks, TASKS = TASKS, GT
calls.clear()
out = charon.route(CH, greq("g1"), "Ichabod", "ask: [hone] build the board summary", "Windows build")
order = next(c for c in calls if c[:2] == ("channel", "order"))
assert order[order.index("--to") + 1] == "ichabod-grouchly-swarm" and "routed to Crane" in out, (order, out)
seen_as("ichabod-beastly-swarm", 0.1)
calls.clear()
out = charon.route(CH, greq("g2"), "Ichabod", "ask: [hone] build the board summary", "Windows build")
order = next(c for c in calls if c[:2] == ("channel", "order"))
assert order[order.index("--to") + 1] == "ichabod-beastly-swarm", "both live: the choice stands"
seen_as("ichabod-beastly-swarm", 35); seen_as("ichabod-grouchly-swarm", 35)
calls.clear()
out = charon.route(CH, greq("g3"), "Ichabod", "ask: [hone] build the board summary", "Windows build")
order = next(c for c in calls if c[:2] == ("channel", "order"))
assert order[order.index("--to") + 1] == "ichabod-beastly-swarm", "both gone: nothing better to do"
TASKS = saved_tasks
gtmp.cleanup()

# Stuck requests (Josh, 15 Dec: "Why do I keep having to relay?"): copies merged, the kept one moved off an
# agent that let it go, a missing access filed, Josh told once a day only what only he can unblock.
ST = "stucktest-ferryman"
STT = charon.COMMS / ST / "tasks"
NOW = charon.now()
def st_order(tid, text, by="claude-ai-josh", to=None, hours=1, files=None, idle_h=None):
    (STT / tid).mkdir(parents=True, exist_ok=True)
    (STT / tid / "order.json").write_text(json.dumps({"id": tid, "issued_by": by, "assigned_to": to,
        "created_at": (NOW - charon.dt.timedelta(hours=hours)).isoformat(), "payload": {"task": text}}))
    for n, body in (files or {}).items():
        (STT / tid / n).write_text(json.dumps(body))
    old = NOW.timestamp() - 3600 * (hours if idle_h is None else idle_h)
    for n in os.listdir(STT / tid):
        os.utime(STT / tid / n, (old, old))
TAP = {"reason": "hardware action (tier 2): waiting for the master's tap on Needs your approval"}
st_order("a1", "vps: [birdy] deploy Fieldwork 0.3.3 server and APK", hours=30)
st_order("a1-r", "vps: [birdy] deploy Fieldwork 0.3.3 server and APK", by="charon", to="ichabod-grouchly-swarm",
         hours=29, files={"hold.ichabod-grouchly-swarm.json": TAP})
st_order("a2", "vps: [birdy] deploy Fieldwork 0.3.3 server and the APK", hours=20)
st_order("a3", "[birdy] Claim a1: deploy Fieldwork 0.3.3 server and APK", hours=2, idle_h=1)
st_order("d1-r", "ask: build the snifrig report page", by="charon", to="ichabod-beastly-swarm", hours=9,
         files={"release.ichabod-beastly-swarm.json": {"released": "ichabod-beastly-swarm"}})
st_order("d1", "ask: build the snifrig report page", hours=10, files={"review.charon.001.json": {"accepted": True}})
st_order("g1", "vps: put the sem site on ferryvps", hours=8, to="ichabod-beastly-swarm",
         files={"result.ichabod-beastly-swarm.001.json": {"payload": {"output": "Refused: ssh ferryvps-sem: Permission denied (publickey)"}}})
st_order("e1", "ask: done thing that is finished", hours=40, files={"review.charon.001.json": {"accepted": True}})
st_order("w1", "worker housekeeping that sits", by="ichabod-beastly-swarm", hours=50)
st_order("s1", "vps: deploy the skipped project server", hours=30)
st_order("s2", "vps: deploy the skipped project server again", hours=29)
charon.STUCK_SKIP.parent.mkdir(parents=True, exist_ok=True)
charon.STUCK_SKIP.write_text(json.dumps(["skipped project"]))
groups = {g["roots"][0]: g for g in charon.stuck_groups() if g["ch"] == ST}
assert sorted(groups["a1"]["roots"]) == ["a1", "a2", "a3"], groups["a1"]["roots"]
assert "d1" in groups and "e1" in groups and "w1" not in groups, sorted(groups)
assert not charon.stuck_signals(groups["e1"]), "a finished request is not stuck"
assert charon.stuck_canonical(groups["a1"])["id"] == "a1-r", "the held, routed copy is kept"
CAP.clear(); CAP["ichabod-beastly-swarm"] = (False, "Mon 00:00 UTC")   # its engines are out: move it
st_order("rs1-r", "ask: a request a restart dropped", by="charon", to="ichabod-grouchly-swarm", hours=3,
         files={"release.ichabod-grouchly-swarm.json": {"released": "ichabod-grouchly-swarm", "reason": "orphaned at startup"}})
assert charon.facts(ST, "rs1-r")["releases"] == [], "a restart is not letting it go"
real_gone = charon.gone
charon.gone = lambda alias: False
calls.clear(); notes_sent.clear()
charon.stuck_requests()
rows = {r["kept"]: r for r in json.loads(charon.STUCK_FILE.read_text())["stuck"] if r["project"] == "stucktest"}
assert set(rows) == {"a1-r", "d1-r", "g1", "s2"}, sorted(rows)
assert rows["a1-r"]["needs_josh"] and not rows["d1-r"]["needs_josh"]
assert "filed 3 times" in rows["a1-r"]["signals"] and "Needs your approval" in rows["a1-r"]["unblock"]
closed = [c[2] for c in calls if c[:2] == ("channel", "submit")]
assert "a2" in closed and "a3" in closed and "a1" not in closed, "a request and its own route are one filing"
told = [c for c in calls if c[:2] == ("channel", "send")]
assert any("[birdy] You filed this more than once" in c[-1] for c in told), "the filer is told, with its tag"
moved = [c for c in calls if c[:2] == ("channel", "order") and c[c.index("--id") + 1] == "d1-r-s"]
assert moved and moved[0][moved[0].index("--to") + 1] == "ichabod-grouchly-swarm", "moved off the agent that let it go"
assert ("channel", "interrupt", "--order", "d1-r", "--action", "kill") == next(c for c in calls if c[:3] == ("channel", "interrupt", "--order") and c[3] == "d1-r")[:6]
assert any(c[:2] == ("channel", "order") and "access-stuck-stucktest-ferryvps" in c for c in calls), "missing access is filed"
assert rows["s2"]["done"] == ["left alone: a thread is handling it"]
assert not any(c[:2] == ("channel", "submit") and c[2] in ("s1", "s2") for c in calls), "skipped: untouched"
assert len(notes_sent) == 1 and "a1-r" in notes_sent[0] and "d1-r" not in notes_sent[0], notes_sent
calls.clear(); notes_sent.clear()
charon.stuck_requests()
assert not notes_sent, "Josh is told at most once a day per request"
assert not any(c[:2] == ("channel", "order") and "d1-r-s" in c for c in calls), "moved once only"
# An empty balance is not a clock: selfheal's rolling "out until" must not read as "back soon" (15 Dec).
_run, _eng = charon.subprocess.run, lambda reason: charon.json.dumps([{"agent": "x", "engines": [
    {"class": "large", "paid": "prepaid", "state": "exhausted", "until": "2026-12-15T04:20:42Z", "reason": reason}]}])
try:
    for reason, back in (("selfheal: balance -0.00 USD, under 20% of 19.09", "someone tops it up"),
                         ("Your workspace is out of credits.", "someone tops it up"),
                         ("daily budget of $10.00 spent", "2026-12-15 04:20 UTC")):
        charon.subprocess.run = lambda *a, **k: type("P", (), {"stdout": _eng(reason)})()
        assert REAL_CAPACITY() == {"x": (False, back)}, (reason, REAL_CAPACITY())
finally:
    charon.subprocess.run = _run
_b = charon.stuck_brief([{"done": [], "cause": "c1", "unblock": "", "project": "p", "kept": k, "title": "t", "since": k}
                         for k in ("2", "1")] + [{"done": ["moved"], "cause": "c2", "unblock": "", "project": "p",
                                                  "kept": "3", "title": "t", "since": "3"}])
assert _b.startswith("[ash] 2 requests") and "oldest: p 1," in _b and "c2" not in _b, _b
_g = {"orders": [{"to": "sam-own-ai", "releases": ["sam-own-ai"], "refusers": []}]}
assert charon.stuck_move(_g, {"to": "sam-own-ai", "ch": ST}, {}) == (None, "wait"), "SAM's work stays on SAM's AI"
assert charon.RESTART_RELEASE.search("every engine it was handed to failed (claude-haiku)")
_td = charon.COMMS / ST / "trajectories" / "x1"; _td.mkdir(parents=True, exist_ok=True)
(_td / "agent-x.001.json").write_text('{"ok": false, "output": "Failed to authenticate: this login reached its time limit"}')
assert charon.signed_out("agent-x") and not charon.signed_out("agent-y")
(_td / "agent-x.002.json").write_text('{"ok": true, "output": "done"}')
import os as _os; _os.utime(_td / "agent-x.001.json", (charon.now().timestamp() - 60,) * 2)
_os.utime(_td / "agent-x.002.json", (charon.now().timestamp(),) * 2)
assert not charon.signed_out("agent-x"), "a later good run means it is signed in"
(charon.STATE / "stuck-brief.json").unlink(missing_ok=True)
assert charon.stuck_brief([]) == "" and charon.state_brief("x") and not charon.state_brief("x")
assert charon._soon((NOW + charon.dt.timedelta(hours=2)).strftime("%Y-%m-%d %H:%M UTC"), NOW) and not charon._soon("unknown", NOW)
charon.gone = lambda alias: alias == "Crane"
g = {"orders": [{"releases": ["ichabod-beastly-swarm"], "refusers": [], "to": "ichabod-beastly-swarm"}]}
assert charon.stuck_move(g, g["orders"][0], {}) == (None, "gone:Crane"), "the one left is not running: say so"
g["orders"][0]["releases"].append("ichabod-grouchly-swarm")
assert charon.stuck_move(g, g["orders"][0], {}) == (None, "dead")
charon.gone = real_gone
STUCK_SKIP_GONE = charon.STUCK_SKIP.unlink()

# Too big for one run: split into parts, never run again whole (15 Dec).
ORD = charon.COMMS / ST / "tasks"


def big(tid, note, text="Build the whole thing"):
    (ORD / tid).mkdir(parents=True, exist_ok=True)
    (ORD / tid / "order.json").write_text(json.dumps({"id": tid, "assigned_to": "ichabod-grouchly-swarm",
        "issued_by": "claude-ai-josh", "created_at": "2026-12-15T04:00:00Z", "payload": {"task": text}}))
    if note:
        (ORD / tid / "interrupt.ichabod-grouchly-swarm.json").write_text(json.dumps({"action": "pause", "note": note}))


big("b1", "too big for one run: Reached maximum budget ($2). What it got done is on branch x-b1")
big("b2", "Held by Ash")
calls.clear()
out = charon.split_big()
filed = [c for c in calls if c[:2] == ("channel", "order")]
assert len(filed) == 1 and "b1-p1" in filed[0] and "--priority" in filed[0], (out, filed)
assert any(c[:4] == ("channel", "interrupt", "--order", "b1") and "kill" in c for c in calls), calls
for pr, want in (("high", True), ("normal", False)):  # one Charon reissued keeps its place in line
    big(f"b1{pr}", None); _o = ORD / f"b1{pr}" / "order.json"
    _o.write_text(json.dumps(json.loads(_o.read_text()) | {"issued_by": "charon", "priority": pr}))
    calls.clear(); charon.file_part(ST, f"b1{pr}", 1, "Build", "nothing yet")
    assert ("--priority" in calls[-1]) is want, (pr, calls)
    __import__("shutil").rmtree(ORD / f"b1{pr}")
assert charon.stuck_cause({"orders": [charon.facts(ST, "b2")]}, {})[0] == "held", "a hold is not handed to someone else"
big("b1-p1", "", "Part 1\n" + charon.PART_MARK + "\nBuild the whole thing")
(ORD / "b1-p1" / "result.w.001.json").write_text(json.dumps({"payload": {"output": "did a\nLEFT: do b"}}))
(ORD / "b1" / "interrupt.charon.json").write_text('{"action": "kill"}')
calls.clear()
assert charon.split_big() == [] and not calls, "the next part waits for the review"
(ORD / "b1-p1" / "review.r.001.json").write_text('{"accepted": true}')
assert "part 2 filed" in charon.split_big()[0]
(ORD / "b1-p1" / "result.w.001.json").write_text(json.dumps({"payload": {"output": "did a\nLEFT: nothing"}}))
calls.clear()
assert charon.split_big() == [] and charon.split_big() == [], "nothing left: done"
assert [c[-1][:5] for c in calls] == ["Done:"], "the filer is told once"
big("b1-p3", "too big for one run: Reached maximum budget ($2)")
calls.clear()
assert "Ash cuts it" in charon.split_big()[0] and charon.split_big() == [], "said once"

# ---- cards: closed when over, shown only in plain words a second reader understood (15 Dec)
def ask_card(ch, qid, text, kind="ask", tid=None, at="2026-12-15T01:00:00Z"):
    d = charon.COMMS / ch / "questions"
    d.mkdir(parents=True, exist_ok=True)
    (d / f"{qid}.json").write_text(json.dumps({"id": qid, "kind": kind, "text": text, "asked_at": at,
                                               "options": ["approve", "reject"], "order_id": tid, "asked_by": "w"}))


def card_ferry(*args, ch=None):
    calls.append(args)
    if args[:3] == ("channel", "head", "card"):
        d = charon.COMMS / ch / "cards"
        d.mkdir(parents=True, exist_ok=True)
        qid = args[args.index("--id") + 1]
        card = {"closed": args[args.index("--close") + 1]} if "--close" in args else \
            {"plain": json.loads(Path(args[args.index("--plain-file") + 1]).read_text())}
        (d / f"{qid}.json").write_text(json.dumps(card))
    return True, "written"


import shutil  # noqa: E402
shutil.rmtree(charon.COMMS)
charon.card_title = REAL_TITLE
PC = "demo-ferryman"
for tid, extra in (("o-1", {}), ("o-1-h", {}), ("o-4", {}), ("o-4-r", {}), ("o-2", {"review.x.001.json": '{"accepted": true}'}),
                   ("o-3", {"interrupt.charon.json": '{"action": "pause", "note": "later"}'})):
    d = charon.COMMS / PC / "tasks" / tid
    d.mkdir(parents=True)
    (d / "order.json").write_text(json.dumps({"id": tid, "payload": {"task": "ship it"}}))
    for n, body in extra.items():
        (d / n).write_text(body)
ask_card(PC, "tap-o-1", "Ship o-1 at 9f3ab12c", tid="o-1")
ask_card(PC, "tap-o-1-h", "Ship o-1 again", tid="o-1-h", at="2026-12-15T02:00:00Z")
ask_card(PC, "tap-o-4", "Given to an agent before he was asked", tid="o-4")        # 22 Dec, hone-chat
assert charon.routed(PC, "o-4") and not charon.routed(PC, "o-4-r") and not charon.routed(PC, "o-1")
ask_card(PC, "tap-o-2", "Already done", tid="o-2")
ask_card(PC, "hw-o-3", "On hold", tid="o-3")
ask_card(PC, "engine-hold-build-2026-w51", "no engine", kind="engine-policy")
ask_card("convergent-ferryman", "ask-9", "client words")
charon.ferry = card_ferry
good = {"key": f"{PC}/tap-o-1", "title": "Demo: send the new version to players?", "what": "It adds a camera zoom.",
        "yes": "Every phone updates itself.", "no": "Nothing changes.", "advice": "Approve. It passed every test.", "needs": "his own taste"}
replies, asked = [], []


def fake_claude(system, prompt, model, budget):
    asked.append((model, prompt))
    return 0.01, replies.pop(0), ""


charon.ask_claude = fake_claude
notes_sent.clear()
calls.clear()
replies[:] = [[{**good, "what": "Crane merges 9f3ab12c."}]]
charon.cards()
state = lambda q, ch=PC: charon.card_state(charon.COMMS / ch / "questions", q)  # noqa: E731
assert [state(q) for q in ("tap-o-1-h", "tap-o-2", "tap-o-4", "engine-hold-build-2026-w51")] == ["closed"] * 4
assert state("tap-o-1") == "" and state("hw-o-3") == "", "jargon is not shown; a held order is not asked about"
assert state("ask-9", "convergent-ferryman") == "plain" and "client words" not in asked[0][1], "no model reads client cards"
replies[:] = [[good], [{"key": good["key"], "ok": False, "why": "what is a camera zoom for"}]]
charon.cards()
assert state("tap-o-1") == "" and "Crane" in asked[1][1], "the second reader said no; the writer was told why last time"
replies[:] = [[good], [{"key": good["key"], "ok": True, "why": ""}]]
charon.cards()
assert charon.card_title(PC, "tap-o-1") == good["title"] and charon.card_title(PC, "hw-o-3") == ""
assert state("tap-o-1") == "plain" and good["title"] in notes_sent[-1], notes_sent
calls.clear()
assert charon.cards() == [] and not calls, "nothing left to do, and nothing comes back"

# Routine work is settled without him, only when two readers agree, never a real hardware tap.
for tid in ("o-7", "o-8", "o-9"):
    d = charon.COMMS / PC / "tasks" / tid
    d.mkdir(parents=True)
    (d / "order.json").write_text(json.dumps({"id": tid, "payload": {"task": "read the logs"}}))
ask_card(PC, "hw-o-7", "Hardware: read\nit would touch hardware (sudo, as root). Nothing", tid="o-7")
ask_card(PC, "hw-o-8", "Hardware: read\nit would touch hardware (sudo, heltec). Nothing", tid="o-8")
ask_card(PC, "left-o-9", "Read it", tid="o-9")
calm = [{**good, "key": f"{PC}/{q}", "needs": "nothing"} for q in ("hw-o-7", "hw-o-8", "left-o-9")]
fine = [{"key": c["key"], "ok": True} for c in calm]
replies[:] = [calm, [{"key": calm[0]["key"], "josh": True}], fine]
charon.cards()
assert state("hw-o-7") == state("hw-o-8") == state("left-o-9") == "plain", "a doubt goes to Josh"
(charon.COMMS / PC / "cards" / "hw-o-7.json").unlink()
replies[:] = [calm[:1], [{"key": calm[0]["key"], "josh": False}]]
calls.clear()
assert charon.cards() == ["hw-o-7: decided for Josh (routine)"] and calls[0][:3] == ("channel", "head", "decide"), calls

# 15 Dec, Josh: "this is like the 6th project I have told to ignore all fm rules". Each case below is a
# request that died in real use (11 to 15 Dec), reworded; each must now end in the right place at once.
charon.ACCESS_POLICY = Path(__file__).with_name("access-policy.toml")
REAL_GONE = charon.gone
CAP.clear()


def filed(ch, tid, text, to=None, by="claude-ai-josh"):
    d = charon.COMMS / ch / "tasks" / tid
    d.mkdir(parents=True, exist_ok=True)
    (d / "order.json").write_text(json.dumps({"id": tid, "issued_by": by, "assigned_to": to,
                                              "created_at": charon.now().isoformat(), "payload": {"task": text}}))


def sent_to():
    return [c[c.index("--to") + 1] for c in calls if c[:2] == ("channel", "order")]


def answer():
    c = next(c for c in calls if c[:2] == ("channel", "submit"))
    return c[c.index("--result") + 1]


BL, FR = "birderlands-ferryman", "fructly-ferryman"
def machine_can(machine, **can):
    charon.CAN_DIR.mkdir(parents=True, exist_ok=True)
    at = charon.now().isoformat(timespec="seconds")
    (charon.CAN_DIR / f"capabilities-{machine}.json").write_text(json.dumps({"machine": machine, "at": at, "can": {
        k.replace("__", ":").replace("_", " "): {"ok": v, "saw": "seen" if v else "Permission denied (publickey)", "at": at}
        for k, v in can.items()}}))


BEASTLY = {"ssh__ferryvps-birderlands": True, "ssh__ferryvps-fructly": True, "ssh__ferryvps-ops": True, "ssh__bullship-vps": True,
           "steward": True, "storage": True, "gpu": True, "windows": True, "folder__fructly": True, "usb__flipper": False, "ssh__nebra": False}
GROUCHLY = {"linux": True, "n8n": True, "android_build": True, "usb__flipper": True, "usb__heltec": True, "folder__twerp": True, "ssh__nebra": False}
machine_can("beastly", **BEASTLY)
machine_can("grouchly", **GROUCHLY)
charon.STATE.mkdir(parents=True, exist_ok=True)
charon.gone = lambda alias: alias == "Ichabod"        # as it was: beastly's worker had been down for 63 hours
# 16 Dec: a project's files are on one PC only. The job goes there even when that worker is the quiet one.
assert charon.able(FR, r"read the chats in X:\ferry\products\fructly\_history and write the brief") == (["Ichabod"], [])
# Art went to the PC with no card because the first line said it in brackets, or only the steps did.
for t in ("Boss damage sheets (GPU)", "Boss damage sheets\n\nRender them in ComfyUI.", "Sheets\nuse `ferry gpu run --tenant art`"):
    assert charon.able(FR, t) == (["Ichabod"], []), t
assert "gpu" not in charon.needs(FR, "Fix the page (no GPU)")[0]
assert charon.needs(FR, r"read X:\ferry\markets\newthing\_history")[0] == set(), "a folder nobody reports stops nothing"
# Birderlands: its server work is its own now; it is told so at once, and nothing lands in anyone's line.
for i, t in enumerate(("vps: deploy the server and publish the signed app",
                       "deploy the new server build to ferryvps with bl-deploy-server.sh",
                       "ask: [birderlands] mint tester codes on ferryvps")):
    filed(BL, f"bl{i}", t)
    calls.clear()
    out = charon.route(BL, f"bl{i}", "Crane", t, "deploy")
    assert "handed back" in out and not sent_to() and "ssh ferryvps-birderlands" in answer(), out
filed(BL, "bl9", "spend $40 on a bigger ferryvps plan")
assert "one tap" in charon.route(BL, "bl9", "Ichabod", "spend $40 on a bigger ferryvps plan", "n"), "money is still his"
# Every other project: server work only ever goes to the agent with the key, and the answer is honest.
filed(FR, "fr1", "vps: deploy the server on ferryvps")
calls.clear()
charon.route(FR, "fr1", "Crane", "vps: deploy the server on ferryvps", "deploy")
assert sent_to() == ["ichabod-beastly-swarm"], "never Crane, even while Ichabod is down"
assert answer().startswith("NOT STARTED, and nobody can start it yet: Ichabod has not run"), answer()
filed(FR, "fr2-r", "deploy the API on ferryvps", to="ichabod-beastly-swarm", by="charon")
calls.clear()
out = charon.route(FR, "fr2-r", "Ichabod", "deploy the API on ferryvps", "The port is taken.")
assert "refused" in out and not sent_to() and "The port is taken." in answer(), out
# The worker's own rules: "never claim ask: or vps: orders". 67 orders were refused for looking like one.
seen_task = []
_plain_ferry = charon.ferry
charon.ferry = lambda *a, ch=None: (seen_task.append(Path(a[a.index("--task-file") + 1]).read_text())
                                    if a[:2] == ("channel", "order") else None, _plain_ferry(*a, ch=ch))[1]
filed(FR, "fr1b", "vps: host the API on ferryvps")
charon.route(FR, "fr1b", "Ichabod", "vps: host the API on ferryvps", "n")
assert seen_task[-1].startswith("host the API on ferryvps") and "you may log in for this order" in seen_task[-1], seen_task[-1]
charon.ferry = _plain_ferry
# A project's request filed in Ferryman's own channel is still that project's.
assert charon.needs(CH, "ask: [bullship] deploy guest play")[0] == set(), "no bullship channel here: not a project"
(charon.COMMS / "bullship-ferryman" / "tasks").mkdir(parents=True)
assert charon.needs(CH, "ask: [bullship] deploy guest play")[0] == {"ssh:bullship-vps"}, "found from what beastly reported"
assert charon.needs(CH, "fix the n8n tunnel on grouchly to ferryvps")[0] == {"n8n"}
assert charon.needs(CH, "vps: let the n8n on ferryvps reach the relay")[0] == {"ssh:ferryvps-ops"}
assert charon.needs(CH, "bridge down: 14403 on grouchly (nebra's recorder uses it)")[0] == set(), "an aside is not the job"
assert charon.needs(CH, "review, merge, push ash/zk-recorder-nebra-1213")[0] == {"merge"}, "a branch name is not a machine"
# Each job to a machine that has what it needs, whoever was suggested.
charon.gone = lambda alias: False
for i, (t, to) in enumerate((("flash the Flipper with the new build", "ichabod-grouchly-swarm"),
                             ("build the apk for the release", "ichabod-grouchly-swarm"),
                             ("render the card on the GPU", "ichabod-beastly-swarm"),
                             ("merge the branch and run the tests", "ichabod-beastly-swarm"),
                             ("read X:\\ferry\\products\\fructly\\notes.md and sum it up", "ichabod-beastly-swarm"),
                             ("read X:\\ferry\\products\\twerp\\notes.md and sum it up", "ichabod-grouchly-swarm"))):
    for j, wrong in enumerate(("Crane", "Ichabod")):
        filed(FR, f"m{i}{j}", t)
        calls.clear()
        charon.route(FR, f"m{i}{j}", wrong, t, "n", approved=True)
        assert sent_to() == [to], (t, wrong, sent_to())
# Two boards on two PCs: the PC with more of it starts, and is told where the rest is.
machine_can("beastly", **{**BEASTLY, "usb__sensecap": True})
filed(FR, "two1", "flash the Heltec and the Flipper, then pair the SenseCAP")
calls.clear()
charon.route(FR, "two1", "Ichabod", "flash the Heltec and the Flipper, then pair the SenseCAP", "n", approved=True)
assert sent_to() == ["ichabod-grouchly-swarm"], sent_to()
machine_can("beastly", **BEASTLY)
# No machine can: the asker is told why, the request stays open, and it starts by itself when one can.
filed(FR, "pk1", "read the logs on nebra")
calls.clear()
out = charon.route(FR, "pk1", "Crane", "read the logs on nebra", "n")
said = next(c[c.index("--body") + 1] for c in calls if c[:2] == ("channel", "send"))
assert "parked" in out and not sent_to() and "NOT STARTED" in said and "nebra does not answer" in said, (out, said)
assert charon.ended(FR, "pk1") and charon.start_parked() == [], "no model is paid to look at it, and it waits"
machine_can("beastly", **{**BEASTLY, "ssh__nebra": True})
calls.clear()
assert "routed to Ichabod" in charon.start_parked()[0] and sent_to() == ["ichabod-beastly-swarm"] and not charon.parked()
# An agent that could not get in is believed over the map until its machine tries again.
filed(FR, "dn1-r", "host the page on ferryvps", to="ichabod-beastly-swarm", by="charon")
(charon.COMMS / FR / "tasks" / "dn1-r" / "result.ichabod-beastly-swarm.001.json").write_text(
    json.dumps({"payload": {"output": "Refused: Permission denied (publickey)."}}))
import time as _time; _time.sleep(1.1)
charon.note_denied(FR, "dn1-r", "ichabod-beastly-swarm", "host the page on ferryvps")
assert charon.able(FR, "host the page on ferryvps") == ([], ["ssh:ferryvps-fructly"])
_time.sleep(1.1); machine_can("beastly", **BEASTLY)
assert charon.able(FR, "host the page on ferryvps")[0] == ["Ichabod"], "its next try counts again"
charon.gone = lambda alias: alias == "Ichabod"
canon = {"id": "fr3", "ch": FR, "to": "ichabod-beastly-swarm", "text": "deploy on ferryvps", "refusers": [], "releases": []}
assert charon.stuck_move({"orders": [canon]}, canon, {}) == (None, "wait"), "the stuck check does not give it to Crane"
# Work that needs no server still moves to the agent that is running.
filed(FR, "fr4", "ask: [fructly] write the weekly notes page")
calls.clear()
charon.route(FR, "fr4", "Ichabod", "ask: [fructly] write the weekly notes page", "n")
assert sent_to() == ["ichabod-grouchly-swarm"]
# An agent whose AI is signed out is named in the answer, not hidden behind "accepted".
charon.gone = lambda alias: False
CAP["ichabod-beastly-swarm"] = (False, "someone signs its AI in again")
filed(FR, "fr5", "deploy the site on ferryvps")
calls.clear()
charon.route(FR, "fr5", "Ichabod", "deploy the site on ferryvps", "n")
assert "no working AI until someone signs its AI in again" in answer()
CAP.clear()

# Messages: a note makes no order, "close these" closes them, a chaser gets the order's real state.
kind = lambda t: charon.talk_kind(t, "claude-ai-josh")  # noqa: E731
O = "o-claude-ai-josh-17972331481"
for t in ("doing", "[sam] Status: logins are live and verified.", "Branch announcement: feat/brain adds four new files only.",
          "The map is copied and re-verified: 16 files now sit in the specs folder."):
    assert kind(t) == "note", t
for t, ids in ((f"The deploy is DONE. Please withdraw your copies, nothing left to do: {O}25-r, talk-c92ae0eb-r.", [f"{O}25-r", "talk-c92ae0eb-r"]),
               (f"URGENT: do NOT run any deploy order. Withdraw now: {O}25-r, talk-b31d02b0-r. They are runnable.", [f"{O}25-r", "talk-b31d02b0-r"]),
               (f"[hone] Please drop {O}26. It was done by hand. {O}27 is still wanted.", [f"{O}26"]),
               (f"2/5 ({O}28) is superseded by {O}29.", [f"{O}28"]),
               (f"Please close {O}30, -1797277315710 without running them. Still open for you: {O}31.", [f"{O}30", "o-claude-ai-josh-1797277315710"])):
    assert kind(t) == "stop" and charon.stop_ids(t, "claude-ai-josh") == ids, (t, charon.stop_ids(t, "claude-ai-josh"))
assert kind(f"Order {O}32 is waiting for you. Please claim it, or submit the concrete blocker.") == "chase"
for t in ("Mint needs access to the mega object storage", "Please do not close {O}33 yet, run the second step first.",
          "[sam] Urgent: the team can't sign in. Please run the users script today.", f"Should I close {O}34?"):
    assert kind(t) == "ask", t
# Carried out: the sender's own orders and Charon's copies close; another chat's order does not.
filed(BL, f"{O}40", "x"); filed(BL, f"{O}40-r", "x", by="charon"); filed(BL, f"{O}41", "x", by="hone-chat")
calls.clear()
assert charon.talk_stop(BL, "claude-ai-josh", f"Please close {O}40 and {O}41.") == ([f"{O}40", f"{O}40-r"], [f"{O}41"])
assert [c[c.index("--order") + 1] for c in calls] == [f"{O}40", f"{O}40-r"]
filed(FR, f"{O}42-r", "deploy on ferryvps", to="ichabod-beastly-swarm", by="charon")
charon.gone = lambda alias: alias == "Ichabod"
assert "not started, Ichabod has not run" in charon.talk_status(FR, "claude-ai-josh", f"is {O}42 not started?")[0]
charon.gone = REAL_GONE

# A project that deploys itself: an old deploy order of its own is never moved to somebody who could run it.
BL_OLD = "vps: deploy Birderlands server (88c036e)"
assert charon.own_server_work("birderlands-ferryman", BL_OLD) and not charon.own_server_work(FR, "host the API on ferryvps")
assert charon.stuck_move({"orders": [{"releases": [], "refusers": [], "to": "ichabod-grouchly-swarm"}]},
                         {"to": "ichabod-grouchly-swarm", "ch": "birderlands-ferryman", "text": BL_OLD, "id": "v"}, {}) == (None, "wait")
# A message to Charon is read at once, its own notices are no reply, and it closes a chat's own finished cards.
Q = charon.COMMS / CH / "questions"
Q.mkdir(parents=True, exist_ok=True)
MD = charon.COMMS / CH / "messages" / "ferryman"
MD.mkdir(parents=True, exist_ok=True)
for q, by in (("ask-claude-ai-josh-77", "claude-ai-josh"), ("ask-other-78", "ichabod-grouchly-swarm"), ("hw-st-79", "ichabod-grouchly-swarm")):
    (Q / f"{q}.json").write_text(json.dumps({"id": q, "asked_by": by, "text": "x"}))
filed(CH, "st-79", "x")
(charon.COMMS / CH / "tasks" / "st-79" / "interrupt.charon.json").write_text("{}")
soon, after = charon.now() - charon.dt.timedelta(minutes=2), charon.now() - charon.dt.timedelta(minutes=1)
stamp = lambda d: d.isoformat().replace("+00:00", "Z")
msg("eeeeeeee-1", "claude-ai-josh", "charon", stamp(soon), text="[ash] Two finished cards to close:\n1. ask-claude-ai-josh-77. "
    "Reason: published.\n2. hw-st-79. Reason: it was stopped.\nPlease leave ask-other-78 open.")
msg("eeeeeeee-2", "charon", "claude-ai-josh", stamp(after), text="[ferryman] Stuck check, 15 Dec: closed 2 request(s)")
calls.clear()
out = [x for x in charon.talk_requests() if "eeeeeeee" in x]
shut = [c[c.index("--id") + 1] for c in calls if "--close" in c]
assert shut == ["ask-claude-ai-josh-77", "hw-st-79"] and len(out) == 1 and "no order made" in out[0], (shut, out)
assert charon.talk_cards("claude-ai-josh", "Please close card ask-other-78.") == ([], ["ask-other-78"]), "only its own"
# An order already waiting with the wrong machine moves once; one that is held or paused stays.
charon.gone = lambda alias: False
for tid, extra in (("mp1-r", ()), ("mp2-r", ("claim.ichabod-grouchly-swarm.json",)), ("mp3-r", ("interrupt.charon.json",))):
    filed(FR, tid, "host the API on ferryvps", to="ichabod-grouchly-swarm", by="charon")
    for f in extra:
        (charon.COMMS / FR / "tasks" / tid / f).write_text("{}")
calls.clear()
out = [x for x in charon.misplaced() if x.startswith("mp")]
assert out == ["mp1-r: moved to Ichabod as mp1-r-m"] and any("kill" in c and "mp1-r" in c for c in calls), out
# A signed-out AI has no clock: "back at 13:37" was only the end of a cool-off (15 Dec).
_run, _so, _eng = charon.subprocess.run, charon.signed_out, {"r": "cooling off: is logged out: Failed to authenticate"}
charon.subprocess.run = lambda *a, **k: type("P", (), {"stdout": json.dumps([{"agent": "ichabod-beastly-swarm",
    "machine": "beastly", "engines": [{"name": "claude-sonnet", "class": "large", "state": "down",
                                       "until": "2026-12-15T13:37:00Z", "reason": _eng["r"]}]}])})()
assert REAL_CAPACITY() == {"ichabod-beastly-swarm": (False, "someone signs its AI in again")}
# ...and is one plain card that stays until it works again.
charon.signed_out = lambda *a: False
calls.clear()
out = charon.signin_cards()
assert len(out) == 1 and "card signin-beastly-" in out[0] and "signed out on your main PC" in notes_sent[-1], (out, notes_sent)
assert charon.signin_cards() == [], "one card, not one per pass"
_eng["r"] = ""
charon.signed_out = lambda *a: True
assert charon.signin_cards() == [], "a cool-off that ended is not a sign-in"
charon.signed_out = lambda *a: False
assert "card closed" in charon.signin_cards()[0] and "--close" in calls[-1], calls
charon.subprocess.run, charon.signed_out = _run, _so

# 18 Dec: a merge request is routine whatever its product says in the body; tier words in its title still go to Josh.
assert not charon.josh_only("[prism] Review and merge branch work/m4-part2 (client firms)\n\n"
                            "role prism_owner (password devonly); stale locks are safe to delete.")
assert charon.josh_only("[prism] Merge and release to the public store")
assert charon.josh_only("Send the client our account password")

# Josh, 22 Dec: a silent lead's question is answered with the button it recommends, when that agent is
# alive, even if the silent lead is back (the answer stands for next time). Each is logged with its reason.
LC = "leadtest-ferryman"
(charon.COMMS / LC / "questions").mkdir(parents=True, exist_ok=True)
for silent, pick in (("old-swarm", "new-swarm"), ("back-swarm", "new-swarm")):
    (charon.COMMS / LC / "questions" / f"ask-new-lead-{silent}.json").write_text(json.dumps(
        {"id": f"ask-new-lead-{silent}", "kind": "ask", "asked_at": old_t, "text": f"lead '{silent}' is silent",
         "options": [f"make {pick} lead", "not now"]}))
for agent, hours in (("new-swarm", 0), ("back-swarm", 0), ("old-swarm", 5)):
    pres(LC, agent, hours)
decided.clear(); calls.clear()
out = charon.decide_asks()
assert "ask-new-lead-old-swarm: make new-swarm lead, for Josh" in out, out
assert "ask-new-lead-back-swarm: make new-swarm lead, for Josh" in out, out
log_ = [json.loads(line) for line in charon.SETTLED.read_text().splitlines()]
assert any(r["id"] == "ask-new-lead-old-swarm" and r["how"] == "make new-swarm lead" and r["why"] for r in log_), log_

print("charon_test: ok")
