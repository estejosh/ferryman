#!/usr/bin/env python3
"""Ferryman self-healing on grouchly, run by n8n (order lead-keepalive-1203, Josh 3 Dec).

  selfheal.py keepalive   every 5 min: worker up, every project's lead fresh, else restart once, then hand over
  selfheal.py watchdog    every 15 min: disk (warn 85, sweep 92, pause 95) and engine credit
  selfheal.py deploy      every 10 min: Forgejo main past the installed build -> build, test, install between jobs
  selfheal.py status      print the state file

Every notice goes through `ferry notify` and is sent once per change of state, never repeated.
Same file on beastly: X:\\ferry\\tools\\selfheal\\selfheal.py (beastly has its own beastly.py).
"""
import fcntl, glob, json, os, shutil, subprocess, sys, time, urllib.request
from datetime import datetime, timedelta, timezone

ROOT = "/mnt/nvme-storage/repos/ferry"
HOME = os.path.expanduser("~")
FERRY = f"{HOME}/.local/bin/ferry"
STATE_DIR = f"{HOME}/.local/state/ferry-selfheal"
LOG = f"{STATE_DIR}/selfheal.log"
ENV_FILE = f"{ROOT}/service/worker.env"
WORKER = "ferryman-worker.service"
CHARON = "charon.service"
CONCIERGE = "concierge.service"
LOCAL_ID = "ichabod-grouchly-swarm"  # Crane; Charon signs as this too (AGENTS.md)
MACHINE = "grouchly"
CGROUP = f"/sys/fs/cgroup/user.slice/user-{os.getuid()}.slice/user@{os.getuid()}.service/app.slice/{WORKER}/cgroup.procs"

LEAD_STALE_MIN = 15      # heartbeat older than this: restart the worker once
LEAD_GRACE_MIN = 10      # still silent this long after the restart: hand the lead over
LEAD_BUSY_MAX_MIN = 60   # a worker that is busy (logging) but never refreshes the lead: hand over anyway
REMOTE_SILENT_MIN = 25   # a lead on another machine, silent and absent: take it here
PRESENCE_ABSENT_S = 3600

DISKS = ["/", "/mnt/nvme-storage", "/mnt/hone-storage"]  # all three (Josh, 22 Dec)
# Delete a copy once MEGA holds it verified (Josh, 7 Dec, question 253: yes). The
# upload and the check always come first.
OFFLOAD_DELETE = True

BUILD_DIR = f"{ROOT}/tmp/selfheal-deploy/ferryman"
DEPLOY_TMP = "/mnt/nvme-storage/ferrytest-tmp/selfheal-deploy"
CARGO_TARGET = f"{ROOT}/tmp/cargo-target/ferryman"
DEPLOY_RECORD = f"{ROOT}/fleet/deploy/{MACHINE}.json"


# -- plumbing ---------------------------------------------------------------------------

def now():
    return datetime.now(timezone.utc)


def log(msg):
    os.makedirs(STATE_DIR, exist_ok=True)
    line = f"{now():%Y-%m-%dT%H:%M:%SZ} {msg}"
    print(line)
    with open(LOG, "a") as f:
        f.write(line + "\n")


def state_path(cmd):
    return f"{STATE_DIR}/state-{'deploy' if cmd == 'deploy-run' else cmd}.json"


def load_state(cmd):
    try:
        with open(state_path(cmd)) as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


def save_state(cmd, st):
    tmp = state_path(cmd) + ".tmp"
    with open(tmp, "w") as f:
        json.dump(st, f, indent=1, default=str)
    os.replace(tmp, state_path(cmd))


def run(*cmd, cwd=None, timeout=120, env=None):
    try:
        p = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=timeout, env=env)
        return p.returncode, (p.stdout or "") + (p.stderr or "")
    except (OSError, subprocess.TimeoutExpired) as e:
        return 1, str(e)


def notify(st, subject, state, text, level="act"):
    """One notice per change of state for a subject: a repeat of the same state is dropped."""
    sent = st.setdefault("notified", {})
    if sent.get(subject) == state:
        return
    code, out = run(FERRY, "notify", "send", "--source", "selfheal", "--subject", subject,
                    "--state", state, "--level", level, "--text", text, cwd=f"{ROOT}/repos/ferryman")
    log(f"notify {subject}={state} ({'ok' if code == 0 else 'FAILED: ' + out.strip()[:200]}): {text}")
    if code == 0:
        sent[subject] = state


def unit_active(unit):
    return run("systemctl", "--user", "is-active", unit)[1].strip() == "active"


def parse_ts(s):
    return datetime.fromisoformat(s.replace("Z", "+00:00"))


def read_json(path):
    try:
        with open(path) as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def env_value(name):
    """A value from the worker's env file, never printed or logged."""
    try:
        with open(ENV_FILE) as f:
            for line in f:
                k, _, v = line.strip().partition("=")
                if k == name:
                    return v.strip().strip('"').strip("'")
    except OSError:
        pass
    return None


