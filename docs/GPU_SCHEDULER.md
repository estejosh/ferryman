# The GPU lane

Ferryman decides who uses the GPU. Every use goes through one line, the `gpu` lane of the
machine scheduler ([ADR 0033](adr/0033-ferryman-schedules-the-machine.md)). Nothing is
killed to make room, servers are started and stopped on demand, and the line is always
visible.

`ferry gpu ...` is a way to type that lane, not a second scheduler.

## What it guarantees

- **One line.** Requests are ordered by priority, then by who asked first. Grants are
  given one at a time up to the lane's width (1 on a single card) and its memory budget.
- **Aging.** A waiting request gains one point of priority per `age_secs` (60 by default),
  so one that keeps losing eventually leads the line.
- **The head blocks.** If the first request in line does not fit the memory budget yet,
  nothing behind it is granted. A large request is never skipped forever by a stream of
  small ones. Some memory idles while it waits.
- **Nothing is killed.** A grant ends when its holder gives it back or its process is
  gone. A lease that lapsed while its process is still running keeps the grant, so the
  card is never given to another job underneath a running one.
- **Servers on demand.** A tenant server is started with the first grant that needs it and
  stopped after the lane has had no work for it for `idle_secs`. It is never left resident
  without a job.
- **Orders.** An order whose needs carry a `gpu_mem_gb` hint waits in the line and holds
  its grant while the worker runs it. Order priority maps to 0 (low), 10 (normal), 20 (high).

## Config

In `<root>/ferry.toml`. Every value shown is the default unless noted.

```toml
[gpu]
width = 1          # grants at once
vram_mb = 0        # memory Ferryman may hand out at once; 0 means only the width limits
lease_secs = 120   # a grant not renewed for this long is taken back if nothing holds it
idle_secs = 300    # a tenant server with no work this long is stopped
age_secs = 60      # seconds waited per point of priority gained; 0 turns aging off
keep = ["shell"]   # process names (a part is enough) never reported as unmanaged
active_secs = 1200 # input within this many seconds is "active": light work only
light_start_mb = 8192  # light budget while active, to begin with
light_step_mb = 2048   # the light budget rises this much a day until a complaint
foreground = []    # process names that are a foreground GPU app; light work pauses while one runs
presence = "input" # "input": only keyboard and mouse say someone is there; "full": also full-screen, calls, snifrig

[gpu.tenants.model-server]
start = "start-model-server"   # launches the server and returns; safe to run when it is up
stop = "stop-model-server"     # stops it
process = "model-server"       # part of its process name, so its memory is not reported
```

A `[gpu]` table that cannot be read is an error, not a guess. `width = 0` is refused.

## Commands

- `ferry gpu run --tenant <name> [--vram <mb>] [--priority <n>] [--wait <secs>] -- <command>`
  Waits in the line, runs the command with the grant, gives it back when it ends, however it
  ends. Exits with the command's exit code. The command sees `FERRYMAN_GPU_GRANT` and
  `FERRYMAN_GPU_VRAM_MB`. If `<name>` is a configured tenant, its server is started with
  the grant.
- `ferry gpu acquire --tenant <name> [--vram <mb>] [--priority <n>] [--pid <pid>] [--wait <secs>]`
  and `ferry gpu release <id>`
  For a script that starts its own server. `acquire` waits for the card and prints the
  grant id; `release` gives it back. The grant is held while `--pid` (default: the process
  that ran `acquire`) is running, and is taken back if that process ends without releasing.
- `ferry gpu status [--json]`
  The line: holders, then waiting requests in the order they will be served, each with
  its position, wait time, priority and the priority it counts with now. Also the tenant
  servers that are up, and processes holding video memory with no grant behind them
  (from `nvidia-smi` where there is one).
- `ferry gpu bump <id> [--priority <n>]`
  The master's lever: put a waiting request first, or give it a priority. Nothing else
  jumps the line.
- `ferry gpu complain`
  Light work is too heavy for the person at the machine: the light budget drops a step and
  stops rising. See [GPU_MODES.md](GPU_MODES.md) for away and active, the light budget and
  foreground apps.

