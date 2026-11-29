"""python -m unittest test_gpu_lease  -- runs against a throwaway lane (temp root + state dir), never the real one."""
import json, os, subprocess, sys, tempfile, threading, time, unittest
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, HERE)
import lane

SHIM = os.path.join(HERE, "gpu_lease.py")
tmp = tempfile.mkdtemp()
os.makedirs(tmp + "/state"); os.makedirs(tmp + "/root")
open(tmp + "/root/ferry.toml", "w").write("[gpu]\nwidth = 1\nvram_mb = 24000\n")
ENV = dict(os.environ, FERRYMAN_ROOT=tmp + "/root", FERRYMAN_STATE_DIR=tmp + "/state", LOCALAPPDATA=tmp + "/state")
os.environ.update({k: ENV[k] for k in ("FERRYMAN_ROOT", "FERRYMAN_STATE_DIR", "LOCALAPPDATA")})

def shim(*a, **kw): return subprocess.Popen([sys.executable, SHIM, *a], env=ENV, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, **kw)
def sleeper(s): return ["--", sys.executable, "-c", "import time; time.sleep(%s)" % s]
def wait_for(pred, t=20):
    end = time.time() + t
    while time.time() < end:
        if pred(): return True
        time.sleep(0.2)
    return False

class T(unittest.TestCase):
    def test_priority_mapping_lower_old_number_is_higher_lane_priority(self):
        self.assertEqual([lane.lane_priority(n) for n in (20, 40, 60)], [-20, -40, -60])
        self.assertGreater(lane.lane_priority(40), lane.lane_priority(60))
        self.assertIn("--priority=-40", lane.run_args("comfy", 40, None, ["x"]))

    def test_exit_code_passes_through(self):
        p = shim("run", "t1", "--prio", "40", "--", sys.executable, "-c", "raise SystemExit(7)")
        p.communicate(timeout=60); self.assertEqual(p.returncode, 7)

    def test_lease_shows_in_status_and_width_is_respected(self):
        a = shim("run", "tenant-a", "--prio", "40", *sleeper(6))
        self.assertTrue(wait_for(lambda: lane.in_line("tenant-a", lane.status())))
        # a second request waits behind the holder, never beside it
        b = shim("run", "tenant-b", "--prio", "40", *sleeper(1))
        self.assertTrue(wait_for(lambda: lane.in_line("tenant-b", lane.status())))
        for _ in range(8):
            rows = lane.status()["rows"]; self.assertLessEqual(sum(r["holder"] for r in rows), 1); time.sleep(0.3)
        w = shim("waiting"); w.communicate(); self.assertEqual(w.returncode, 0)  # b waits -> someone is waiting
        a.communicate(timeout=60); b.communicate(timeout=60)
        self.assertEqual((a.returncode, b.returncode), (0, 0))
        self.assertEqual(lane.status()["rows"], [])

    def test_already_in_line_and_no_turn_exit_zero(self):
        a = shim("run", "tenant-c", "--prio", "40", *sleeper(5))
        self.assertTrue(wait_for(lambda: lane.in_line("tenant-c", lane.status())))
        dup = shim("run", "tenant-c", "--prio", "40", *sleeper(1)); out = dup.communicate(timeout=30)[0]
        self.assertEqual(dup.returncode, 0); self.assertIn("already in the line", out)
        late = shim("run", "tenant-d", "--prio", "40", "--max-wait", "1", *sleeper(1)); out = late.communicate(timeout=30)[0]
        self.assertEqual(late.returncode, 0); self.assertIn("no turn", out)
        a.communicate(timeout=60)

if __name__ == "__main__": unittest.main()