# -- keepalive ---------------------------------------------------------------------------

def holder(channel):
    best = None
    for p in glob.glob(f"{channel}/marvin/holding.*.json"):
        h = read_json(p)
        if h and h.get("touched_at") and (best is None or parse_ts(h["touched_at"]) > parse_ts(best["touched_at"])):
            best = h
    return best


def presence_age_s(channel, agent):
    ages = []
    for p in glob.glob(f"{channel}/presence/{agent}.json"):
        pr = read_json(p)
        if pr and pr.get("seen_at"):
            ages.append((now() - parse_ts(pr["seen_at"])).total_seconds())
    return min(ages) if ages else None


def worker_logged_within(minutes):
    code, out = run("journalctl", "--user", "-u", WORKER, "--since", f"-{minutes}min", "-q", "-o", "cat", "--no-pager")
    return code == 0 and bool(out.strip())


def workspace(project):
    code, out = run(FERRY, "where", project, cwd=ROOT)
    first = out.strip().splitlines()[0] if out.strip() else ""
    return first if code == 0 and first.startswith("/") else None


def take_lead(st, project, old, why):
    ws = workspace(project)
    if not ws:
        log(f"lead {project}: no workspace found, cannot take over")
        return False
    code, out = run(FERRY, "marvin", "take", "--workspace", ws, "--agent", LOCAL_ID, "--force", "--note", why, cwd=ws)
    log(f"lead {project}: take as {LOCAL_ID}: {'ok' if code == 0 else 'FAILED'} {out.strip()[:300]}")
    return code == 0


def keepalive(st):
    try:  # beastly, its dashboard and the connectors, seen from here (beastly_watch.py, 11 Dec)
        import beastly_watch
        beastly_watch.check(st, lambda s, state, text, lvl: notify(st, s, state, text, level=lvl), now())
    except Exception as e:
        log(f"beastly watch failed: {e}")
    if not unit_active(WORKER):
        code, out = run("systemctl", "--user", "start", WORKER)
        ok = unit_active(WORKER)
        log(f"worker was down; start: {'ok' if ok else 'FAILED ' + out.strip()[:200]}")
        notify(st, "grouchly worker", "restarted" if ok else "down",
               "Crane's worker on grouchly was down; selfheal started it." if ok
               else "Crane's worker on grouchly is down and would not start.")
    else:
        st.setdefault("notified", {}).pop("grouchly worker", None)

    leads = st.setdefault("leads", {})
    restarted_this_run = False
    for channel in sorted(glob.glob(f"{ROOT}/comms/*-ferryman")):
        project = os.path.basename(channel)[: -len("-ferryman")]
        h = holder(channel)
        if not h:
            continue
        agent = h["agent"]
        quiet = (now() - parse_ts(h["touched_at"])).total_seconds() / 60
        ep = leads.get(project, {})
        if quiet < LEAD_STALE_MIN:
            if ep:
                log(f"lead {project}: {agent} fresh again ({quiet:.0f} min)")
            leads.pop(project, None)
            st.setdefault("notified", {}).pop(f"lead {project}", None)
            continue
        if ep.get("handed_over"):
            continue  # one hand-over per silence; the notice already went out
        if agent == LOCAL_ID:
            busy = worker_logged_within(LEAD_STALE_MIN)
            if "restarted_at" not in ep and busy and quiet < LEAD_BUSY_MAX_MIN:
                log(f"lead {project}: {agent} silent {quiet:.0f} min, worker busy (logging); not restarting it mid-order")
                continue
            if "restarted_at" not in ep and not busy:
                if not restarted_this_run:
                    code, out = run("systemctl", "--user", "restart", WORKER, timeout=300)
                    restarted_this_run = True
                    log(f"lead {project}: {agent} silent {quiet:.0f} min; restarted the worker ({'ok' if code == 0 else out.strip()[:200]})")
                ep["restarted_at"] = now().isoformat()
                leads[project] = ep
                continue
            if "restarted_at" in ep and (now() - parse_ts(ep["restarted_at"])).total_seconds() < LEAD_GRACE_MIN * 60:
                continue
            # Still silent after a restart. Charon (head.grouchly, same key) carries the lead if alive.
            if unit_active(CHARON):
                why = f"selfheal: Crane's lead silent {quiet:.0f} min ({'after a restart' if 'restarted_at' in ep else 'worker busy'}); Charon carries the lead"
                if take_lead(st, project, agent, why):
                    ep["handed_over"] = "charon"
                    notify(st, f"lead {project}", "charon",
                           f"{project}: Crane's lead went silent ({quiet:.0f} min); Charon now carries the lead.", level="info")
            else:
                ep["handed_over"] = "none"
                notify(st, f"lead {project}", "no-standby",
                       f"{project}: Crane silent {quiet:.0f} min after a restart and Charon is down; nobody leads. Ichabod on beastly is the next standby (no remote takeover path yet).",
                       level="urgent")
            leads[project] = ep
        else:
            # Lead on another machine (or a retired name). Take it here once it is silent and absent.
            age = presence_age_s(channel, agent)
            if age is not None and age < PRESENCE_ABSENT_S:
                continue  # its worker is still seen; it will refresh the lead itself
            if quiet < REMOTE_SILENT_MIN or not unit_active(WORKER):
                continue
            why = f"selfheal: {agent} silent {quiet / 60:.1f} h and absent; Crane takes the lead"
            ok = take_lead(st, project, agent, why)
            ep["handed_over"] = LOCAL_ID if ok else "failed"
            leads[project] = ep
            notify(st, f"lead {project}", "crane" if ok else "takeover-failed",
                   f"{project}: lead {agent} silent {quiet / 60:.1f} h; " +
                   ("Crane on grouchly took the lead." if ok else "Crane could not take it (see ~/.local/state/ferry-selfheal/selfheal.log)."))


