"""patch.py STEWARD_PY OUT: add the inbox to steward.py. Fails, changing nothing, if any
place it expects is not there exactly once. Approve buttons in the old chat are untouched."""
import sys

src = open(sys.argv[1], encoding="utf-8").read()
EDITS = [
    # One decision at a time across processes: a tap (steward-web) against an inbox answer (ctl).
    ('def decide(path, verdict):\n',
     'def decide(path, verdict):\n'
     '    import fcntl\n'
     '    os.makedirs(VAR, exist_ok=True)\n'
     '    with open(os.path.join(VAR, "decide.lock"), "a") as lock:\n'
     '        fcntl.flock(lock, fcntl.LOCK_EX)\n'
     '        return _decide(path, verdict)\n\n\n'
     'def _decide(path, verdict):\n'),
    ('    raise SystemExit(f"unknown command {cmd}; try: sudo steward-ctl help")\n',
     '    if cmd in ("inbox", "inbox-answer"):\n'
     '        if role not in ("admin", "ops"):\n'
     '            raise SystemExit("only ops carries inbox answers")\n'
     '        import importlib.util\n'
     '        spec = importlib.util.spec_from_file_location(\n'
     '            "steward_inbox", os.path.join(os.path.dirname(os.path.abspath(__file__)), "inbox.py"))\n'
     '        inbox = importlib.util.module_from_spec(spec)\n'
     '        spec.loader.exec_module(inbox)\n'
     '        return inbox.ctl(sys.modules[__name__], cmd)\n'
     '    raise SystemExit(f"unknown command {cmd}; try: sudo steward-ctl help")\n'),
]
for old, new in EDITS:
    if src.count(old) != 1:
        sys.exit(f"steward.py is not the version this expects: {old.strip()!r} x{src.count(old)}")
    src = src.replace(old, new)
compile(src, "steward.py", "exec")
open(sys.argv[2], "w", encoding="utf-8", newline="\n").write(src)
