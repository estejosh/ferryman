"""python3 scripts/fastlane_test.py: what the fast lane lands, what it leaves, against real git repos."""
import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timedelta, timezone
from pathlib import Path

tmp = Path(tempfile.mkdtemp())
os.environ["HOME"] = str(tmp)
os.environ["FERRYMAN_ROOT"] = str(tmp / "root")
os.environ["FASTLANE_TMP"] = str(tmp / "test-tmp")
spec = importlib.util.spec_from_file_location("fastlane", Path(__file__).with_name("fastlane.py"))
lane = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lane)
YES = {"by": "reviewer", "at": lane.stamp(), "notes": "Charon: Checked the diff, no fault"}
entry = {"order": "o-1", "agent": "w", "status": "waiting", "signature": "valid", "approval": YES,
         "created_at": "2026-12-15T09:00:00Z"}
v = lambda files=("src/a.rs",), project="demo", **k: lane.verdict(project, {**entry, **k}, files)  # noqa: E731
assert v() == ""
assert v(approval=None) == lane.NO_YES
assert v(approval=None, not_approved="the yes is for a newer round than the one handed in").startswith("the yes is for a newer")
assert "signature" in v(signature="invalid")
assert "nobody has read it" in v(approval={**YES, "notes": "Charon: routed to Ichabod (o-1-r, #47)"})
assert v(approval={**YES, "notes": "Charon: the request is routed to the right page now"}) == ""
assert "two keys" in v(order="improve-2026-w51-1")
assert "own work" in v(project="birderlands")
assert "by hand" in v(approval={**YES, "notes": "Merged to Forgejo main 4bddfd0 (burn1206)"})
assert "by hand" in v(approval={**YES, "notes": "Merged in e6f7b8f; tests green."})
assert v(approval={**YES, "notes": "Ready to be merged. Main is untouched."}) == ""
assert v(status="accepted") == "done"
assert v(paused=True) == "paused"
assert "only Josh" in v(files=["src/auth.rs"])
assert "only Josh" in v(files=["src/auth.rs"], approval={**YES, "by": "claude-ai-josh"})   # a chat head is not Josh
assert v(files=["src/auth.rs"], approval={**YES, "by": "charon", "notes": "Josh approved it"}) == ""
assert "only Josh" in v(files=["src/auth.rs"], approval={**YES, "notes": "Josh approved it"})        # anyone can write that
old = "1796259759288"
assert set(lane.spent_reminders([f"join-up-{old}-late3-r", f"join-up-{old}", "o-1"], {"up"})) == {f"join-up-{old}-late3-r", f"join-up-{old}"}
assert set(lane.spent_reminders([f"join-a-b-{old}-late{n}" for n in (2, 10, 9)] + [f"join-a-b-{old}-h"], set())) == \
    {f"join-a-b-{old}-late2", f"join-a-b-{old}-late9", f"join-a-b-{old}-h"}          # the newest one stays


def git(d, *a):
    p = subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", *a], cwd=d, capture_output=True, text=True)
    assert p.returncode == 0, (a, p.stderr)
    return p.stdout.strip()


def commit(d, name, text, msg):
    (d / name).write_text(text)
    git(d, "add", "-A")
    git(d, "commit", "-qm", msg)


# A Forgejo with a project whose `make test` fails when bad.txt exists.
hub, work = tmp / "hub.git", tmp / "work"
subprocess.run(["git", "init", "-q", "--bare", "-b", "main", hub], check=True)
subprocess.run(["git", "clone", "-q", hub, work], check=True, capture_output=True)
git(work, "checkout", "-qb", "main")
(work / ".ferryman-gate.toml").write_text('checks = ["make test", "rm -rf nothing"]\n')
commit(work, "Makefile", "test:\n\t@test ! -e bad.txt\n", "start")
commit(work, "a.py", "one\n", "a")
git(work, "push", "-q", "origin", "main")
said = []
lane.ferry = lambda *a, ws: (said.append(a), (0, ""))[1]
walled = lane.read_only() is not None
if not walled:
    lane.read_only = lambda: []                             # no bwrap here: only the temp folder protects
