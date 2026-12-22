#!/usr/bin/env python3
"""The merge fast lane (Josh, 15 Dec: Prism's finished code sat at number 253 in an AI's queue
because landing it needed an AI). No model runs here.

Every five minutes, for every project with a work copy on this machine: a hand-in that holds a
signed yes from someone other than its author (`ferry work list --json`, "approval") is put on top
of Forgejo's main in a checkout of its own, the project's tests run on the result, and it is pushed.
Never forced, never GitHub. A conflict or a failing test goes back to the author once, with the
reason in plain words. Anything that is not a plain yes is left alone and listed in lane.json:

  no review yet, a "yes" that only said who should do the work, code only Josh approves,
  improvement orders (they need two keys), paused orders, projects that land their own work.

  fastlane.py           one pass (systemd timer ferry-fastlane)
  fastlane.py --dry     the same decisions, nothing tested, pushed or written
"""
import fcntl
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tomllib
from datetime import datetime, timedelta, timezone
from pathlib import Path

ROOT = Path(os.environ.get("FERRYMAN_ROOT", "/mnt/nvme-storage/repos/ferry"))
COPIES = ROOT / "tmp" / "fastlane"
STATE = Path.home() / ".local/state/charon" / "lane.json"
TEST_SECS = 2700
# Josh, 15 Dec: Birderlands deploys itself. Law and client work never leaves its own machine's hands.
OWN_WAY = {"birderlands", "convergent", "convergent-cal", "counselflow", "law", "sem"}
NOT_A_REVIEW = re.compile(r"\brouted to \w+ \(|^rejected by|^closed\b", re.I)
# Reviewers used to merge by hand, often in another shape than the patch, and say so in the yes.
BY_HAND = re.compile(r"\bmerged (?:cleanly )?(?:to|on|into|in|as)\b[^.;]{0,40}\b(?:main|master|[0-9a-f]{7,40})\b", re.I)
JOSH_SAID = re.compile(r"^josh approved it", re.I)
# The same areas Charon asks Josh about (charon.py SENSITIVE_PATH).
SENSITIVE = re.compile(r"secret|token|passw|credential|passkey|sign|auth|(^|[/_.-])keys?([/_.-]|$)|\.env\b|"
                       r"(^|/)\.(github|forgejo|gitea|gitlab)/|(^|/)\.?ci[/.-]|release|deploy|selfheal|"
                       r"(^|/)install[^/]*\.(sh|ps1)$|\.ferryman-gate\.toml$|access-policy", re.I)
# Project docs and pictures or sound only. Never .txt or a nested .md: requirements and test fixtures look like that.
NO_TEST_NEEDED = re.compile(r"^docs?/.*\.md$|^[^/]+\.md$|\.(png|jpe?g|webp|gif|wav|mp3|ogg|svg)$|^LICENSE$", re.I)
PROGRAMS = {"cargo", "npm", "pnpm", "yarn", "go", "pytest", "make"}


def stamp():
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def week_ago():
    return (datetime.now(timezone.utc) - timedelta(days=7)).strftime("%Y-%m-%dT%H:%M:%SZ")


def run(*cmd, cwd=None, timeout=300, env=None):
    try:
        p = subprocess.run([str(c) for c in cmd], cwd=cwd, env=env, capture_output=True, text=True,
                           errors="replace", timeout=timeout)
        return p.returncode, (p.stdout + p.stderr).strip()
    except subprocess.TimeoutExpired:
        return 124, f"did not finish in {timeout // 60} minutes"
    except OSError as e:
        return 127, str(e)


