"""Thin client of Ferryman's GPU lane (`ferry gpu ...`). The old doors call this; the lane decides."""
import json, os, re, subprocess

FERRY = os.environ.get("FERRY_BIN", "ferry")

def lane_priority(n):
    """Old doors: lower number sooner. Lane: higher number first. Same order, negated."""
    return -int(n)

def _ferry(*a):
    return subprocess.run([FERRY, "gpu", *a], capture_output=True, text=True)

def status():
    r = _ferry("status", "--json")
    if r.returncode: raise RuntimeError("ferry gpu status failed: " + r.stderr.strip())
    return json.loads(r.stdout)

def in_line(tenant, st):
    """True if `tenant` already holds or waits. Grant ids are <tenant>-<pid>-<n>."""
    rx = re.compile(r"^%s-\d+-\d+$" % re.escape(tenant))
    return any(rx.match(row["id"]) for row in st["rows"])

def others_waiting(me, st, than=None):
    """Waiters that are not `me` (and, with `than`, more urgent than old-style priority `than`)."""
    mine = re.compile(r"^%s-\d+-\d+$" % re.escape(me)) if me else None
    return [r for r in st["rows"] if not r["holder"] and not (mine and mine.match(r["id"]))
            and (than is None or r["effective"] > lane_priority(than))]

def run_args(tenant, prio, wait, cmd):
    a = ["run", "--tenant", tenant, "--priority=%d" % lane_priority(prio)]
    if wait is not None: a += ["--wait", str(int(wait))]
    return [FERRY, "gpu", *a, "--", *cmd]

def timed_out(stderr): return "timed out waiting for the gpu lane" in stderr

def acquire(tenant, prio, wait=None, pid=None):
    """Block until the lane grants the card; return the grant id, or None if `wait` ran out."""
    a = ["acquire", "--tenant", tenant, "--priority=%d" % lane_priority(prio), "--pid", str(pid or os.getpid())]
    if wait: a += ["--wait", str(int(wait))]
    r = _ferry(*a)
    if r.returncode:
        if timed_out(r.stderr): return None
        raise RuntimeError("ferry gpu acquire failed: " + r.stderr.strip())
    return r.stdout.strip().splitlines()[-1]

def release(grant):
    _ferry("release", grant)