# -- watchdog -------------------------------------------------------------------------------

def _ls(d):
    try:
        return os.listdir(d)
    except OSError:
        return []


def sweep(builds=False, disk=None):
    """Version 25 safety sweep: scratch entries untouched for 2 days and not open by any process.

    The rules live in tools/cleanup/sweep_scratch.sh and nowhere else. This used to carry
    its own copy with its own idea of what was scratch - it walked the top of `tmp/`, so it
    would have deleted log files, `advtmp` and `backup`, which the order puts off limits -
    and a second definition of "safe to delete" is a second chance to get it wrong.
    """
    script = f"{ROOT}/tools/cleanup/sweep_scratch.sh"
    # Over 90% (Josh, q210): build folders go too (cargo targets), whatever their age.
    # Scratch on nvme: when /tmp (a quota'd tmpfs) is full the script's own here-documents
    # failed and nothing was swept (8 Dec).
    os.makedirs(DEPLOY_TMP, exist_ok=True)
    # Build folders go only from the disk that is full (22 Dec: they now live on the nvme, and a
    # full / must not empty the nvme's caches every 15 minutes).
    code, out = run("bash", script, *(["--builds"] if builds else []), timeout=3600,
                    env=dict(os.environ, TMPDIR=DEPLOY_TMP, **({"SWEEP_DISK": disk} if disk and disk != "/tmp" else {})))
    # The script reports its own total ("freed N entry/entries, 1.2G"); taking it from the
    # report is the only reading that stays true after the entries are gone.
    freed = 0
    for line in out.splitlines():
        if line.startswith("freed "):
            freed = _bytes(line.split()[-1])  # "freed 3 entry/entries, 1.2G": the size is last
    removed = [line.split("  ", 1)[1] for line in out.splitlines() if line.startswith("deleted ") and "  " in line]
    log(f"sweep: exit {code}: {out.strip().splitlines()[-1] if out.strip() else 'no output'}")
    tcode, tout = run(sys.executable, f"{ROOT}/tools/cleanup/sweep_tmp.py", "--delete", timeout=1800)
    log(f"sweep /tmp: exit {tcode}: {tout.strip().splitlines()[-1] if tout.strip() else 'no output'}")
    return freed, removed


def _bytes(size):
    """`1.2G`, `812K`, `42` - the size numfmt prints - as a number of bytes."""
    units = {"K": 1 << 10, "M": 1 << 20, "G": 1 << 30, "T": 1 << 40}
    try:
        if size and size[-1] in units:
            return int(float(size[:-1]) * units[size[-1]])
        return int(size)
    except ValueError:
        return 0


def tmp_quota_pct():
    """/tmp is a tmpfs mounted with usrquota but no per-user limit is set (tmp.mount, 3 Dec),
    so the agent user's cap is the tmpfs itself: report how full it is."""
    try:
        return disk_pct("/tmp")
    except OSError:
        return None


def disk_pct(path):
    u = shutil.disk_usage(path)
    return 100.0 * u.used / (u.used + u.free)  # as df counts it: root-reserved blocks are not free


PAUSE_MARKER = f"{HOME}/.local/state/ferryman/paused"  # what `ferry pause` writes (governor::pause_marker)
AUTO_RESUME_S = 30 * 60


def auto_pause(st, why):
    """Every automated pause says it is automated, why, and when it ends: it starts with "auto:"."""
    reason = f"auto: selfheal, {why}; resumes by {now() + timedelta(seconds=AUTO_RESUME_S):%H:%M} UTC"
    code, out = run(FERRY, "pause", "--reason", reason, cwd=ROOT)
    log(f"ferry pause ({'ok' if code == 0 else out.strip()[:200]}): {reason}")
    st["paused_for_disk"] = True