def verdict(project, entry, files):
    """Why this hand-in may not land now, or "" when it may. Pure, so it can be tested."""
    yes = entry.get("approval") or {}
    notes = (yes.get("notes") or "").removeprefix("Charon: ").strip()
    if entry.get("status") != "waiting":
        return "done"
    if entry.get("signature") != "valid":
        return "the hand-in's signature does not check out"
    if not yes:
        return "not approved yet"
    if project in OWN_WAY:
        return "this project lands its own work"
    if NOT_A_REVIEW.search(notes):
        return "nobody has read it: the yes only passed the work on"
    if BY_HAND.search(notes):
        return "its reviewer merged it by hand"
    if entry["order"].startswith("improve-"):
        return "an improvement needs two keys"
    if entry.get("paused"):
        return "paused"
    # Only Charon passes on Josh's tap; from anyone else those words are just words.
    josh = yes.get("by") == "josh" or yes.get("by") == "charon" and JOSH_SAID.search(notes)
    touchy = [f for f in files if SENSITIVE.search(f)]
    if touchy and not josh:
        return f"touches something only Josh approves: {touchy[0]}"
    return ""


def landed(subjects, main_subjects, diff):
    """Every commit of the patch is on main by name, or applying it changes nothing."""
    return not diff or bool(subjects) and all(s in main_subjects for s in subjects)


def checks(copy, files):
    """The commands that prove the merged code works: the project's gate file, plus its tests.
    None when there is code and no way to test it."""
    if files and all(NO_TEST_NEEDED.search(f) for f in files):
        return []
    out = []
    gate = copy / ".ferryman-gate.toml"
    if gate.exists():
        out = [c for c in tomllib.loads(gate.read_text(encoding="utf-8")).get("checks", [])
               if c.split()[:1] and c.split()[0] in PROGRAMS][:6]
    if (copy / "Cargo.toml").exists() and not any(c.startswith("cargo test") for c in out):
        out.append("cargo test --workspace")
    if (copy / "package.json").exists() and not any("test" in c for c in out):
        scripts = json.loads((copy / "package.json").read_text(encoding="utf-8")).get("scripts", {})
        if "test" in scripts:
            out += (["npm ci"] if (copy / "package-lock.json").exists() else ["npm install"]) + ["npm test"]
    if not any("pytest" in c for c in out) and any((copy / n).exists() for n in ("pyproject.toml", "pytest.ini", "tests")) \
            and not (copy / "Cargo.toml").exists() and not (copy / "package.json").exists():
        out.append("pytest -q")
    return out or None


def prove(copy, commands):
    """The first failing check and the end of what it said, or ("", "")."""
    keep = ("PATH", "HOME", "LANG", "USER")                # no tokens reach a test run
    env = {k: os.environ[k] for k in keep if k in os.environ}
    tmp = COPIES / "_tmp"
    tmp.mkdir(parents=True, exist_ok=True)
    env |= {"PATH": f"{env.get('PATH', '/usr/bin:/bin')}:{Path.home()}/.cargo/bin:{Path.home()}/.local/bin",
            "CARGO_TARGET_DIR": str(COPIES / "_target" / copy.name), "TMPDIR": str(tmp), "CI": "1"}
    for c in commands:
        code, out = run(*shlex.split(c), cwd=copy, timeout=TEST_SECS, env=env)
        if code == 127:
            return None, f"`{c}` cannot start here: {out[-200:]}"
        if code:
            return c, out[-1500:]
    return "", ""


def ferry(*args, ws):
    return run("ferry", *args, "--workspace", ws, cwd=ws, timeout=600)


def workspaces():
    """project -> its work copy here, from each copy that has a channel and a Forgejo origin."""
    found = {}
    for ws in [*ROOT.glob("repos/*"), *ROOT.glob("*/*/repo")]:
        if (ws / ".git").exists() and (ws / ".ferryman").exists():
            code, url = run("git", "remote", "get-url", "origin", cwd=ws)
            if code == 0 and url.startswith("forgejo:"):
                found.setdefault(url.rsplit("/", 1)[-1].removesuffix(".git").lower(), (ws, url))
    return found


def paused(entry):
    d = Path(entry["path"]).parent.parent / "tasks" / entry["order"]      # the channel it was handed in to
    for f in d.glob("interrupt*.json"):
        try:
            if json.loads(f.read_text(encoding="utf-8-sig")).get("action") in ("pause", "kill"):
                return True
        except ValueError:
            return True                                    # unreadable: do not guess
    return False


