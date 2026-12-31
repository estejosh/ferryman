#!/usr/bin/env python3
"""The merge fast lane (Josh, 15 Dec: Prism's finished code sat at number 253 in an AI's queue
because landing it needed an AI). No model runs here.

Every five minutes, for every project with a work copy on this machine: a hand-in that holds a
signed yes from someone other than its author (`ferry work list --json`, "approval") is put on top
of Forgejo's main in a checkout of its own, the project's tests run on the result, and it is pushed.
Never forced, never GitHub. A conflict or a failing test goes back to the author once, with the
reason in plain words. Anything with a yes that is still not landed is left alone and listed in
lane.json with the reason:

  a "yes" that only said who should do the work or was for another round, code only Josh approves,
  improvement orders (they need two keys), paused orders, projects that land their own work, and
  orders held in lane-hold.json: {"project/order": "why"}. Delete the line there to let one go.

Accepted code that is not in main a day later is told once, one line per project (late()).

  fastlane.py           one pass (systemd timer ferry-fastlane)
  fastlane.py --dry     the same decisions, nothing tested, pushed or written
"""
import fcntl
import hashlib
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
HOLD = STATE.with_name("lane-hold.json")
LATE = STATE.with_name("lane-late.json")
# Tests look upward from their temp folder for a ferry root. Inside the root they found the real
# one, failed on main too, and wrote made-up release approvals into the live fleet folder (Dec 2026).
TEST_TMP = Path(os.environ.get("FASTLANE_TMP") or
                ("/mnt/nvme-storage/ferrytest-tmp/fastlane" if Path("/mnt/nvme-storage").is_dir() else "/var/tmp/ferry-fastlane"))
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
NO_YES = "nobody has said yes to it yet"                     # handin.rs NO_YES_YET
UNDONE = "the same change was on main before and was taken out again; a person decides if it goes back"
PROGRAMS = {"cargo", "npm", "pnpm", "yarn", "go", "pytest", "make"}


def stamp():
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def week_ago():
    return (datetime.now(timezone.utc) - timedelta(days=7)).strftime("%Y-%m-%dT%H:%M:%SZ")


def run(*cmd, cwd=None, timeout=300, env=None, stdin=None, mixed=False):
    """(exit code, what it said). mixed keeps both streams in the order they were written."""
    try:
        p = subprocess.run([str(c) for c in cmd], cwd=cwd, env=env, stdout=subprocess.PIPE, text=True,
                           stderr=subprocess.STDOUT if mixed else subprocess.PIPE,
                           encoding="utf-8", errors="replace", timeout=timeout, input=stdin)
        return p.returncode, (p.stdout + (p.stderr or "")).strip()
    except subprocess.TimeoutExpired:
        return 124, f"did not finish in {timeout // 60} minutes"
    except OSError as e:
        return 127, str(e)


def read_json(path, default):
    try:
        return json.loads(path.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError):
        return default


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(value, indent=1), encoding="utf-8")
    tmp.replace(path)


def verdict(project, entry, files):
    """Why this hand-in may not land now, or "" when it may. Pure, so it can be tested."""
    yes = entry.get("approval") or {}
    notes = (yes.get("notes") or "").removeprefix("Charon: ").strip()
    if entry.get("status") != "waiting":
        return "done"
    if entry.get("signature") != "valid":
        return "the hand-in's signature does not check out"
    if not yes:
        return entry.get("not_approved") or NO_YES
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


def patch_ids(git, patch):
    """The ids git gives to what each commit of a patch stream changes, whatever its message or parent."""
    return {line.split()[0] for line in git("patch-id", "--stable", stdin=patch)[1].splitlines() if line.strip()}


