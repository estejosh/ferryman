# GPU modes: away, active, and the light budget

The card should work nearly around the clock, but never at the expense of the person sitting
at the machine. `ferry gpu` therefore runs in one of two modes, read from input activity every
pass of the lane (at most every 30 seconds):

- **Away.** No keyboard or mouse input for `active_secs` (20 minutes by default). Heavy work
  gets the whole card: the lane's normal budget (`vram_mb`), with no light cap.
- **Active.** Input within `active_secs`, or input that cannot be read. Only light work is
  admitted: a request whose video memory is at most the **light budget**. A bigger request
  waits in the line for away and does not hold up the light work behind it.

Who counts as present, in order (the reason shows in `ferry gpu status`):

1. **Full stop** (`ferry gpu stop`, the dashboard's GPU page, Telegram `/gpustop`): nothing at
   all is granted, heavy or light, and tenant servers are stopped, until `ferry gpu go`
   (`/gpugo`, Resume). It is the file `GPU_STOP` in the ferryman channel, so it reaches every
   machine. Lifting it writes `GPU FULL STOP LIFTED` into the file instead of deleting it:
   the newest copy wins on every machine, so an old one cannot bring the stop back (as long as
   the machines' clocks agree). To see whether the stop is on, read `ferry gpu status`, not
   whether the file is there. Grants already held run to their end.
2. **Call**: an app has the microphone open (Windows privacy ConsentStore). Present, and
   nothing runs, light work included.
3. **Full-screen app** in front (a game or a video, exclusive or borderless): present, input
   or not. Light work still runs within the light budget.
4. **Snifrig's state file** `<root>/state/machine/<host>.json`, when written within 2 minutes:
   its `present` decides.
5. Otherwise the input idle time against `active_secs`.

The lane is still one line with one grant at a time (`width`). The modes only change which
requests may take the card.

## The light budget

The light budget starts at `light_start_mb` (8 GB). It rises by `light_step_mb` (2 GB) for
each day, counted from the last rise, until someone complains. The first rise is a day after
the budget first starts.

`ferry gpu complain` is the complaint. It drops the budget one step and freezes it there:
it stops rising. A second complaint drops it one more step. Nothing un-freezes it yet, so
after a complaint, change the budget deliberately (see "Not yet" below).

The budget never exceeds `vram_mb` when that is set, because the card cannot give more than
its own budget.

## Foreground GPU apps

While someone is active, light work is paused whenever a foreground GPU app runs. A process
counts when either:

- its name contains one of the `foreground` entries in `[gpu]` (the games to name, say), or
- it holds card memory that no grant, tenant server or `keep` entry explains (what
  `ferry gpu status` already reports as "holding memory with no grant").

While paused, the lane grants nothing new in active mode. Away is never paused.

## Config

In `<root>/ferry.toml`, under `[gpu]`. Defaults shown.

```toml
[gpu]
active_secs = 1200          # input within this many seconds means someone is at the machine
light_start_mb = 8192       # light budget to begin with
light_step_mb = 2048        # daily rise, and the drop on a complaint
foreground = []             # process names that are foreground GPU apps, e.g. ["game.exe"]
```

Nothing about a person or a machine is in the code; these values are the only settings.

## Commands

- `ferry gpu status` shows the mode (away or active, with the input idle time), the light
  budget and whether it is frozen or paused, then the line. A queued request that is over the
  light budget is marked "waits for away". `--json` carries the same under `mode`.
- `ferry gpu complain` drops the light budget one step and freezes it. It prints the new budget.

## What this does not do yet

- **Running light jobs are not suspended.** A foreground app stops new light grants at once.
  A light job already running keeps its grant until it ends. Suspending a running process needs
  an OS mechanism this lane does not have yet.
- **Unknown input counts as active.** A machine with no desktop session (a headless box) never
  goes away, so it runs only light work. Say so if an unattended machine should run heavy work.
- **Nothing un-freezes the budget.** Editing `light.json` in the gpu state folder is the only
  way back. A reset command can come when it is needed.
- **The Telegram button is not in this repo.** It should call `ferry gpu complain`.

Code: [`gpu.rs`](../crates/ferryman-ops/src/gpu.rs) (`Light`, `Sense`, the mode and the
budget) and [`sched.rs`](../crates/ferryman-ops/src/sched.rs) (`Cap`, the scheduling rule). The
lane itself is in [GPU_SCHEDULER.md](GPU_SCHEDULER.md).