def back_to_author(ws, entry, why):
    """A signed "not yet" on the order, so its worker picks it up again with the reason."""
    code, out = ferry("channel", "review", entry["order"], "--reviewer", "charon", "--reason", "process", "--notes",
                      f"Charon: approved, but it could not be merged. {why}", ws=ws)
    return "sent back to its author" if code == 0 else f"could not be sent back: {out[-160:]}"


def land(project, ws, url, entry, dry):
    """One approved hand-in. Returns (what happened, plain words)."""
    copy, patch = COPIES / project, Path(entry["path"]) / "handin.patch"
    git = lambda *a, **k: run("git", "-c", "user.name=Ferryman", "-c", "user.email=helpmeagent@agentmail.to",  # noqa: E731
                              "-c", "commit.gpgsign=false", *a, cwd=copy, **k)
    if not (copy / ".git").exists():
        copy.parent.mkdir(parents=True, exist_ok=True)
        code, out = run("git", "clone", "-q", url, copy, timeout=900)
        if code:
            return "waits", f"could not copy the project from Forgejo: {out[-160:]}"
    code, out = git("fetch", "-q", "--prune", "origin", timeout=600)
    if code:
        return "waits", f"could not read Forgejo: {out[-160:]}"
    branch = next((b for b in ("main", "master") if git("rev-parse", "-q", "--verify", f"origin/{b}")[0] == 0), None)
    if not branch:
        return "waits", "the project has no main on Forgejo"
    git("am", "--abort")
    git("checkout", "-q", "-f", "--detach", f"origin/{branch}")
    git("clean", "-fdq")
    text = re.sub(r"\n[ \t]+", " ", patch.read_text(encoding="utf-8", errors="replace"))
    subjects = [re.sub(r"^\[PATCH[^\]]*\]\s*", "", s).strip() for s in re.findall(r"^Subject: (.+)$", text, re.M)]
    on_main = set(git("log", "--format=%s", "-n", "5000")[1].splitlines())
    if landed(subjects, on_main, "x"):
        return "already there", f"its changes are already on {branch}"
    code, out = git("am", "--3way", "--quiet", patch)
    if code:
        clash = ", ".join(git("diff", "--name-only", "--diff-filter=U")[1].splitlines()[:4])
        git("am", "--abort")
        if entry["approval"]["at"] < week_ago():
            return "old conflict", f"approved over a week ago and clashes with {branch}{' in ' + clash if clash else ''}; a head decides if it is still wanted"
        if dry:
            return "conflict", clash or "the patch does not fit any more"
        return "conflict", back_to_author(ws, entry, f"{branch} has changed since, and the two clash"
                                          + (f" in {clash}" if clash else "") + f". Redo the change on top of today's {branch} and hand it in again.")
    files = git("diff", "--name-only", f"origin/{branch}", "HEAD")[1].splitlines()
    if not files:
        return "already there", f"its changes are already on {branch}"
    why = verdict(project, entry, files)
    if why:
        return "waits", why
    commands = checks(copy, files)
    if commands is None:
        return "waits", "the project has no tests this machine can run"
    if dry:
        return "would land", f"{len(files)} file(s), after: {', '.join(commands) or 'no tests needed'}"
    head = git("rev-parse", "HEAD")[1]
    failed, said = prove(copy, commands)
    if failed is None:
        return "waits", said
    if failed:
        git("checkout", "-q", "-f", "--detach", f"origin/{branch}")
        if prove(copy, [c for c in commands if c == failed or c.startswith("npm ")])[0] != "":
            return "waits", f"`{failed}` already fails on {branch} without this change"
        return "tests failed", back_to_author(ws, entry, f"`{failed}` fails once it is on top of {branch}:\n{said[-700:]}")
    code, out = git("push", "origin", f"{head}:refs/heads/{branch}", timeout=600)
    if code:
        return "waits", f"Forgejo did not take it, so it is tried again: {out[-160:]}"
    ferry("channel", "send", "--from", "charon", "--to", entry["agent"],
          "--body", f"Merged: your work on {entry['order']} is on Forgejo {branch} as {head[:10]}. Its tests passed.", ws=ws)
    return "landed", f"on {branch} as {head[:10]}"


