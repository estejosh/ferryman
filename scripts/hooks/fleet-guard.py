#!/usr/bin/env python3
import glob, json, os, re, sys

HARD_RULES = [
    ("sibling-folder", "warn", re.compile(r"ferry[\\/](?:repos|work)[\\/]([A-Za-z0-9_.-]+)")),
]

ORDER_ID_RX = re.compile(r"ferryman-order-(.+?)-\d+-\d+$")
TAG_RX = re.compile(r"\[([A-Za-z0-9_.-]+)\]")
FERRY_ROOT_RX = re.compile(r"^(.*?[\\/]ferry)[\\/](?:repos|work)[\\/]")


def order_projects(cwd, rx):
    """Projects this run is allowed to touch: the one its checkout/worktree sits in,
    plus the one(s) the order it is working actually names. An order filed in one
    channel can be work on another project ("[custodly] chore: ..."), and nothing
    else tells the run which; an unidentified run gets no extra projects."""
    allowed = set()
    c = rx.search(cwd)
    if c:
        allowed.add(c.group(1).lower())
    tmp = os.environ.get("TMPDIR") or os.environ.get("TMP") or ""
    oid = ORDER_ID_RX.search(tmp.rstrip("\\/"))
    root = FERRY_ROOT_RX.match(cwd)
    if not (oid and root):
        return allowed
    for path in glob.glob(os.path.join(root.group(1), "comms", "*", "tasks", oid.group(1), "order.json")):
        try:
            with open(path) as fh:
                order = json.load(fh)
        except Exception:
            continue
        if order.get("project_id"):
            allowed.add(str(order["project_id"]).lower())
        task = (order.get("payload") or {}).get("task") or ""
        allowed.update(t.lower() for t in TAG_RX.findall(task.split("\n", 1)[0]))
    return allowed


def out(decision, reason, event):
    if event == "pretooluse":
        print(json.dumps({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": decision,
                "permissionDecisionReason": reason,
            }
        }))
    else:
        print(json.dumps({"systemMessage": reason}))
    sys.exit(0)

def main():
    event = sys.argv[1] if len(sys.argv) > 1 else "pretooluse"
    try:
        data = json.load(sys.stdin)
    except Exception:
        return
    tool = data.get("tool_name", "")
    ti = data.get("tool_input", {}) or {}
    cmd = ti.get("command", "") or ""
    path = ti.get("file_path", "") or ""
    text = ti.get("new_text") or ti.get("content") or ""

    # GitHub instead of Forgejo
    if tool == "Bash":
        if re.search(r"\bgit\s+push\b", cmd) and "github" in cmd.lower() and "forgejo" not in cmd.lower():
            return out("deny", "RULES.md: push only to Forgejo. Never push to GitHub.", event)
        if re.search(r"\bgh\s+pr\s+(create|merge)\b", cmd):
            return out("deny", "RULES.md: PRs happen on Forgejo, never on GitHub.", event)
        if re.search(r"\bgh\s+auth\s+switch\b", cmd):
            return out("deny", "RULES.md: never run gh auth switch.", event)
        if re.search(r"\bgit\s+commit\b", cmd) and re.search(r"co-authored-by|generated with claude", cmd, re.I):
            return out("deny", "RULES.md: no Co-Authored-By / AI trailers on commits.", event)

    # .env content into _project/_history
    if tool in ("Write", "Edit", "MultiEdit") and re.search(r"_project|_history", path, re.I):
        if re.search(r"(API_KEY|SECRET|TOKEN|PASSWORD)\s*[=:]", text, re.I):
            return out("deny", "RULES.md: never write .env/secret contents into _project or _history.", event)

    # sibling product folder touch: only the project(s) of the order being worked are ours
    if tool in ("Read", "Write", "Edit", "MultiEdit", "Bash"):
        hay = path or cmd
        for name, action, rx in HARD_RULES:
            m = rx.search(hay)
            if m:
                if m.group(1).lower() in order_projects(data.get("cwd", "") or "", rx):
                    continue
                return out("ask", f"Touching another project's folder ({m.group(1)}). Confirm this is intended.", event)

if __name__ == "__main__":
    main()
