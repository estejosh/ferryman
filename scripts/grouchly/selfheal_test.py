#!/usr/bin/env python3
"""worker_idle(): a child of the worker is busy, unless it is (or runs under) `ferry gpu serve`.
Linux only (/proc). Run: python3 selfheal_test.py"""
import os, subprocess, sys, tempfile, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import selfheal

real_run = subprocess.run
selfheal.subprocess.run = lambda *a, **k: type("R", (), {"stdout": str(os.getpid())})()
cg = tempfile.NamedTemporaryFile("w", delete=False)
selfheal.CGROUP = cg.name
nap = [sys.executable, "-c", "import time; time.sleep(60)"]
# a fake gpu serve with a job under it
gpu = subprocess.Popen([sys.executable, "-c", "import subprocess,sys,time; subprocess.Popen(%r); time.sleep(60)" % nap, "gpu", "serve"])
time.sleep(1)
job = [int(p) for p in os.listdir("/proc") if p.isdigit() and open(f"/proc/{p}/stat").read().rsplit(")", 1)[1].split()[1] == str(gpu.pid)]
assert job, "gpu serve's job did not start"
open(cg.name, "w").write("\n".join(map(str, [os.getpid(), gpu.pid] + job)) + "\n")
assert selfheal.worker_idle(), "gpu serve and its job must not count as busy"
engine = subprocess.Popen(nap)
open(cg.name, "a").write(f"{engine.pid}\n")
assert not selfheal.worker_idle(), "an engine under the worker is busy"
for p in [engine.pid, gpu.pid] + job:
    os.kill(p, 9)
os.unlink(cg.name)
print("selfheal_test: PASS")