## Keeping the card busy on its own: the GPU job queue

Work that only needs the card (a render batch, a training run, voices, a video, an
inference sweep) does not have to wait for a worker to claim an order, a lead to answer or
any model to decide. Queue it, and `ferry gpu serve` runs it through this lane by itself:

```sh
ferry gpu queue add --for <project> --vram 20000 --model qwen-image \
    [--priority 10] [--max-secs 7200] [--cwd <dir>] [--id <fixed-id>] -- <command> <args>
ferry gpu queue list [--json]      # serving or not, running, waiting, recently ended
ferry gpu queue cancel <id>        # a waiting job
ferry gpu serve                    # run the queue here (one per machine; a second one leaves)
ferry gpu serve --ensure           # start it hidden if it is not running
ferry gpu serve --install          # make the OS keep it running, then start it
```

- Jobs are files under `<machine state>/gpu/jobs/` (`queued/`, `running/`, `done/`, `logs/`),
  so anything that can write a JSON file can queue one.
- One job is in the lane at a time. The queue picks it: the first in priority order that may
  run now. While someone is at the machine only jobs within the light budget go; a heavy
  one waits in the queue, never blocking light work. Away, everything may go.
- Jobs on the model loaded last (`--model`) go ahead of others up to 10 points of priority
  above them, so the card is not reloaded between jobs that use one model.
- A job's `serve` dying under it puts it back in the queue on the next start, up to 3 runs.
- Watchdogs, each enough alone: the operating system (a systemd user unit, a launchd agent,
  or on Windows a task every five minutes plus a logon entry, all hidden, no administrator),
  and the all-projects worker, which starts `serve` on any pass that finds it gone.
- `serve` also turns the lane every few seconds, so idle servers stop and grants whose
  holder died are taken back even when no worker runs.

## A local model as an engine

A model server on the card can be one of a worker's engines, beside the cloud ones, not a
last resort. Name it in `agent.toml` like any http (or cli) engine, then tell the lane:

```toml
[gpu.tenants.local-model]          # the server, started with a grant and stopped when idle
start = "start-local-model"        # must return only once the server answers a request
                                   # (a lazily loaded model answers /health before it can)
stop = "stop-local-model"
process = "llama-server"

[gpu.engines.local-model]          # the engine's name in agent.toml
vram_mb = 22000                    # over the light budget: it runs only while away
priority = -10                     # the default: below every booked job
tenant = "local-model"             # the default is the engine's own name
away_only = true                   # only while nobody is at the machine, whatever the light
                                   # budget says: for a model that would crowd out their apps
```

When the router picks it, the worker asks the lane for the card without waiting. Granted,
the order runs on it and holds the card until the run ends; the server stays warm for the
next order until `idle_secs`, or is stopped at once when the card goes to someone else.
Not granted (booked work is ahead, the person is at the machine and it is too big for the
light budget, a full stop), the order goes straight to the next engine. A stopped server
does not make the engine "down": it starts on demand.

## Presence

`presence = "input"` (the default): keyboard and mouse decide, whenever they can be read. No
input for `active_secs` is away, whatever else is on the screen. `presence = "full"` also
counts a full-screen window, a call and snifrig's state file as someone being there. The
full stop holds the card either way.

## Usage

`ferry gpu usage [--days 7] [--json]`: per UTC day, hours the card was granted, the share of
the day, the number of grants, and hours by who used it. Every grant that ends is appended
to `<machine state>/gpu/history.jsonl`.

## Where state lives

The lane is a small file in machine state (`<machine state>/gpu/lane.json`, and the light
budget beside it in `light.json`) behind a file lock, so the worker and any number of `ferry gpu` commands see one line. There is no
daemon. Whoever touches the lane turns it; the all-projects worker also turns it once per
pass, which is what stops an idle tenant when nobody is asking.

## Not in this slice

The dashboard panel, `ferry doctor` rows, stopping unmanaged holders after a grace period
(`enforce`) come as separate orders. The engine is
[`sched.rs`](../crates/ferryman-ops/src/sched.rs); the card-shaped part is
[`gpu.rs`](../crates/ferryman-ops/src/gpu.rs).