def landed(git, branch, patch, made_at):
    """"same" when every change of the patch is in main's history, "title" when all its subjects are
    on commits made after the hand-in was (a hand merge that reshaped it, or other work that happens
    to be called the same), else "". An older commit with that subject is another round of the order."""
    text = re.sub(r"\n[ \t]+", " ", patch)
    subjects = [re.sub(r"^\[PATCH[^\]]*\]\s*", "", s).strip() for s in re.findall(r"^Subject: (.+)$", text, re.M)]
    if not subjects:
        return ""
    since = datetime.fromisoformat(re.sub(r"(\.\d{6})\d+", r"\1", made_at).replace("Z", "+00:00")).timestamp()
    rows = [line.split("\t", 1) for line in git("log", "--format=%ct%x09%s", "-n", "5000", f"origin/{branch}")[1].splitlines()]
    newer = {row[1] for row in rows if len(row) == 2 and row[0].isdigit() and int(row[0]) >= since}
    title = "title" if all(s in newer for s in subjects) else ""
    files = sorted({f for pair in re.findall(r"^diff --git a/(.+) b/(.+)$", patch, re.M) for f in pair})
    ours = patch_ids(git, patch)
    if not ours or not files:
        return title
    code, theirs = git("log", "-p", "--no-merges", "-n", "2000", f"origin/{branch}", "--", *files)
    return "same" if code == 0 and ours <= patch_ids(git, theirs) else title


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
    tmp = TEST_TMP
    if tmp.resolve().is_relative_to(ROOT.resolve()) or ROOT.resolve().is_relative_to(tmp.resolve()):
        return None, f"the tests' temp folder {tmp} is not apart from the ferry folder"
    wall = read_only()
    if wall is None:
        return None, "tests cannot be kept out of the live fleet folders here (bwrap does not work)"
    shutil.rmtree(tmp, ignore_errors=True)                 # what a killed pass left behind
    tmp.mkdir(parents=True, exist_ok=True)
    env |= {"PATH": f"{env.get('PATH', '/usr/bin:/bin')}:{Path.home()}/.cargo/bin:{Path.home()}/.local/bin",
            "CARGO_TARGET_DIR": str(COPIES / "_target" / copy.name), "TMPDIR": str(tmp), "CI": "1"}
    try:
        for c in commands:
            words = shlex.split(c)
            if not shutil.which(words[0], path=env["PATH"]):
                return None, f"`{c}` cannot start here: {words[0]} is not installed"
            code, out = run(*wall, *words, cwd=copy, timeout=TEST_SECS, env=env, mixed=True)
            if code == 127:
                return None, f"`{c}` cannot start here: {out[-200:]}"
            if code:
                return c, out[-1500:]
        return "", ""
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def read_only():
    """The words before a test command that make the fleet's live folders read-only to it (bwrap),
    or None where that cannot be done. A test that writes there fails instead of changing them."""
    wall = ["bwrap", "--die-with-parent", "--dev-bind", "/", "/"]
    for name in ("fleet", "comms", "secrets"):
        live = (ROOT / name).resolve()
        if live.is_dir():
            wall += ["--ro-bind", str(live), str(live)]
    return wall if shutil.which("bwrap") and run(*wall, "true")[0] == 0 else None


def ferry(*args, ws):
    return run("ferry", *args, "--workspace", ws, cwd=ws, timeout=600)


def workspaces():
    """project -> its work copy here, from each copy that has a channel and a Forgejo origin."""
    found = {}
    # The shortest name first: a leftover copy made for one order never stands in for the project's own.
    for ws in sorted([*ROOT.glob("repos/*"), *ROOT.glob("*/*/repo")], key=lambda p: len(p.name)):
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


def fresh(git, copy, url):
    """The lane's own copy, up to date with Forgejo: (its main branch, "") or (None, why not)."""
    if not (copy / ".git").exists():
        copy.parent.mkdir(parents=True, exist_ok=True)
        code, out = run("git", "clone", "-q", url, copy, timeout=900)
        if code:
            return None, f"could not copy the project from Forgejo: {out[-160:]}"
    prune = ["--prune"] if copy.is_relative_to(COPIES) else []       # never tidy someone's own work copy
    code, out = git("fetch", "-q", *prune, "origin", timeout=600)
    if code:
        return None, f"could not read Forgejo: {out[-160:]}"
    branch = next((b for b in ("main", "master") if git("rev-parse", "-q", "--verify", f"origin/{b}")[0] == 0), None)
    return branch, "" if branch else "the project has no main on Forgejo"


def holds():
    """The orders a person holds back, or None when the list is there but cannot be read."""
    held = read_json(HOLD, None) if HOLD.exists() else {}
    return held if isinstance(held, dict) else None


def handins(ws):
    code, out = ferry("work", "list", "--json", ws=ws)
    try:
        return json.loads(out[out.index("["):]) if code == 0 else []
    except ValueError:
        return []