really_unchanged, lane.unchanged = lane.unchanged, lambda *a: True
lane.shutil.disk_usage = lambda p: type("Disk", (), {"free": 2**40})        # not this machine's room


def handin(order, name, text, msg, base="origin/main"):
    git(work, "checkout", "-q", "--detach", base)
    commit(work, name, text, msg)
    d = tmp / "handins" / order
    d.mkdir(parents=True)
    (d / "handin.patch").write_text(git(work, "format-patch", "--stdout", "HEAD~1") + "\n")
    return {**entry, "order": order, "path": str(d), "patch_sha256": hashlib.sha256((d / "handin.patch").read_bytes()).hexdigest()}


main_at = lambda: git(hub, "rev-parse", "main")  # noqa: E731
go = lambda e, dry=False: lane.land("demo", work, str(hub), e, dry)  # noqa: E731
good, bad, clash = (handin("o-good", "b.py", "two\n", "add b"), handin("o-bad", "bad.txt", "x\n", "add bad"),
                    handin("o-clash", "a.py", "three\n", "change a"))
before = main_at()
assert go(good, dry=True)[0] == "would land" and main_at() == before and not said
assert go(good)[0] == "landed" and main_at() != before and said[-1][1] == "send"
assert go(good)[0] == "already there"                       # never twice
at = main_at()
assert go(bad)[0] == "tests failed" and main_at() == at and "make test" in said[-1][-1] and "--accept" not in said[-1]
git(work, "checkout", "-q", "-B", "main", "origin/main")
git(work, "pull", "-q", "origin", "main")
commit(work, "a.py", "four\n", "someone else")
git(work, "push", "-q", "origin", "main")
at = main_at()
assert go(clash)[0] == "conflict" and main_at() == at and "a.py" in said[-1][-1]
n = len(said)
assert go({**clash, "approval": {**YES, "at": "2026-12-01T00:00:00Z"}})[0] == "old conflict" and len(said) == n
commit(work, "bad.txt", "x\n", "main breaks by itself")
git(work, "push", "-q", "origin", "main")
n = len(said)
what, why = go(handin("o-fine", "c.py", "c\n", "add c"))
assert what == "waits" and "already fails" in why and len(said) == n   # not the author's fault
assert go(handin("o-doc", "README.md", "hi\n", "docs"))[0] == "landed"  # nothing to test
d = tmp / "ch" / "tasks" / "o-p"
d.mkdir(parents=True)
held = {"path": str(tmp / "ch" / "handins" / "o-p"), "order": "o-p"}
assert not lane.paused(held)
(d / "interrupt.1.json").write_text('{"action": "pause"}')
assert lane.paused(held)

# A later round is not "already there" because an earlier one, with the same subject, landed.
git(work, "fetch", "-q")
git(work, "checkout", "-q", "-B", "main", "origin/main")
(work / "bad.txt").unlink()
commit(work, "r.py", "round one\n", "o-r: the work")
git(work, "push", "-q", "origin", "main")
time.sleep(1.1)
soon = datetime.now(timezone.utc).isoformat().replace("+00:00", "123Z")          # nanoseconds, as Rust writes them
second = {**handin("o-r", "r.py", "round five\n", "o-r: the work"), "created_at": soon}
assert go(second)[0] == "landed" and git(hub, "show", "main:r.py") == "round five"
assert go(second)[0] == "already there"
# A person merged it in another shape, after it was handed in: there already.
soon = lane.stamp()
shaped = {**handin("o-m", "m.py", "as handed in\n", "o-m: the work"), "created_at": soon}
git(work, "fetch", "-q")
git(work, "checkout", "-q", "-B", "main", "origin/main")
commit(work, "m.py", "as merged by hand\n", "o-m: the work")
git(work, "push", "-q", "origin", "main")
assert go(shaped)[0] == "waits" and "same title" in go(shaped)[1]            # or other work of that name: a person looks


def on_top(name, text, msg):
    git(work, "fetch", "-q")
    git(work, "checkout", "-q", "-B", "main", "origin/main")
    commit(work, name, text, msg)
    git(work, "push", "-q", "origin", "main")


