# gpu_lease.py - the old front door to the 3090, now a thin client of Ferryman's GPU lane.
# Same command line and exit codes as before; the lane (`ferry gpu`) decides who gets the card.
#   gpu_lease.py run <tenant> --prio N [--max-wait SECS] -- <command...>
#       wait for the card, run the command holding it. Lower N = sooner. Already in the line:
#       exit 0. No turn within --max-wait: exit 0. Otherwise the command's exit code.
#   gpu_lease.py waiting [--than N]   exit 0 if someone else waits, else 1
#   gpu_lease.py status               the line, as JSON
import os, sys, json, subprocess
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import lane

def main(a):
    if a[:1] == ["status"]:
        print(json.dumps(lane.status(), indent=2)); return 0
    if a[:1] == ["waiting"]:
        than = float(a[a.index("--than") + 1]) if "--than" in a else None
        return 0 if lane.others_waiting(os.environ.get("GPU_LEASE_TENANT", ""), lane.status(), than) else 1
    if a[:1] == ["run"] and "--" in a:
        pre, cmd = a[1:a.index("--")], a[a.index("--") + 1:]
        tenant = pre[0]
        prio = int(pre[pre.index("--prio") + 1]) if "--prio" in pre else 50
        wait = float(pre[pre.index("--max-wait") + 1]) if "--max-wait" in pre else None
        if lane.in_line(tenant, lane.status()):
            print("[gpu-lease] %s already in the line; not queueing twice" % tenant); return 0
        print("[gpu-lease] %s queued at prio %d" % (tenant, prio), flush=True)
        env = dict(os.environ, GPU_LEASE_TENANT=tenant)
        env["WSLENV"] = (env.get("WSLENV", "") + ":GPU_LEASE_TENANT").lstrip(":")
        p = subprocess.run(lane.run_args(tenant, prio, wait, cmd), env=env, stderr=subprocess.PIPE, text=True)
        if p.returncode and lane.timed_out(p.stderr):
            print("[gpu-lease] %s: no turn within %ss" % (tenant, wait)); return 0
        sys.stderr.write(p.stderr)
        return p.returncode
    print("usage: gpu_lease.py run <tenant> --prio N [--max-wait S] -- cmd | waiting | status"); return 2

if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