def unchanged(project, ws, entry):
    """Whether what was tested may still land: tests take long enough to say no in the meantime."""
    now = next((e for e in handins(ws) if e.get("path") == entry["path"]), {})
    held = holds()
    return (all(now.get(k) == entry.get(k) for k in ("status", "signature", "patch_sha256", "approval"))
            and held is not None and f"{project}/{entry['order']}" not in held and not paused(entry))


def land(project, ws, url, entry, dry):
    """One approved hand-in. Returns (what happened, plain words)."""
    copy, patch = COPIES / project, COPIES / f"{project}.patch"
    body = (Path(entry["path"]) / "handin.patch").read_bytes()
    if hashlib.sha256(body).hexdigest() != entry.get("patch_sha256"):
        return "waits", "its patch is not the one that was approved"
    git = lambda *a, **k: run("git", "-c", "user.name=Ferryman", "-c", "user.email=helpmeagent@agentmail.to",  # noqa: E731
                              "-c", "commit.gpgsign=false", *a, cwd=copy, **k)
    branch, why = fresh(git, copy, url)
    if not branch:
        return "waits", why
    git("am", "--abort")
    git("checkout", "-q", "-f", "--detach", f"origin/{branch}")
    git("clean", "-fdq")
    there = landed(git, branch, body.decode("utf-8", "replace"), entry["created_at"])
    patch.write_bytes(body)                                # what was read above, whatever becomes of the hand-in
    code, out = git("am", "--3way", "--quiet", patch)
    if code:
        clash = ", ".join(git("diff", "--name-only", "--diff-filter=U")[1].splitlines()[:4])
        git("am", "--abort")
        if there == "same":
            return "already there", f"its changes are already on {branch}"
        if there:
            return "waits", f"{branch} has newer work with the same title; a person decides if this is in it"
        if entry["approval"]["at"] < week_ago():
            return "old conflict", f"approved over a week ago and clashes with {branch}{' in ' + clash if clash else ''}; a head decides if it is still wanted"
        if dry:
            return "conflict", clash or "the patch does not fit any more"
        return "conflict", back_to_author(ws, entry, f"{branch} has changed since, and the two clash"
                                          + (f" in {clash}" if clash else "") + f". Redo the change on top of today's {branch} and hand it in again.")
    files = git("diff", "--name-only", f"origin/{branch}", "HEAD")[1].splitlines()
    if not files:
        return "already there", f"its changes are already on {branch}"
    if there:                                              # it still applies, so it is not there now
        return "waits", UNDONE if there == "same" else f"{branch} has newer work with the same title; a person decides if this is in it"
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
    if not unchanged(project, ws, entry):
        return "waits", "its approval changed while its tests ran"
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


def rounds(folder, kind):
    """An order's results or reviews, without Syncthing's conflict copies."""
    found = [read_json(f, {}) for f in folder.glob(f"{kind}*.json") if "sync-conflict" not in f.name]
    return [f for f in found if isinstance(f, dict) and "revision" in f]


def accepted_code(channel, since, until):
    """(order, newest result, its yes) for each order with a commit that was accepted between the two times."""
    start = datetime.fromisoformat(since.replace("Z", "+00:00")).timestamp()
    for folder in (channel / "tasks").glob("*/"):
        try:
            found = accepted_round(folder, start, since, until)
        except Exception as e:                             # raw files: one bad one never hides the rest
            print(f"{stamp()} late: an order's records cannot be read ({type(e).__name__})", flush=True)
            continue
        if found:
            yield folder.name, *found


def accepted_round(folder, start, since, until):
    """(newest result, its yes) of one order when that is code accepted between the two times."""
    reviews = list(folder.glob("review*.json"))
    if not reviews or max(f.stat().st_mtime for f in reviews) < start:
        return None
    results, reviews = rounds(folder, "result"), rounds(folder, "review")
    if not results or not reviews:
        return None
    result = max(results, key=lambda r: r["revision"])
    yes = max(reviews, key=lambda r: (r["revision"], r.get("reviewed_at", "")))
    if not yes.get("accepted") or yes["revision"] != result["revision"] or not since <= yes.get("reviewed_at", "") <= until:
        return None
    if any(read_json(f, {}).get("action") == "kill" for f in folder.glob("interrupt*.json")):
        return None
    body = result.get("payload")
    code = isinstance(body, dict) and (body.get("branch_kept") or re.fullmatch(r"[0-9a-f]{7,40}", str(body.get("ref") or "")))
    return (result, yes) if code else None