def lift_auto_pause(st, cause_gone):
    """Lift an automated ("auto:") pause when its cause is gone or after 30 minutes. A pause with any
    other reason is a person's and is left alone."""
    try:
        note = open(PAUSE_MARKER, encoding="utf-8").read().strip()
        age = time.time() - os.path.getmtime(PAUSE_MARKER)
    except OSError:
        st["paused_for_disk"] = False
        return
    if not note.startswith("auto:") or not (cause_gone or age >= AUTO_RESUME_S):
        return
    code, out = run(FERRY, "resume", cwd=ROOT)
    log(f"ferry resume after {age / 60:.0f} min ({'ok' if code == 0 else out.strip()[:200]}): was '{note}'")
    st["paused_for_disk"] = False
    st["auto_resumed_at"] = time.time()
    notify(st, f"pause {MACHINE}", f"resumed-{int(time.time())}", f"grouchly resumed after an automated pause ({note[:120]}).", level="info")


SWEEP_AT = 70  # Josh, 8 Dec, q267 (was 90, q210)
BUILDS_AT = 80  # Josh, 22 Dec: clean earlier, so work never stops at 95% (was 90)
JOBS_EVERY_S = 3600  # finished job copies, whatever the disk (Josh, 22 Dec: clean up after each job)


def sweep_jobs(st, force=False):
    """Remove finished job copies whose work is on Forgejo (tools/cleanup/sweep_jobs.py has the test).
    Once an hour, or at once when a disk is over BUILDS_AT."""
    if not force and time.time() - st.get("jobs_swept_at", 0) < JOBS_EVERY_S:
        return
    st["jobs_swept_at"] = time.time()
    code, out = run(sys.executable, f"{ROOT}/tools/cleanup/sweep_jobs.py", "--delete", timeout=3600)
    lines = out.strip().splitlines()
    log(f"sweep jobs: exit {code}: {lines[-1] if lines else 'no output'}")


def disk_watch(st):
    worst = 0.0
    readings = {d: disk_pct(d) for d in DISKS}
    q = tmp_quota_pct()
    if q is not None:
        readings["/tmp"] = q
    # One sweep for the fullest disk, repeated while it frees something and the disk is still
    # over BUILDS_AT (Josh, 22 Dec: "keep going until there's room"). Build folders go from 80%.
    # /mnt/hone-storage holds backups and chain data only: watched and reported, never swept.
    sweepable = {d: v for d, v in readings.items() if d != "/mnt/hone-storage"}
    worst_d = max(sweepable, key=sweepable.get)
    if readings[worst_d] >= BUILDS_AT:
        sweep_jobs(st, force=True)
    for attempt in range(3):
        pct = disk_pct(worst_d) if worst_d in DISKS else readings[worst_d]
        if pct < SWEEP_AT or (attempt and pct < BUILDS_AT):
            break
        freed, _ = sweep(builds=pct >= BUILDS_AT, disk=worst_d)
        st.setdefault("sweeps", []).append({"at": now().isoformat(), "disk": worst_d, "freed_gb": round(freed / 1e9, 1)})
        st["sweeps"] = st["sweeps"][-20:]
        if freed < 2**30:
            break
    sweep_jobs(st)
    for d in readings:
        pct = disk_pct(d) if d in DISKS else readings[d]
        worst = max(worst, pct)
        level = "ok" if pct < 85 else "warn" if pct < 90 else "sweep" if pct < 95 else "full"
        if level == "ok":
            st.setdefault("notified", {}).pop(f"disk {MACHINE} {d}", None)
        else:
            notify(st, f"disk {MACHINE} {d}", level,
                   f"grouchly {d} at {pct:.0f}%" + (" (warning at 85%)" if level == "warn" else
                                                   " ; swept scratch, finished job copies and build folders (cargo targets), none in use" if level == "sweep" else
                                                   " ; ran the sweep and paused new claims here until it is under 95%"))
    worst_now = max([disk_pct(d) for d in DISKS] + ([q] if q is not None else []))
    lift_auto_pause(st, worst_now < 95)
    if worst_now >= 95 and not st.get("paused_for_disk") and time.time() - st.get("auto_resumed_at", 0) > AUTO_RESUME_S:
        auto_pause(st, f"grouchly disk at {worst_now:.0f}%")
    st["disk"] = {k: round(v, 1) for k, v in readings.items()}


def deepseek_balance():
    key = env_value("DEEPSEEK_API_KEY")
    if not key:
        return None, None
    req = urllib.request.Request("https://api.deepseek.com/user/balance", headers={"Authorization": f"Bearer {key}"})
    try:
        with urllib.request.urlopen(req, timeout=20) as r:
            body = json.load(r)
    except Exception as e:  # network or auth: say so, keep the key out of it
        log(f"deepseek balance: could not read ({type(e).__name__})")
        return None, None
    info = (body.get("balance_infos") or [{}])[0]
    try:
        usd = float(info.get("total_balance"))
    except (TypeError, ValueError):
        usd = None
    return usd, body.get("is_available")


