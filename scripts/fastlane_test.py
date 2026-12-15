"""python3 scripts/fastlane_test.py: what the fast lane lands, what it leaves, against real git repos."""
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

tmp = Path(tempfile.mkdtemp())
os.environ["HOME"] = str(tmp)
os.environ["FERRYMAN_ROOT"] = str(tmp / "root")
spec = importlib.util.spec_from_file_location("fastlane", Path(__file__).with_name("fastlane.py"))
lane = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lane)
YES = {"by": "reviewer", "at": lane.stamp(), "notes": "Charon: Checked the diff, no fault"}
entry = {"order": "o-1", "agent": "w", "status": "waiting", "signature": "valid", "approval": YES,
         "created_at": "2026-12-15T09:00:00Z"}
v = lambda files=("src/a.rs",), project="demo", **k: lane.verdict(project, {**entry, **k}, files)  # noqa: E731
assert v() == ""
assert v(approval=None) == "not approved yet"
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
assert lane.landed(["a", "b"], {"a", "b", "c"}, "x") and not lane.landed(["a", "z"], {"a"}, "x")
assert not lane.landed([], set(), "x") and lane.landed([], set(), "")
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


def handin(order, name, text, msg, base="origin/main"):
    git(work, "checkout", "-q", "--detach", base)
    commit(work, name, text, msg)
    d = tmp / "handins" / order
    d.mkdir(parents=True)
    (d / "handin.patch").write_text(git(work, "format-patch", "--stdout", "HEAD~1") + "\n")
    return {**entry, "order": order, "path": str(d)}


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
print("fastlane_test: ok")