def on_main(git, branch, order, result, handin):
    """Whether accepted work reached main, by any road: its commit, the same change, or a commit
    made since it was handed in that names the order (a person's merge)."""
    body = result["payload"]
    head = str(body.get("worktree_head") or body.get("ref") or "")
    if head and git("merge-base", "--is-ancestor", head, f"origin/{branch}")[0] == 0:
        return True
    named = rf"(^|[^A-Za-z0-9_-]){re.escape(order)}([^A-Za-z0-9_-]|$)"      # never o-1-p1 for o-1
    if git("log", "-1", "--format=%h", f"--since={result['submitted_at']}", "-E", f"--grep={named}", f"origin/{branch}")[1].strip():
        return True
    made, patch = read_json(handin / "handin.json", {}), handin / "handin.patch"
    return bool(made.get("created_at") and patch.is_file()
                and landed(git, branch, patch.read_text(encoding="utf-8", errors="replace"), made["created_at"]) == "same")


def why_late(project, body, handin, old):
    """Why accepted work is not on main, in words a person can use. No order names."""
    if project in OWN_WAY:
        return "nobody has merged it"
    if old and old.get("what") == "waits":
        return re.sub(r"[`]", "", old["words"])
    if old and old.get("what") == "old conflict":
        return "it clashes with newer work and a head has to decide"
    if body.get("handin_failed"):
        return "handing it in failed"
    if not handin.is_dir():
        return "it was pushed but nobody merged it" if body.get("pushed") else "it was never handed in"
    return "the merge lane has not taken it"


def round_key(project, order, result, _yes=None):
    return f"{project}/{order}#{result['revision']}"


def channel_of(project, ws):
    """Where this work copy's channel is: its own bridge says so; not every repo is named after it."""
    try:
        return Path(tomllib.loads((ws / ".ferryman" / "bridge.toml").read_text(encoding="utf-8-sig"))["communications"])
    except (OSError, ValueError, KeyError, TypeError):
        return ROOT / "comms" / f"{project}-ferryman"


def late(book, spaces, dry):
    """Tell, once, about code accepted more than a day ago that is not on main: one line per
    project, for orders accepted since this check first ran. A walled or law project hears it in
    its own channel and nowhere else."""
    known = read_json(LATE, None)
    if known is None:
        if not dry:
            write_json(LATE, {"since": stamp(), "checked": "", "told": {}})
        return
    ago = lambda hours: (datetime.now(timezone.utc) - timedelta(hours=hours)).strftime("%Y-%m-%dT%H:%M:%SZ")  # noqa: E731
    if known.get("checked", "") > ago(1) and not dry:
        return
    if not dry:
        known["checked"] = stamp()
        write_json(LATE, known)
    for project, (ws, url) in sorted(spaces.items()):
        try:
            told = late_in(project, ws, url, book, known, ago(24), dry)
        except Exception as e:                             # one project never silences the others
            print(f"{stamp()} late: one project could not be checked ({type(e).__name__})", flush=True)
            continue
        if told and not dry:
            known["told"] |= dict.fromkeys(told, stamp())
            write_json(LATE, known)                        # now, so a later fault cannot tell it twice


