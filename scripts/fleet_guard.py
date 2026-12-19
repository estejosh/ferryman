#!/usr/bin/env python3
"""Fleet guard: refuse the RULES.md mistakes Josh keeps correcting by hand.

One engine-neutral script (RULES.md, "Git and credentials"):
  Claude hook:  PreToolUse on Bash; reads the hook JSON on stdin, exits 2 to block.
  Any engine:   python fleet_guard.py --command "git push github main" [--cwd DIR]
                exit 0 = allowed, exit 2 = refused (reason on stderr).
  Install:      python fleet_guard.py --install   (copies to ~/.claude/hooks and wires settings.json)
"""
import json, os, re, shlex, shutil, subprocess, sys

PUSH = re.compile(r"\bgit\b[^|;&]*\bpush\b")
COMMIT = re.compile(r"\bgit\b[^|;&]*\bcommit\b")
GH_WRITE = re.compile(r"\bgh\s+api\b.*(?:-X\s*|--method[ =])(?:POST|PUT|PATCH|DELETE)|\bgh\s+api\b.*\s-[fF]\s", re.I)
AI_TRAILER = re.compile(r"co-authored-by:|generated with \[?claude|noreply@anthropic\.com", re.I)


def github_login(cwd):
    """The gh identity, one /user call. None when gh is missing or fails."""
    try:
        out = subprocess.run(["gh", "api", "user", "--jq", ".login"], cwd=cwd or None,
                             capture_output=True, text=True, timeout=10)
        return out.stdout.strip() or None
    except Exception:
        return None


def remote_url(name, cwd):
    try:
        return subprocess.run(["git", "remote", "get-url", name], cwd=cwd or None,
                              capture_output=True, text=True, timeout=5).stdout.strip()
    except Exception:
        return ""


def check(cmd, cwd="", login=github_login, url=remote_url):
    """Return a refusal reason, or None when the command is fine."""
    if re.search(r"\bgh\s+auth\s+switch\b", cmd):
        return "Never run gh auth switch (RULES.md, Git and credentials)."
    if re.search(r"\bgh\s+pr\s+(create|merge|close|review|comment)\b", cmd):
        return "No pull requests on GitHub: PRs and merges happen on Forgejo (RULES.md)."
    if COMMIT.search(cmd) and AI_TRAILER.search(cmd):
        return "No Co-Authored-By or AI trailers on commits (RULES.md)."
    push = PUSH.search(cmd)
    if push:
        try:
            words = shlex.split(cmd[push.end():], posix=True)
        except ValueError:
            words = cmd[push.end():].split()
        args = [w for w in words if not w.startswith("-")]
        target = args[0] if args else "origin"  # bare `git push` goes to origin
        if "github.com" in target or target == "github" or "github.com" in url(target, cwd):
            return "Never push to GitHub: push only to Forgejo (origin). A relay copies it (RULES.md)."
    if push or GH_WRITE.search(cmd):
        if (login(cwd) or "").lower() == "shindevlin" and "hone" not in cwd.lower().replace("\\", "/").split("/"):
            return "gh is signed in as shindevlin, whose account is for Hone only; refusing outside Hone."
    return None


def hook(stdin):
    data = json.load(stdin)
    if data.get("tool_name") != "Bash":
        return 0
    cmd = (data.get("tool_input") or {}).get("command", "")
    why = check(cmd, data.get("cwd", ""))
    if why:
        print("fleet-guard: " + why, file=sys.stderr)
        return 2
    return 0


def install():
    home = os.path.expanduser("~/.claude")
    dest = os.path.join(home, "hooks", "fleet-guard.py")
    os.makedirs(os.path.dirname(dest), exist_ok=True)
    shutil.copyfile(os.path.abspath(__file__), dest)
    path = os.path.join(home, "settings.json")
    cfg = json.load(open(path, encoding="utf-8")) if os.path.exists(path) else {}
    entry = {"type": "command", "command": f'python "{dest.replace(os.sep, "/")}"', "timeout": 15}
    pre = cfg.setdefault("hooks", {}).setdefault("PreToolUse", [])
    if not any(h.get("command") == entry["command"] for g in pre for h in g.get("hooks", [])):
        pre.append({"matcher": "Bash", "hooks": [entry]})
        if os.path.exists(path):
            shutil.copyfile(path, path + ".bak-fleet-guard")
        json.dump(cfg, open(path, "w", encoding="utf-8"), indent=2)
    print("installed", dest)
    return 0


def main(argv):
    if "--install" in argv:
        return install()
    if "--command" in argv:
        i = argv.index("--command")
        cwd = argv[argv.index("--cwd") + 1] if "--cwd" in argv else os.getcwd()
        why = check(argv[i + 1], cwd)
        if why:
            print("fleet-guard: " + why, file=sys.stderr)
            return 2
        return 0
    return hook(sys.stdin)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
