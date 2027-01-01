"""python3 scripts/fleet_guard_test.py: what the engine-neutral fleet guard refuses.

Unit checks on the rule functions, then end-to-end checks through the real git
hooks in scripts/githooks against a throwaway repo -- a blocked GitHub push and
an AI trailer, the two the order names.
"""
import importlib.util
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def load(name):
    spec = importlib.util.spec_from_file_location(name, HERE / f"{name}.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


guard = load("fleet_guard")
installer = load("install_fleet_guard")

# --- push target -----------------------------------------------------------
assert guard.check_push("https://github.com/estejosh/ferryman.git", "/x/ferryman")
assert guard.check_push("git@github.com:estejosh/ferryman.git", "/x/ferryman")
assert guard.check_push("forgejo:estejosh/ferryman.git", "/x/ferryman") is None
# shindevlin is hone's identity and nothing else's (SYSTEMDIRECTIVES.md)
assert guard.check_push("https://github.com/shindevlin/ferryman.git", "/x/ferryman")
assert guard.check_push("forgejo:estejosh/hone.git", "/x/hone") is None

# --- commit trailers -------------------------------------------------------
assert guard.check_commit_trailers(["fix\n\nCo-Authored-By: Claude <noreply@anthropic.com>"])
assert guard.check_commit_trailers(["fix\n\nGenerated with Claude Code"])
assert guard.check_commit_trailers(["fix\n\nco-authored-by: someone"])  # case
assert guard.check_commit_trailers(["plain commit, no trailers"]) is None
assert guard.check_commit_trailers([]) is None

# --- gh commands -----------------------------------------------------------
assert guard.check_gh_command(["pr", "create"], "estejosh")
assert guard.check_gh_command(["pr", "merge", "244"], "estejosh")
assert guard.check_gh_command(["auth", "switch"], "estejosh")
assert guard.check_gh_command(["api", "/repos/x/y/issues", "-X", "POST"], "shindevlin")
assert guard.check_gh_command(["api", "/repos/x/y/issues", "-X", "POST"], "estejosh") is None
assert guard.check_gh_command(["api", "/user"], "shindevlin") is None  # a read costs no refusal
assert guard.check_gh_command(["issue", "list"], "shindevlin") is None

# --- seat settings planning (the installer never loses a seat's own config) --
before = {"env": {"KEEP": "me"}, "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "other.py"}]}]}}
after, changed = installer.plan_seat_settings(before, 'python3 "/h/.claude/hooks/fleet-guard.py"')
assert changed
assert after["env"] == {"KEEP": "me"}
assert after["hooks"]["PreToolUse"][0]["hooks"][0]["command"] == "other.py"
assert len(after["hooks"]["PreToolUse"]) == 2
again, changed_again = installer.plan_seat_settings(after, 'python3 "/h/.claude/hooks/fleet-guard.py"')
assert not changed_again, "installing twice must not add a second entry"
assert again == after
empty, changed_empty = installer.plan_seat_settings({}, "cmd")
assert changed_empty and empty["hooks"]["PreToolUse"][0]["matcher"] == "Bash"

# --- end to end, through the real hooks ------------------------------------
tmp = Path(tempfile.mkdtemp())
repo = tmp / "repo"
repo.mkdir()


def git(*a, **kw):
    return subprocess.run(["git", "-C", str(repo)] + list(a), capture_output=True, text=True, **kw)


git("init", "-q", "-b", "main")
git("config", "user.email", "t@example.com")
git("config", "user.name", "test")
git("config", "core.hooksPath", str(HERE / "githooks"))
(repo / "f.txt").write_text("hi\n")
git("add", "f.txt")

# an AI trailer is refused at commit time
bad = git("commit", "-m", "fix a thing\n\nCo-Authored-By: Claude <noreply@anthropic.com>")
assert bad.returncode != 0, "commit with an AI trailer must be refused"
assert "fleet_guard" in bad.stderr, bad.stderr
# the same commit without the trailer lands
ok = git("commit", "-m", "fix a thing")
assert ok.returncode == 0, ok.stderr + ok.stdout
sha = git("rev-parse", "HEAD").stdout.strip()

# a push to GitHub is refused by the pre-push hook git itself would run
stdin = f"refs/heads/main {sha} refs/heads/main {'0' * 40}\n"
hook = [str(HERE / "githooks" / "pre-push")]
blocked = subprocess.run(hook + ["github", "https://github.com/estejosh/ferryman.git"],
                         cwd=repo, input=stdin, capture_output=True, text=True)
assert blocked.returncode != 0, "push to GitHub must be refused"
assert "Forgejo" in blocked.stderr, blocked.stderr
allowed = subprocess.run(hook + ["origin", "forgejo:estejosh/ferryman.git"],
                         cwd=repo, input=stdin, capture_output=True, text=True)
assert allowed.returncode == 0, allowed.stderr

# and a trailer that reached history anyway is still caught on the way out
git("commit", "--allow-empty", "--no-verify", "-m", "sneak\n\nGenerated with Claude Code")
sha2 = git("rev-parse", "HEAD").stdout.strip()
late = subprocess.run(hook + ["origin", "forgejo:estejosh/ferryman.git"], cwd=repo,
                      input=f"refs/heads/main {sha2} refs/heads/main {'0' * 40}\n",
                      capture_output=True, text=True)
assert late.returncode != 0, "an AI trailer already in history must still block the push"
assert "trailers" in late.stderr, late.stderr

print("fleet_guard_test: ok")
