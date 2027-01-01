#!/usr/bin/env python3
"""Engine-neutral fleet guard: the RULES.md checks enforced at the git/gh layer,
so they apply no matter which AI engine typed the command. Mirrors the
Claude-only checks in ~/.claude/hooks/fleet-guard.py (push target, PR/auth
commands, AI commit trailers) and adds the shindevlin-outside-hone check.

Does NOT cover the sibling-folder and .env-into-_project checks from the
Claude hook: those need the tool call's cwd and file content, which only an
engine's own pre-tool-use hook sees. Each engine still needs that installed
per seat.
"""
import re
import subprocess
import sys

AI_TRAILER_RX = re.compile(r"co-authored-by|generated with claude", re.I)
GITHUB_RX = re.compile(r"github\.com", re.I)
SHINDEVLIN_RX = re.compile(r"shindevlin", re.I)
WRITE_METHOD_RX = re.compile(r"(?:^|\s)-X\s*(POST|PATCH|PUT|DELETE)\b", re.I)


def is_github_remote(remote_url):
    return bool(GITHUB_RX.search(remote_url))


def is_hone_project(remote_url, toplevel):
    return bool(re.search(r"/hone(\.git)?$", remote_url)) or toplevel.rstrip("/\\").lower().endswith("hone")


def check_push(remote_url, toplevel):
    """Returns a deny reason, or None if the push may proceed."""
    if is_github_remote(remote_url):
        return "RULES.md: push only to Forgejo. Never push to GitHub."
    if SHINDEVLIN_RX.search(remote_url) and not is_hone_project(remote_url, toplevel):
        return "SYSTEMDIRECTIVES.md: no project but hone ever resolves to shindevlin."
    return None


def check_commit_trailers(commit_messages):
    for msg in commit_messages:
        if AI_TRAILER_RX.search(msg):
            return "RULES.md: no Co-Authored-By / AI trailers on commits."
    return None


def check_gh_command(argv, whoami):
    """argv: the words after 'gh' (e.g. ['pr', 'create']). whoami: cached
    `gh api /user` login, fetched by the caller at most once per push/session."""
    joined = " ".join(argv)
    if re.fullmatch(r"pr\s+(create|merge).*", joined, re.I):
        return "RULES.md: PRs happen on Forgejo, never on GitHub."
    if re.fullmatch(r"auth\s+switch.*", joined, re.I):
        return "RULES.md: never run gh auth switch."
    if argv[:1] == ["api"] and WRITE_METHOD_RX.search(" " + joined):
        if whoami and SHINDEVLIN_RX.search(whoami):
            return "SYSTEMDIRECTIVES.md: shindevlin may not write outside hone."
    return None


def _git(args, cwd=None):
    return subprocess.run(
        ["git"] + args, cwd=cwd, capture_output=True, text=True, check=False
    ).stdout.strip()


def pre_push_main(args):
    """Git pre-push hook entry point. args: [<remote-name>, <remote-url>].
    Stdin lines: <local-ref> <local-sha1> <remote-ref> <remote-sha1>."""
    if len(args) < 2:
        return 0
    remote_url = args[1]
    toplevel = _git(["rev-parse", "--show-toplevel"]) or ""

    reason = check_push(remote_url, toplevel)
    if reason:
        print(f"fleet_guard: {reason}", file=sys.stderr)
        return 1

    messages = []
    for line in sys.stdin:
        parts = line.split()
        if len(parts) != 4:
            continue
        _, local_sha, _, remote_sha = parts
        zero = "0" * 40
        if local_sha == zero:
            continue
        rng = f"{remote_sha}..{local_sha}" if remote_sha != zero else local_sha
        log = _git(["log", "--format=%B%x00", rng])
        messages.extend(m for m in log.split("\x00") if m.strip())

    reason = check_commit_trailers(messages)
    if reason:
        print(f"fleet_guard: {reason}", file=sys.stderr)
        return 1
    return 0


def commit_msg_main(path):
    """Git commit-msg hook entry point. Arg: the file holding the message."""
    try:
        msg = open(path, encoding="utf-8", errors="replace").read()
    except OSError as exc:
        print(f"fleet_guard: cannot read {path}: {exc}", file=sys.stderr)
        return 1
    reason = check_commit_trailers([msg])
    if reason:
        print(f"fleet_guard: {reason}", file=sys.stderr)
        return 1
    return 0


def main(argv):
    """argv: --hook <name> [hook args...]. Git passes the hook args through the
    wrappers in scripts/githooks."""
    if len(argv) >= 2 and argv[0] == "--hook":
        hook, rest = argv[1], argv[2:]
        if hook == "commit-msg":
            return commit_msg_main(rest[0]) if rest else 0
        if hook == "pre-push":
            return pre_push_main(rest)
        print(f"fleet_guard: unknown hook {hook}", file=sys.stderr)
        return 1
    print("usage: fleet_guard.py --hook <pre-push|commit-msg> [args]", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