def late_in(project, ws, url, book, known, until, dry):
    """One project's line, if it owes one. Returns the rounds that are dealt with."""
    channel = channel_of(project, ws)
    due = [d for d in accepted_code(channel, known["since"], until) if round_key(project, *d) not in known["told"]]
    if not due:
        return []
    own = project in OWN_WAY or any((channel / name).exists() for name in ("WALLED", "ONLY_AGENTS"))
    copy = ws if own else COPIES / project                 # no second copy of private work
    git = lambda *a, **k: run("git", *a, cwd=copy, **k)  # noqa: E731
    branch = fresh(git, copy, url)[0]
    if not branch:
        return []                                          # Forgejo is away: asked again next hour
    reasons, to = {}, ""
    for order, result, yes in due:
        old, handin = book.get(f"{project}/{order}") or {}, channel / "handins" / order
        try:
            if old.get("words") != UNDONE and on_main(git, branch, order, result, handin):
                continue
            why = why_late(project, result["payload"], handin, old)
        except Exception:
            why = "its records cannot be read"
        reasons[why] = reasons.get(why, 0) + 1
        to = next((n for n in (yes.get("reviewer"), result.get("agent")) if n and n != "charon"), to)
    done = [round_key(project, *d) for d in due]
    if not reasons:
        return done
    n = sum(reasons.values())
    top = sorted(reasons.items(), key=lambda r: -r[1])     # a notice takes 1000 characters
    text = (f"{project}: {n} finished change{'s' if n > 1 else ''} approved over a day ago "
            f"{'are' if n > 1 else 'is'} still not in its main code. "
            + "; ".join(f"{c} because {w[:200]}" for w, c in top[:3])
            + (f"; {sum(c for _, c in top[3:])} for other reasons" if top[3:] else "") + ".")
    print(f"{stamp()} late: {'one project that keeps to its own channel' if own else text}", flush=True)
    if dry:
        return []
    if own:
        code, _ = ferry("channel", "send", "--from", "charon", "--to", to or "josh", "--body", text, ws=ws)
    else:
        code, _ = run("ferry", "notify", "send", "--source", "merge-lane", "--subject", f"late-{project}", "--state", stamp()[:10],
                      "--level", "info", "--text", text, cwd=ws)
    if code:
        print(f"{stamp()} late: that could not be sent; tried again in an hour", flush=True)
    return [] if code else done


def main(dry):
    COPIES.mkdir(parents=True, exist_ok=True)
    lock = open(COPIES / "lock", "w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        return                                             # the last pass is still testing
    try:
        tidy(dry)
    except Exception as e:                                 # a stray file there is no reason to merge nothing
        print(f"{stamp()} old join requests could not be tidied ({type(e).__name__})", flush=True)
    hour_ago = (datetime.now(timezone.utc) - timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M:%SZ")
    book, spaces = read_json(STATE, {}), workspaces()
    held = holds()
    if held is None:
        print(f"{stamp()} {HOLD} cannot be read; nothing is merged until it can", flush=True)
        return

    def note(key, seen, what, words, by):
        """Write down what became of a hand-in; a word in the journal only when that changed."""
        old = book.get(key) or {}
        if (what, words) != (old.get("what"), old.get("words")) or dry:
            print(f"{stamp()} {key}: {what}: {words}", flush=True)
        if not dry:
            book[key] = {"seen": seen, "what": what, "words": words, "at": stamp(), "by": by}
            write_json(STATE, book)

    try:
        late(book, spaces, dry)
    except Exception as e:                                 # a warning never stands in the way of merging
        print(f"{stamp()} late: could not be checked ({type(e).__name__})", flush=True)
    for project, (ws, url) in sorted(spaces.items()):
        if project in OWN_WAY:
            continue                                       # never landed here, and never listed here either
        for e in sorted(handins(ws), key=lambda e: e["created_at"]):
            key, seen = f"{project}/{e['order']}", f"{e['created_at']}|{(e.get('approval') or {}).get('at')}"
            old = book.get(key) or {}
            if old.get("seen") == seen and old.get("what") != "waits":
                continue                                   # settled: landed, there already, or sent back
            by = (e.get("approval") or {}).get("by", "")
            why = verdict(project, e, []) or (f"held: {held[key]}" if key in held else "")
            if why in ("done", NO_YES):
                continue                                   # nothing was approved, so nothing is owed
            if why:
                if (old.get("seen"), old.get("words")) != (seen, why) or dry:
                    note(key, seen, "waits", why, by)
                continue
            if old.get("seen") == seen and old.get("words", "").startswith("held: "):
                old = {}                                   # let go: tried now, not in an hour
            if old.get("seen") == seen and old.get("at", "") > hour_ago and not dry:
                continue                                   # testing the same wait every pass would never end
            if shutil.disk_usage(COPIES).free < 20 * 2**30:
                print(f"{stamp()} under 20 GB free; nothing is merged until there is room", flush=True)
                return
            try:
                what, words = ("waits", "paused") if paused(e) else land(project, ws, url, e, dry)
            except Exception as fault:                     # one bad hand-in never stops the ones after it
                what, words = "waits", f"the lane could not read it: {type(fault).__name__}: {str(fault)[:120]}"
            note(key, seen, what, words, by)


if __name__ == "__main__":
    main("--dry" in sys.argv)
