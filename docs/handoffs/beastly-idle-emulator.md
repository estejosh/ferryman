# Handoff: the idle Android emulator on beastly (order o-claude-ai-josh-1797338815966)

Worked by ichabod-grouchly-swarm, 2026-12-20. **Neither half was completed from grouchly.**
Both are blocked by access, not by not knowing what to do. Everything needed is below.

## 1. Shut the emulator down — blocked: no SSH route from grouchly

`btcpc-beastly` in `~/.ssh/config` on grouchly points at **192.168.68.65**, which is stale:
that address answers ARP but no TCP, and the SSH connection times out. (The previous attempt
on this order reported "auth rejected" against this same stale entry.)

beastly's working address is **Tailscale `100.122.145.60`** (`tailscale status` shows it
active, direct via `192.168.68.80:41641` — its LAN address moved from .65 to .80).
Ports 22 and 2222 are **open** there. Authentication is what fails:

| key | users tried | result |
|---|---|---|
| `~/.ssh/id_ed25519` | grouchly, josh, estejosh, Josh | `Permission denied (publickey)` on :22 |
| `~/.ssh/selfheal_beastly` (`grouchly-selfheal-deploy`) | grouchly, josh, estejosh, selfheal | `Permission denied (publickey)` on :22 |

Port 2222 on beastly resets at key exchange (it is not an sshd a client can use).
Note `-o IdentitiesOnly=yes` is required, or the agent offers too many keys and sshd
disconnects with "Too many authentication failures" — which reads like a different fault.

**Who can finish it:** a worker running locally on beastly, or any machine holding a key in
beastly's `authorized_keys`. The commands, in order:

```sh
adb emu kill                       # clean shutdown, as the order requires
adb devices                        # expect no emulator-5554
tasklist | findstr /i "emulator qemu"   # expect nothing; force-stop ONLY if adb emu kill failed
emulator -list-avds                # must still list Medium_Phone_API_36.0
```

Do **not** delete the AVD or its apps. Fix the stale `btcpc-beastly` host entry on grouchly
while you are there, so the next agent does not lose a run to it.

## 2. Stop fleet scripts leaking emulators — found, diagnosed, blocked on a cross-project guard

Swept every fleet repo on grouchly for emulator launches:

```sh
cd /mnt/nvme-storage/repos/ferry
grep -rIlniE "emulator -avd|emulator @|avdmanager|adb emu kill|emulator\.exe|start-emulator|launch.?emulator|Medium.Phone.API" \
  repos tools fleet service studio products
```

Exactly **one script starts an emulator**: `repos/birderlands/tools/playtest/smoke.sh`.
(The only other hits are prose: `studio/hone/_project/specs/birderlands-map/README.md` and
`fleet/charon/stuck-requests.json`, this order's own text.)

Its default AVD is `Medium_Phone_API_36.0` — the emulator named in the order. The defect:

- it starts the emulator (line 13), then registers cleanup (line 15) — anything failing in
  between leaks it;
- cleanup is trapped on **`EXIT` only**. bash does not run an `EXIT` trap when an untrapped
  `SIGTERM`/`SIGINT`/`SIGHUP` kills the script — a CI timeout, a reaped job, a closed
  terminal. That is how an idle emulator survived from 11 Dec;
- `kill $EPID` never escalates, so a hung qemu outlives the script anyway.

**The edit could not be made from here.** A fleet guard refuses writes from a ferryman
worktree into another project's folder ("Touching another project's folder (birderlands).
Confirm this is intended.") and this run is non-interactive, so the confirmation cannot be
given. It needs a birderlands worker, or a human confirming the cross-project write.
The patch is ready — apply it in the birderlands repo and push to Forgejo:

```diff
@@ replace lines 13-15 of tools/playtest/smoke.sh @@
-"$EMU" -avd "$AVD" -no-window -no-audio -no-boot-anim -no-snapshot-save -gpu "${GPU:-swangle_indirect}" >"$OUT/emulator.log" 2>&1 &
-EPID=$!
-trap '"$ADB" emu kill >/dev/null 2>&1; sleep 3; kill $EPID 2>/dev/null' EXIT
+# Shut the emulator down however this script ends. EXIT alone is not enough: bash skips it
+# when an untrapped SIGTERM/SIGINT/SIGHUP kills the script (a CI timeout, a reaped job, a
+# closed terminal), which is how an idle emulator was left running on beastly for a week.
+# Armed before the emulator starts, so nothing can leak in between; escalates if a hung
+# qemu ignores the console kill. The AVD and its apps are never touched.
+EPID=
+shutdown_emulator() {
+  [ -n "$EPID" ] || return 0
+  "$ADB" emu kill >/dev/null 2>&1
+  for _ in 1 2 3 4 5 6 7 8 9 10; do kill -0 "$EPID" 2>/dev/null || return 0; sleep 1; done
+  kill "$EPID" 2>/dev/null
+  for _ in 1 2 3 4 5; do kill -0 "$EPID" 2>/dev/null || return 0; sleep 1; done
+  kill -9 "$EPID" 2>/dev/null
+}
+trap 'shutdown_emulator' EXIT
+trap 'shutdown_emulator; trap - INT TERM HUP; kill -s "$1" $$' INT TERM HUP
+"$EMU" -avd "$AVD" -no-window -no-audio -no-boot-anim -no-snapshot-save -gpu "${GPU:-swangle_indirect}" >"$OUT/emulator.log" 2>&1 &
+EPID=$!
```
