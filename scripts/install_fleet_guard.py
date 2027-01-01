#!/usr/bin/env python3
"""Install the fleet guard on this machine's Claude seats, and on this checkout's git.

Engine-neutral by design: the git hooks (scripts/githooks) catch every engine,
because git runs them whoever typed the command; the Claude seat hook catches a
tool call before it runs. This installs both, on the machine it is run on --
item (1) of the Hookify order has to be run on each machine, there is no way to
write another machine's seats from here. The seat hook itself ships in this
repo at scripts/hooks/fleet-guard.py, so every machine installs the same one.

  python3 scripts/install_fleet_guard.py            # say what would change
  python3 scripts/install_fleet_guard.py --apply    # change it
"""
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

HOOK_NAME = "fleet-guard.py"
MATCHER = "Bash"


def seat_dirs(home):
    """Claude seats on this machine: ~/.claude plus any ~/.claude-<seat>."""
    home = Path(home)
    seats = [home / ".claude"] + sorted(home.glob(".claude-*"))
    return [s for s in seats if s.is_dir()]


def plan_seat_settings(settings, hook_cmd):
    """Returns (new_settings, changed). Adds one PreToolUse Bash hook entry for
    hook_cmd if no entry already runs it. Never removes or rewrites anything else."""
    new = json.loads(json.dumps(settings))
    hooks = new.setdefault("hooks", {})
    entries = hooks.setdefault("PreToolUse", [])
    for entry in entries:
        for h in entry.get("hooks", []):
            if hook_cmd in str(h.get("command", "")):
                return new, False
    entries.append({"matcher": MATCHER, "hooks": [{"type": "command", "command": hook_cmd}]})
    return new, True


def read_settings(path):
    if not path.exists():
        return {}
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise SystemExit(f"install_fleet_guard: {path} is not readable JSON: {exc}")


def install(repo_root, home, apply_changes):
    """Returns the list of lines describing what changed (or would change)."""
    changes = []
    source = Path(repo_root) / "scripts" / "hooks" / HOOK_NAME
    if not source.is_file():
        raise SystemExit(
            f"install_fleet_guard: {source} is missing -- the seat hook ships in this repo. "
            "Nothing was changed; a settings entry pointing at no file is worse than none."
        )
    for seat in seat_dirs(home):
        target = seat / "hooks" / HOOK_NAME
        if not (target.is_file() and target.read_bytes() == source.read_bytes()):
            changes.append(f"copy {source} -> {target}")
            if apply_changes:
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(source, target)
        settings_path = seat / "settings.json"
        settings = read_settings(settings_path)
        hook_cmd = f'python3 "{target}"'
        new, changed = plan_seat_settings(settings, hook_cmd)
        if changed:
            changes.append(f"add PreToolUse hook entry to {settings_path}")
            if apply_changes:
                settings_path.write_text(json.dumps(new, indent=2) + "\n", encoding="utf-8")
    current = subprocess.run(
        ["git", "-C", str(repo_root), "config", "--get", "core.hooksPath"],
        capture_output=True, text=True, check=False,
    ).stdout.strip()
    if current != "scripts/githooks":
        changes.append(f"set core.hooksPath=scripts/githooks in {repo_root} (was {current or 'unset'})")
        if apply_changes:
            subprocess.run(
                ["git", "-C", str(repo_root), "config", "core.hooksPath", "scripts/githooks"],
                check=True,
            )
    return changes


if __name__ == "__main__":
    apply_changes = "--apply" in sys.argv[1:]
    root = subprocess.run(
        ["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True, check=False
    ).stdout.strip() or "."
    lines = install(root, os.path.expanduser("~"), apply_changes)
    if not lines:
        print("install_fleet_guard: already installed, nothing to do")
    else:
        for line in lines:
            print(("applied: " if apply_changes else "would: ") + line)
        if not apply_changes:
            print("re-run with --apply to make these changes")
