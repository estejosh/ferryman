#!/usr/bin/env python3
"""What this machine can really reach and do, tried just now, for Charon to route by.

Josh, 15 Dec: "the orchestrator is supposed to know where to send job to make it work". It did not: of 383
refused or blocked hand-ins, 67 went to an agent whose own rules forbid the work, 26 to one with no login
and 18 to one without the files. Each machine runs this itself, as the account its worker runs as, and
writes head/capabilities-<machine>.json in the ferryman channel, which syncs to every machine. Nobody
keeps the list by hand: a login that stops working, or a board that is unplugged, shows at the next run.

  python3 capabilities.py            try everything, if the last try is over 20 minutes old
  python3 capabilities.py --force    try everything now
  python3 capabilities.py --show     print the last result

Stdlib only. Reads no secret and prints none: a key is used only by ssh or s4.py itself.
"""
import concurrent.futures
import datetime as dt
import glob
import json
import os
import platform
import re
import shutil
import subprocess
import sys
from pathlib import Path

WIN = os.name == "nt"
ROOT = Path(os.environ.get("FERRY_ROOT") or (r"X:\ferry" if WIN else "/mnt/nvme-storage/repos/ferry"))
HEAD = ROOT / "comms" / "ferryman-ferryman" / "head"
FRESH_MIN = 20
REFUSED_H = 6                # a refused login is tried again only this often: repeated refusals get an address banned
SKIP = {"ferryvps", "ferryvps-ui"}          # root, which refuses every key on purpose
# By name on Linux, by maker's number on Windows, which calls them all "USB Serial Device". 239A:8029 is the
# Meshtastic build for the SenseCAP T1000-E. A board of another kind with the same chip matches too.
USB = {"flipper": r"flipper|VID_0483&PID_5740", "heltec": r"espressif|heltec|silicon_labs_cp210|VID_303A|VID_10C4&PID_EA60",
       "sensecap": r"sensecap|seeed|t1000|VID_2886|VID_239A&PID_8029", "u-blox gps": r"u-blox|VID_1546"}


def now():
    return dt.datetime.now(dt.timezone.utc)