def mark_exhausted(engines, minutes, reason):
    """Ferryman's own out-of-credit mark (exhausted_until in the engine ledger); the router skips it."""
    path = f"{HOME}/.local/state/ferryman/engines/{LOCAL_ID}.json"
    with open(path + ".selfheal.lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        # ponytail: the worker's own read-modify-write is not locked against us; the mark is
        # re-applied every run while low, so a lost write costs at most one 15-minute cycle.
        led = read_json(path) or {"engines": {}}
        until = (now() + timedelta(minutes=minutes)).isoformat().replace("+00:00", "Z")
        for e in engines:
            s = led.setdefault("engines", {}).setdefault(e, {})
            s["exhausted_until"] = until
            s["exhausted_reason"] = reason
        tmp = path + ".selfheal.tmp"
        with open(tmp, "w") as f:
            json.dump(led, f, indent=2)
        os.replace(tmp, path)


def credit_watch(st):
    usd, available = deepseek_balance()
    if usd is not None:
        top = max(st.get("deepseek_top_usd", 0.0), usd)
        st["deepseek_top_usd"] = top
        st["deepseek_usd"] = usd
        low = available is False or usd <= 0.2 * top
        if low:
            mark_exhausted(["deepseek-flash", "deepseek-pro"], 20,
                           f"selfheal: balance {usd:.2f} USD, under 20% of {top:.2f}")
            notify(st, "engine deepseek", "low",
                   f"DeepSeek balance {usd:.2f} USD (under 20% of {top:.2f}); Crane skips it and uses Token Lab, then Codex.")
        else:
            st.setdefault("notified", {}).pop("engine deepseek", None)
    # Every other engine: what the worker's own probes (logged-out detector included) published.
    inv = read_json(f"{ROOT}/comms/ferryman-ferryman/engines/{LOCAL_ID}.json") or {}
    es = inv.get("engines") or {}
    items = es.items() if isinstance(es, dict) else [(e.get("name"), e) for e in es]
    for name, e in items:
        state = (e or {}).get("state", "unknown")
        subj = f"engine {name}"
        if state in ("up", "unknown"):
            st.setdefault("notified", {}).pop(subj, None)
        elif not name.startswith("deepseek"):
            notify(st, subj, state, f"Crane's engine {name} is {state}: {str(e.get('reason', ''))[:160]}; the router skips it.")
    # Claude and Codex logged-out detector on beastly runs in beastly.py (Ichabod's engines).


def offload_watch(st):
    """Josh's rule (q212/213): over 85% on the nvme, old copies (backups, -pre-/-before-
    folders untouched for 14 days) go to MEGA S4 first, verified file by file, at most once
    every 12 h. OFFLOAD_DELETE decides whether a verified copy is then deleted here."""
    if disk_pct("/mnt/nvme-storage") < 85 or time.time() - st.get("offload_at", 0) < 12 * 3600:
        return
    st["offload_at"] = time.time()
    args = ["--auto"] + ([] if OFFLOAD_DELETE else ["--keep"])
    code, out = run(os.path.join(ROOT, "tools", "cleanup", "offload_old_copies.sh"), *args, timeout=6 * 3600)
    log(f"offload {' '.join(args)}: exit {code}; nvme now {disk_pct('/mnt/nvme-storage'):.0f}%")


def drift_verdict(live, installed, main, hours):
    """What is wrong with Charon's files, or "". Each argument is {name: bytes}. Pure, so it can be tested."""
    off = sorted(n for n in main if live.get(n) != main[n])
    hand = [n for n in off if live.get(n) != installed.get(n)]
    if hand and hours >= 0.5:
        return f"{', '.join(hand)} on grouchly is neither the installed version nor main: someone changed it by hand, or its install failed"
    if off and hours >= 3:
        return f"{', '.join(off)} on grouchly has been behind main for {int(hours)} hours: the automatic install is not getting through"
    return ""


def charon_drift(st):
    """4 Dec: hand edits to the live Charon meant fixes never went live. Alert when what runs is not what main says.
    access-policy.toml is only compared, never installed: who may log in where changes by a person's hand."""
    names = ("charon.py", "charon-prompt.md", "capabilities.py", "fastlane.py", "access-policy.toml")
    dest, have, want = f"{HOME}/.local/share/charon", installed_sha(), main_sha()
    if not have or not want or run("git", "fetch", "-q", "origin", "main", cwd=BUILD_DIR, timeout=300)[0]:
        return
    def at(sha):
        out = {}
        for n in names:
            code, text = run("git", "show", f"{sha}:scripts/{n}", cwd=BUILD_DIR)
            if code == 0:
                out[n] = text.replace("\r\n", "\n").strip()
        return out
    live = {}
    for n in names:
        try:
            live[n] = open(f"{dest}/{n}", encoding="utf-8", newline="").read().replace("\r\n", "\n").strip()
        except OSError:
            pass
    main = at(want)
    if not main:
        return
    if all(live.get(n) == main[n] for n in main):
        st.pop("drift_since", None)
        why = ""
    else:
        since = st.setdefault("drift_since", time.time())
        why = drift_verdict(live, at(have), main, (time.time() - since) / 3600)
    code, out = run("systemctl", "--user", "show", CHARON, "-p", "ExecMainStartTimestamp", "--value", "--timestamp=unix")
    try:
        if not why and os.path.getmtime(f"{dest}/charon.py") > float(out.strip().lstrip("@")) + 900:
            why = "charon.py was replaced but the service still runs the old one: it needs a restart"
    except (OSError, ValueError):
        pass
    if why:
        notify(st, "charon drift", why.split(" has been")[0], f"Ferryman's orchestrator is not running the approved code: {why}.")
    elif st.get("notified", {}).get("charon drift") not in (None, "ok"):
        notify(st, "charon drift", "ok", "Ferryman's orchestrator runs the approved code again.", level="info")


def watchdog(st):
    try:
        charon_drift(st)
    except Exception as e:  # never stops the disk and credit checks
        log(f"charon drift: {type(e).__name__}: {e}")
    disk_watch(st)
    offload_watch(st)
    credit_watch(st)


# -- deploy ---------------------------------------------------------------------------------

def installed_sha():
    code, out = run(FERRY, "--version")
    # "ferryman-cli 0.6.4 (bf1db553)"
    return out.strip().rsplit("(", 1)[-1].rstrip(")") if code == 0 and "(" in out else None


def same_build(have, want):
    """The installed build is this commit. "-dirty" is ignored: on 15-16 Dec a tracked file that the tests
    rewrote made every build "2328887e-dirty", and the worker was reinstalled and restarted in a loop."""
    return bool(have and want and want.startswith(have.removesuffix("-dirty")))


def main_sha():
    code, out = run("git", "ls-remote", "forgejo:estejosh/ferryman.git", "refs/heads/main", timeout=60)
    return out.split()[0] if code == 0 and out.strip() else None


def building():
    """A deploy build of our own is running: cargo or rustc working in BUILD_DIR. Workers build
    their own branches all day (8 Dec: any cargo anywhere held the deploy off for over an hour)."""
    for pid in glob.glob("/proc/[0-9]*"):
        try:
            if open(f"{pid}/comm").read().strip() in ("cargo", "rustc") and \
                    os.readlink(f"{pid}/cwd").startswith(BUILD_DIR):
                return True
        except OSError:
            continue
    return False


def trigger_beastly():
    """Beastly builds, tests and installs on its own (beastly.py deploy, a no-op when it is current).
    Poked every run, not only after grouchly installs: a grouchly failure (6 Dec: disk quota in its
    tests) used to leave Josh's dashboard on an old build for hours."""
    code, out = run("ssh", "-i", f"{HOME}/.ssh/selfheal_beastly", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15",
                    "oshha@beastly", "deploy", timeout=60)
    if code:
        log(f"deploy: beastly trigger FAILED {out.strip()[:200]}")


def deploy(st):
    have, want = installed_sha(), main_sha()
    if not want:
        log("deploy: cannot read Forgejo main")
        return
    trigger_beastly()
    if same_build(have, want):
        return
    if unit_active("ferry-autodeploy.service") or building():
        log(f"deploy: main {want[:8]} != installed {have}; a build is running, skipping this run")
        return
    if st.get("deploy_failed_sha") == want:
        return  # already failed on this commit; wait for main to move
    log(f"deploy: main {want[:8]} != installed {have}; starting the build in the background")
    code, out = run("systemd-run", "--user", "--unit", "ferry-autodeploy", "--collect", "-p", "CPUWeight=20",
                    "-p", "MemoryMax=16G", "-p", "CPUQuota=800%",
                    sys.executable, os.path.abspath(__file__), "deploy-run", want)
    log(f"deploy: systemd-run {'ok' if code == 0 else 'FAILED ' + out.strip()[:200]}")


def worker_idle():
    """Idle = the worker runs no engine. Daemons an engine left behind (a test server, an adb
    server) are reparented away from the worker; they don't count, or a deploy waits for
    ever (5-6 Dec: two deploys gave up after 4 h because of an adb server and test daemons)."""
    try:
        with open(CGROUP) as f:
            procs = [int(l) for l in f if l.strip()]
        main = int(subprocess.run(["systemctl", "--user", "show", "-p", "MainPID", "--value", WORKER],
                                  capture_output=True, text=True, timeout=30).stdout.strip() or 0)
    except (OSError, ValueError, subprocess.SubprocessError):
        return True
    for pid in procs:
        p = top = pid
        while p > 1 and p != main:
            top = p
            try:
                with open(f"/proc/{p}/stat") as f:
                    p = int(f.read().rsplit(")", 1)[1].split()[1])
            except (OSError, ValueError, IndexError):
                break
        if p == main and pid != main and not gpu_serve(top):
            return False
    return True


def gpu_serve(pid):
    """`ferry gpu serve` waits for GPU jobs all day: it and what it runs don't make the worker
    busy, or no deploy ever finishes (Josh, 22 Dec). A deploy's restart stops it and its job."""
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            return b"\0gpu\0serve\0" in f.read()
    except OSError:
        return False


def install_charon(want):
    """Install Charon only after its checkout self-check succeeds."""
    code, out = run("python3", "scripts/charon_test.py", cwd=BUILD_DIR, timeout=300)
    if not code:                                           # the merge lane (ferry-fastlane.timer) lives beside it
        code, out = run("python3", "scripts/fastlane_test.py", cwd=BUILD_DIR, timeout=300)
    if code:
        log(f"charon: tests failed for {want}: {out.strip()[-600:]}; old copy retained")
        return
    dest = f"{HOME}/.local/share/charon"
    try:
        os.makedirs(dest, exist_ok=True)
        for name in ("charon.py", "charon-prompt.md", "capabilities.py", "fastlane.py"):
            shutil.copy2(f"{BUILD_DIR}/scripts/{name}", f"{dest}/{name}.new")
        for name in ("charon.py", "charon-prompt.md", "capabilities.py", "fastlane.py"):
            os.replace(f"{dest}/{name}.new", f"{dest}/{name}")
    except OSError as e:
        log(f"charon: installation failed for {want}: {e}")
        return
    code, out = run("systemctl", "--user", "restart", CHARON, timeout=300)
    if code:
        log(f"charon: restart failed for {want}: {out.strip()[-600:]}")
        return
    log(f"charon: installed {want}")


def install_concierge(want):
    """The concierge (Duet replacement, feat/concierge-*): its PWA always, its brain only once
    its unit is installed (the project needs Josh's setup card first) and its self-check passes."""
    src, site = f"{BUILD_DIR}/web/chat", f"{ROOT}/fleet/site/app/chat"
    if os.path.isdir(src):
        try:
            tmp = site + ".new"
            shutil.rmtree(tmp, ignore_errors=True)
            shutil.copytree(src, tmp, ignore=shutil.ignore_patterns("test"))
            shutil.rmtree(site + ".old", ignore_errors=True)
            if os.path.isdir(site):
                os.replace(site, site + ".old")
            os.replace(tmp, site)
            shutil.rmtree(site + ".old", ignore_errors=True)
            log(f"concierge: PWA published from {want[:8]}")
        except OSError as e:
            log(f"concierge: PWA not published for {want[:8]}: {e}")
    if not os.path.exists(f"{HOME}/.config/systemd/user/{CONCIERGE}") or not os.path.exists(f"{BUILD_DIR}/scripts/concierge.py"):
        return
    code, out = run("python3", "scripts/concierge_test.py", cwd=BUILD_DIR, timeout=300)
    if code:
        log(f"concierge: tests failed for {want}: {out.strip()[-600:]}; old copy retained")
        return
    dest = f"{HOME}/.local/share/concierge"
    try:
        os.makedirs(dest, exist_ok=True)
        for name in ("concierge.py", "concierge-prompt.md"):
            shutil.copy2(f"{BUILD_DIR}/scripts/{name}", f"{dest}/{name}.new")
        for name in ("concierge.py", "concierge-prompt.md"):
            os.replace(f"{dest}/{name}.new", f"{dest}/{name}")
    except OSError as e:
        log(f"concierge: installation failed for {want}: {e}")
        return
    code, out = run("systemctl", "--user", "restart", CONCIERGE, timeout=300)
    log(f"concierge: {'installed' if code == 0 else 'restart failed: ' + out.strip()[-300:]} {want}")


def deploy_run(st, want):
    # Scratch on nvme, not /tmp: /tmp is a quota'd tmpfs that other work fills (8 Dec: the
    # deploy's tests failed there with "Disk quota exceeded").
    os.makedirs(DEPLOY_TMP, exist_ok=True)
    env = dict(os.environ, CARGO_TARGET_DIR=CARGO_TARGET, TMPDIR=DEPLOY_TMP,
               PATH=f"{HOME}/.cargo/bin:" + os.environ.get("PATH", ""))
    if not os.path.isdir(f"{BUILD_DIR}/.git"):
        os.makedirs(os.path.dirname(BUILD_DIR), exist_ok=True)
        code, out = run("git", "clone", "-q", "forgejo:estejosh/ferryman.git", BUILD_DIR, timeout=900)
        if code:
            return fail(st, want, "clone", out)
    for step in (["git", "fetch", "-q", "origin", "main"], ["git", "checkout", "-q", "-f", "--detach", want], ["git", "clean", "-fdq"]):
        code, out = run(*step, cwd=BUILD_DIR, timeout=600)
        if code:
            return fail(st, want, " ".join(step[:2]), out)
    code, out = run("cargo", "test", "--workspace", "--locked", cwd=BUILD_DIR, timeout=3 * 3600, env=env)
    if code:
        return fail(st, want, "tests", out[-1500:])
    code, out = run("git", "checkout", "-q", "-f", "--detach", want, cwd=BUILD_DIR, timeout=600)  # undo what the tests rewrote
    if code:
        return fail(st, want, "git checkout after tests", out)
    code, out = run("cargo", "build", "--release", "--locked", "-p", "ferryman-cli", cwd=BUILD_DIR, timeout=3 * 3600, env=env)
    if code:
        return fail(st, want, "release build", out[-1500:])
    # Stage it outside the cargo target at once: the disk sweep deletes cargo targets "not in
    # use", and one did while this waited for an idle worker (4 and 5 Dec), so the install
    # then failed with no file.
    new = f"{STATE_DIR}/ferry.{want[:8]}"
    shutil.copy2(f"{CARGO_TARGET}/release/ferry", new)
    # The phone app needs no idle worker: publish it as soon as the tests pass.
    publish_phone(want)
    # Between jobs, never mid-order, and never by pausing (a pause is the operator's): wait
    # until the worker runs no engine process, then swap the binary and restart it.
    deadline = time.time() + 4 * 3600
    while not (worker_idle() and (time.sleep(20) or worker_idle())) and time.time() < deadline:
        time.sleep(30)
    if not worker_idle():
        return fail(st, want, "waiting 4 h for the worker to be idle between orders", "")
    old = installed_sha() or "unknown"
    shutil.copy2(FERRY, f"{FERRY}.{old}.bak")
    shutil.copy2(new, f"{FERRY}.new")
    os.replace(f"{FERRY}.new", FERRY)
    os.remove(new)
    code, out = run("systemctl", "--user", "restart", WORKER, timeout=300)
    got = installed_sha()
    record = {"machine": MACHINE, "sha": got, "main": want, "installed_at": now().isoformat(), "previous": old,
              "worker_restarted": code == 0}
    os.makedirs(os.path.dirname(DEPLOY_RECORD), exist_ok=True)
    with open(DEPLOY_RECORD, "w") as f:
        json.dump(record, f, indent=1)
    st.pop("deploy_failed_sha", None)
    log(f"deploy: installed {got} (was {old}); worker restart {'ok' if code == 0 else out.strip()[:200]}")
    install_charon(want)
    install_concierge(want)
    notify(st, f"deploy {MACHINE}", got or "?", f"Ferryman {got} installed on grouchly (tests passed, was {old}).", level="info")


def publish_phone(want):
    """Josh's rule (6 Dec): the phone app updates itself. Build it at this commit and put the APK
    and its version.json in fleet/phone, where the dashboard serves them and the app looks.
    Best-effort: a failed phone build never holds back the deploy."""
    os.makedirs(DEPLOY_TMP, exist_ok=True)
    env = dict(os.environ, TMPDIR=DEPLOY_TMP, GRADLE_OPTS=f"-Djava.io.tmpdir={DEPLOY_TMP}")
    code, out = run("bash", "android/build.sh", cwd=BUILD_DIR, timeout=1800, env=env)
    lines = out.strip().splitlines()
    apk = lines[-1] if lines else ""
    if code or not apk.endswith(".apk") or not os.path.exists(apk):
        log(f"phone: build failed for {want[:8]}: {out.strip()[-600:]}")
        return
    dest = f"{ROOT}/fleet/phone"
    os.makedirs(dest, exist_ok=True)
    shutil.copy2(apk, f"{dest}/ferry.apk.new")
    os.replace(f"{dest}/ferry.apk.new", f"{dest}/ferry.apk")
    # version.json last: the app only fetches the APK once the number moves.
    shutil.copy2(os.path.join(os.path.dirname(apk), "version.json"), f"{dest}/version.json")
    log(f"phone: published {open(dest + '/version.json').read().strip()} from {want[:8]}")
    try:  # the public page at https://ferryman.im/app/ (273, 9 Dec)
        import app_page
        app_page.write(ROOT)
    except Exception as e:
        log(f"phone: download page not updated: {e}")


def fail(st, want, what, out):
    st["deploy_failed_sha"] = want
    log(f"deploy: {what} failed for {want[:8]}: {out.strip()[-600:]}")
    notify(st, f"deploy {MACHINE}", f"failed-{want[:8]}",
           f"Auto-deploy of Ferryman main {want[:8]} on grouchly stopped: {what} failed. Installed build unchanged.")


# -- main -----------------------------------------------------------------------------------

def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else "status"
    os.makedirs(STATE_DIR, exist_ok=True)
    if cmd not in ("keepalive", "watchdog", "deploy", "deploy-run"):
        for c in ("keepalive", "watchdog", "deploy"):
            print(c, json.dumps(load_state(c), indent=1, default=str))
        return
    # deploy and deploy-run share one state file, so they share one lock.
    with open(f"{state_path(cmd)}.lock", "w") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | (0 if cmd == "deploy-run" else fcntl.LOCK_NB))
        except OSError:
            print(f"{cmd}: already running")
            return
        st = load_state(cmd)
        if cmd == "deploy-run":
            deploy_run(st, sys.argv[2])
        else:
            globals()[cmd](st)
        st[f"last_{cmd}"] = now().isoformat()
        save_state(cmd, st)


if __name__ == "__main__":
    main()