# Other work with the same title does not make this "already there", and neither does work that was undone.
same_name = {**handin("o-ci", "ci1.py", "mine\n", "Fix CI"), "created_at": lane.stamp()}
on_top("ci2.py", "theirs\n", "Fix CI")
at = main_at()
assert go(same_name)[0] == "waits" and main_at() == at
undone = handin("o-undone", "u.py", "u\n", "add u")
assert go(undone)[0] == "landed"
git(work, "fetch", "-q")
git(work, "checkout", "-q", "-B", "main", "origin/main")
git(work, "revert", "--no-edit", "HEAD")
git(work, "push", "-q", "origin", "main")
at = main_at()
assert go(undone) == ("waits", lane.UNDONE) and main_at() == at
# A patch swapped after it was approved, or an approval taken back during the tests, lands nothing.
swapped = handin("o-swap", "s.py", "read\n", "add s")
(Path(swapped["path"]) / "handin.patch").write_text((Path(undone["path"]) / "handin.patch").read_text())
assert "not the one that was approved" in go(swapped)[1] and main_at() == at
taken = handin("o-taken", "k.py", "k\n", "add k")
lane.unchanged = lambda *a: False
assert "changed while" in go(taken)[1] and main_at() == at
lane.unchanged = really_unchanged

# Tests run with a temp folder outside the ferry folder, cleaned up after, and the live folders read-only.
root = tmp / "root"
(root / "fleet").mkdir(parents=True, exist_ok=True)
probe = tmp / "probe"
probe.mkdir()
(probe / "t.py").write_text(
    "import os, sys, tempfile\n"
    f"root = {str(root)!r}\n"
    "assert not os.path.realpath(tempfile.gettempdir()).startswith(os.path.realpath(root)), 'inside'\n"
    "open(os.path.join(tempfile.gettempdir(), 'left'), 'w').close()\n"
    "open(os.path.join(root, 'fleet', 'forged.json'), 'w').close()\n")
py = Path(sys.executable).as_posix()
failed, _ = lane.prove(probe, [f"{py} t.py"])
assert not (tmp / "test-tmp").exists()
if walled:
    assert failed and not (root / "fleet" / "forged.json").exists()        # it could not write there
else:
    assert failed == "" and (root / "fleet" / "forged.json").exists()
    (root / "fleet" / "forged.json").unlink()
lane.TEST_TMP = root / "tmp" / "x"
assert lane.prove(probe, [f"{py} t.py"])[0] is None                        # never inside the ferry folder
lane.TEST_TMP = tmp
assert lane.prove(probe, [f"{py} t.py"])[0] is None and root.exists()      # nor around it: it is emptied
lane.TEST_TMP = tmp / "test-tmp"
wall, lane.read_only = lane.read_only, lambda: None
assert "bwrap" in lane.prove(probe, [f"{py} t.py"])[1]                     # no wall, no tests
lane.read_only = wall
assert lane.prove(probe, ["no-such-program"])[0] is None