def run(*cmd, timeout=25):
    try:
        p = subprocess.run(cmd, capture_output=True, text=True, errors="replace", timeout=timeout, stdin=subprocess.DEVNULL,
                           creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        return p.returncode, (p.stdout or "").strip(), (p.stderr or "").strip()
    except subprocess.TimeoutExpired:
        return -1, "", "no answer in time"
    except OSError as e:
        return -2, "", str(e.strerror or e)


def ssh_hosts(text):
    """The named hosts in an ssh config (no patterns)."""
    names = [n for line in re.findall(r"^\s*Host\s+(.+)$", text, re.M | re.I) for n in line.split() if not re.search(r"[*?!]", n)]
    return sorted({n.lower() for n in names} - SKIP)


def ssh(alias):
    code, _, err = run("ssh", "-n", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "-o", "StrictHostKeyChecking=yes", alias, "echo ok")
    # ssh itself failing is 255; a host that only allows its own commands (a site deploy) exits otherwise, and works.
    last = (err.splitlines() or ["no answer"])[-1]
    return code not in (255, -1, -2), "logs in" if code not in (255, -1, -2) else re.sub(r"^.*?: ", "", last)[:120]


def sdk():
    home = Path.home()
    places = [os.environ.get("ANDROID_HOME"), os.environ.get("ANDROID_SDK_ROOT"), home / "Android" / "Sdk", home / "AppData/Local/Android/Sdk"]
    return next((Path(p) for p in places if p and (Path(p) / "platforms").is_dir()), None)


def probes():
    """{name: function returning (ok, what was seen)} for everything that could apply to this machine."""
    out = {}
    try:
        hosts = ssh_hosts((Path.home() / ".ssh" / "config").read_text(encoding="utf-8", errors="replace"))
    except OSError:
        hosts = []
    for h in hosts:
        out[f"ssh:{h}"] = lambda h=h: ssh(h)
    if "ferryvps-ops" in hosts:
        def steward():
            code, _, err = run("ssh", "-n", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "ferryvps-ops", "sudo -n steward-ctl status")
            return code == 0, "answers" if code == 0 else err[-120:]
        out["steward"] = steward

    def forgejo():
        code, _, err = run("git", "ls-remote", "forgejo:estejosh/ferryman.git", "HEAD")
        return code == 0, "reads the code store" if code == 0 else err[-120:]
    out["forgejo"] = forgejo
    s4 = ROOT / "tools" / "s4" / "s4.py"
    if s4.exists():
        def storage():
            code, _, err = run(sys.executable, str(s4), "shelfstable", "ls", "_probe")
            return code == 0, "lists files" if code == 0 else (err.splitlines() or ["no answer"])[-1][:120]
        out["storage"] = storage

    def gpu():
        code, text, _ = run("nvidia-smi", "--query-gpu=name", "--format=csv,noheader")
        return code == 0 and bool(text), text.splitlines()[0] if code == 0 and text else "none"
    out["gpu"] = gpu

    def android():
        java = shutil.which("java") or next(iter(glob.glob(str(Path.home() / ".gradle/jdks/*/bin/java*"))), None)
        return bool(sdk() and java), "SDK and Java" if sdk() and java else "no Android SDK" if not sdk() else "no Java"
    out["android build"] = android

    def emulator():
        exe = sdk() and shutil.which("emulator", path=str(sdk() / "emulator"))
        ok = bool(exe) and (WIN or os.access("/dev/kvm", os.R_OK | os.W_OK))
        return ok, "installed" if ok else "not installed, or no /dev/kvm"
    out["android emulator"] = emulator

    def phone():
        adb = shutil.which("adb") or (sdk() and shutil.which("adb", path=str(sdk() / "platform-tools")))
        _, text, _ = run(adb, "devices") if adb else (0, "", "")
        n = [x for x in re.findall(r"^(\S+)\s+device$", text, re.M) if not x.startswith("emulator-")]
        return bool(n), f"{len(n)} plugged in" if n else "no phone plugged in"
    out["android phone"] = phone
    if WIN:
        _, ports, _ = run("powershell", "-NoProfile", "-Command", "Get-PnpDevice -PresentOnly | ForEach-Object InstanceId")
    else:
        ports = "\n".join(glob.glob("/dev/serial/by-id/*"))
    for name, pat in USB.items():
        hit = re.search(pat, ports, re.I)
        out[f"usb:{name}"] = lambda hit=hit: (bool(hit), "plugged in" if hit else "not plugged in")
    for tool in ("cargo", "node", "blender", "podman", "docker"):
        out[f"tool:{tool}"] = lambda tool=tool: (bool(shutil.which(tool)), "installed" if shutil.which(tool) else "not installed")
    out["windows"] = lambda: (WIN, platform.system())
    out["linux"] = lambda: (platform.system() == "Linux", platform.system())
    for kind in ("creative", "products", "studio", "markets"):
        for d in sorted((ROOT / kind).glob("*/")):
            out[f"folder:{d.name.lower()}"] = lambda d=d: (
                # A folder holding only the synced _project notes is not the project: grouchly had just that
                # for Idle-ish and was sent its art for a week (16 Dec).
                any(p.name != "_project" for p in d.iterdir()), str(d))
    if not WIN:
        out["n8n"] = lambda: (run("curl", "-fsS", "-m", "5", "http://127.0.0.1:5678/healthz")[0] == 0, "asked its health page")
    return out


def probe(old):
    """Try everything at once. Keeps when each last worked, and leaves a freshly refused login alone."""
    at, was, can = now(), old.get("can", {}), {}

    def one(name, fn):
        p = was.get(name) or {}
        tried = p.get("at") and (at - dt.datetime.fromisoformat(p["at"])).total_seconds() / 3600
        if tried is not None and not p.get("ok") and "denied" in str(p.get("saw")).lower() and tried < REFUSED_H:
            return name, p
        try:
            ok, saw = fn()
        except Exception as e:
            ok, saw = False, f"{type(e).__name__}"
        stamp = at.isoformat(timespec="seconds")
        return name, {"ok": bool(ok), "saw": saw, "at": stamp, "last_ok": stamp if ok else p.get("last_ok")}
    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        for name, r in pool.map(lambda kv: one(*kv), probes().items()):
            can[name] = r
    return {"machine": platform.node().lower(), "at": at.isoformat(timespec="seconds"), "can": can}


def main():
    path = HEAD / f"capabilities-{platform.node().lower()}.json"
    try:
        old = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        old = {}
    if "--show" not in sys.argv:
        fresh = old.get("at") and (now() - dt.datetime.fromisoformat(old["at"])).total_seconds() < FRESH_MIN * 60
        if fresh and "--force" not in sys.argv:
            return
        old = probe(old)
        tmp = path.with_suffix(".tmp")                       # *.tmp is never synced
        tmp.write_text(json.dumps(old, indent=1), encoding="utf-8")
        os.replace(tmp, path)
    for name, r in sorted(old.get("can", {}).items()):
        print(f"{'yes' if r['ok'] else 'no ':3} {name:28} {r['saw']}")


if __name__ == "__main__":
    main()