REMINDER = re.compile(r"^join-(.+?)-(\d{13})(?:-late(\d+))?(?:-[a-z])*$")


def spent_reminders(open_ids, projects):
    """Join-request jobs nobody needs: every one for a project that is set up, and all but the
    newest reminder of one still unanswered (each escalation files another)."""
    asked = {}
    for oid in open_ids:
        m = REMINDER.match(oid)
        if m:
            asked.setdefault((m[1], m[2]), []).append((int(m[3] or 0), oid))
    out = {}
    for (project, _), ids in asked.items():
        ids.sort()
        if project in projects:
            out |= {oid: f"{project} is set up and has its own channel" for _, oid in ids}
        else:
            out |= {oid: f"a newer reminder about {project} is open ({ids[-1][1]})" for _, oid in ids[:-1]}
    return out


def tidy(dry):
    comms = ROOT / "comms"
    ids = []
    for d in (comms / "ferryman-ferryman" / "tasks").glob("join-*"):
        names = [f.name for f in d.iterdir()]
        if "order.json" in names and not any(n.startswith(("result", "review", "interrupt")) for n in names):
            ids.append(d.name)
    projects = {d.name.removesuffix("-ferryman") for d in comms.glob("*-ferryman")}
    for oid, why in spent_reminders(ids, projects).items():
        code, out = (0, "") if dry else ferry("channel", "interrupt", "--agent", "charon", "--order", oid, "--action",
                                              "kill", "--note", f"Closed, nothing to do: {why}.", ws=ROOT / "repos" / "ferryman")
        print(f"{stamp()} {oid}: {'closed' if code == 0 else 'not closed, ' + out[-160:]}: {why}", flush=True)


def main(dry):
    COPIES.mkdir(parents=True, exist_ok=True)
    lock = open(COPIES / "lock", "w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        return                                             # the last pass is still testing
    tidy(dry)
    hour_ago = (datetime.now(timezone.utc) - timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M:%SZ")
    try:
        book = json.loads(STATE.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        book = {}
    for project, (ws, url) in sorted(workspaces().items()):
        code, out = ferry("work", "list", "--json", ws=ws)
        try:
            entries = json.loads(out[out.index("["):]) if code == 0 else []
        except ValueError:
            entries = []
        for e in sorted(entries, key=lambda e: e["created_at"]):
            key, seen = f"{project}/{e['order']}", f"{e['created_at']}|{(e.get('approval') or {}).get('at')}"
            old = book.get(key) or {}
            if old.get("seen") == seen and old.get("what") != "waits":
                continue                                   # settled: landed, there already, or sent back
            if old.get("seen") == seen and old.get("at", "") > hour_ago and not dry:
                continue                                   # testing the same wait every pass would never end
            why = verdict(project, e, [])
            if why:
                continue
            e["paused"] = paused(e)
            if shutil.disk_usage(COPIES).free < 20 * 2**30:
                print(f"{stamp()} under 20 GB free; nothing is merged until there is room", flush=True)
                return
            what, words = ("waits", "paused") if e["paused"] else land(project, ws, url, e, dry)
            if (what, words) != (old.get("what"), old.get("words")) or dry:
                print(f"{stamp()} {key}: {what}: {words}", flush=True)
            if not dry:
                book[key] = {"seen": seen, "what": what, "words": words, "at": stamp(), "by": e["approval"]["by"]}
                STATE.parent.mkdir(parents=True, exist_ok=True)
                tmp = STATE.with_suffix(".tmp")
                tmp.write_text(json.dumps(book, indent=1), encoding="utf-8")
                tmp.replace(STATE)


if __name__ == "__main__":
    main("--dry" in sys.argv)