# A whole pass: refusals are written down, a held order waits until it is let go, and code
# accepted a day ago that is not on main is told once.
space = root / "repos" / "demo"
space.mkdir(parents=True)
chan = root / "comms" / "demo-ferryman"
lane.workspaces = lambda: {"demo": (space, str(hub))}
sent, listed = [], []
lane.ferry = lambda *a, ws: (sent.append(a), (0, json.dumps(listed) if a[:2] == ("work", "list") else ""))[1]
real_run, down = lane.run, []
lane.run = lambda *c, **k: (sent.append(c), (len(down), ""))[1] if c[0] == "ferry" else real_run(*c, **k)
book = lambda: json.loads(lane.STATE.read_text())  # noqa: E731
nobody, stale, twokeys, wait = (handin(n, f"{n}.md", "x\n", n) for n in ("o-none", "o-stale", "improve-1", "o-held"))
nobody.update(approval=None, not_approved=lane.NO_YES)
stale.update(approval=None, not_approved="the yes is for a newer round than the one handed in")
broken = {**handin("o-broken", "x.py", "x\n", "add x"), "created_at": "2026-12-01T00:00:00Z"}
(Path(broken["path"]) / "handin.patch").unlink()
listed += [broken, nobody, stale, twokeys, wait]
lane.HOLD.parent.mkdir(parents=True, exist_ok=True)
lane.HOLD.write_text('{"demo/o-held": "older work"}')
stray = root / "comms" / "ferryman-ferryman" / "tasks" / "join-x.tmp"
stray.parent.mkdir(parents=True)
stray.write_text("")                                                       # not a folder: tidying trips, merging goes on
at = main_at()
lane.main(False)
b = book()
assert "could not read it" in b["demo/o-broken"]["words"]                  # and the ones after it still had their turn
assert "demo/o-none" not in b and "newer round" in b["demo/o-stale"]["words"] and "two keys" in b["demo/improve-1"]["words"]
assert b["demo/o-held"]["words"] == "held: older work" and main_at() == at
lane.HOLD.write_text("{oops")
lane.main(False)
assert main_at() == at                                                     # an unreadable hold list lets nothing go
lane.HOLD.write_text("{}")
lane.main(False)
assert book()["demo/o-held"]["what"] == "landed" and main_at() != at

hours = lambda h: (datetime.now(timezone.utc) - timedelta(hours=h)).strftime("%Y-%m-%dT%H:%M:%SZ")  # noqa: E731


def done(order, rev, at, **body):
    d = chan / "tasks" / order
    d.mkdir(parents=True, exist_ok=True)
    (d / f"result.w.{rev:03}.json").write_text(json.dumps({"revision": rev, "agent": "w", "submitted_at": at,
                                                           "payload": {"branch_kept": True, "worktree_head": "c" * 40, **body}}))
    (d / f"review.{rev:03}.json").write_text(json.dumps({"revision": rev, "accepted": True, "reviewer": "r", "reviewed_at": at}))


assert json.loads(lane.LATE.read_text())["told"] == {}                     # the first run only starts the clock
bad = chan / "tasks" / "o-damaged"                                         # raw files anyone can sync
done("o-damaged", 1, hours(30))
(bad / "review.001.json").write_text(json.dumps({"revision": 1, "accepted": True, "reviewed_at": None}))
done("o-damaged2", 1, hours(30))
(chan / "tasks" / "o-damaged2" / "interrupt.1.json").write_text("[]")
told = lambda: [a for a in sent if a[:3] == ("ferry", "notify", "send")]  # noqa: E731
done("o-before", 1, hours(80))                                             # accepted before the check existed
done("o-lost", 1, hours(30))
done("o-lost2", 1, hours(29))
done("o-young", 1, hours(2))
done("o-there", 1, hours(30), worktree_head=git(hub, "rev-parse", "main"))
done("o-report", 1, hours(30), branch_kept=False, worktree_head=None)
lane.LATE.write_text(json.dumps({"since": hours(48), "checked": "", "told": {}}))
down.append(1)
lane.main(False)
assert len(told()) == 1 and json.loads(lane.LATE.read_text())["told"] == {}                          # not sent, so not told
down.clear()
sent.clear()
lane.LATE.write_text(json.dumps({**json.loads(lane.LATE.read_text()), "checked": ""}))
lane.main(False)
assert len(told()) == 1 and "demo: 2 finished changes" in told()[0][-1] and "2 because it was never handed in" in told()[0][-1], told()
assert "o-lost" not in told()[0][-1] and "info" in told()[0]
for _ in range(2):
    lane.LATE.write_text(json.dumps({**json.loads(lane.LATE.read_text()), "checked": ""}))
    lane.main(False)
assert len(told()) == 1                                                    # once
(chan / "WALLED").write_text("")
done("o-lost", 2, hours(26))                                               # a new round is new news, in its own channel
lane.LATE.write_text(json.dumps({**json.loads(lane.LATE.read_text()), "checked": ""}))
lane.main(False)
assert len(told()) == 1 and any(a[:2] == ("channel", "send") and "demo: 1 finished change " in a[-1] for a in sent)
print("fastlane_test: ok")
