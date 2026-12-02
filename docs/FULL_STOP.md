# Full stop

One switch that stops this machine's heavy local work for a meeting. Josh asked for it on
1 Dec 2026. He does not use a command line, so the **tray** has the button; `ferry sched`
is the same switch for scripts.

```sh
ferry sched stop [--reason "in a meeting"]   # press it
ferry sched status [--json]                   # is it on, and when does it end
ferry sched resume                            # end it now
```

## What happens when it is pressed

Within a few seconds, on this machine:

- **GPU lane:** no new grants. Every job holding the card is killed, and every tenant
  server the lane has up (for example a local model) is stopped, so the card's memory is
  free. This is the one place Ferryman kills a running job, and only because the person
  pressed this button. A checkpointed unit may be lost.
- **CPU-heavy work:** this machine's running engine processes are suspended (`SIGSTOP`),
  not killed, and continued when the stop ends. The worker lists each one in
  `<machine state>/heavy-jobs/<pid>.json` when it spawns it and removes it when the run
  ends, together with the process start time the OS reported; an entry whose pid now
  belongs to a different process is ignored and deleted, so a reused number is never
  suspended. Suspension is `SIGSTOP`/`SIGCONT` on Unix. **On Windows it is not available
  yet** (the call needs `unsafe`, which this crate forbids), so a CPU job there keeps
  running and `ferry sched stop` says so.
- **No new claims:** the worker's claim gate answers "a full stop is in force" for every
  lane, so nothing new starts while it holds. A suspended run is not killed for being
  silent or for taking longer than its timeout: neither clock runs during the stop, and its
  heartbeat keeps being written so the channel still sees a live run.
- **Queued work** keeps its place in line and runs after the stop ends.

Remote and central-engine work keeps running. Only this machine's heavy work stops.

## How it ends

- `ferry sched resume`, or Resume in the tray: suspended jobs continue and the line starts
  again.
- **Three hours** (`LIMIT_SECS` in `ferryman_ops::fullstop`), whichever comes first. The
  worker checks this on every pass, so a forgotten stop does not hold the machine all night.
- Pressing Stop again while one is in force does not extend it.

## Where it is recorded

- `fullstop.json` in the machine's state directory: when it started, when it ends, why, and
  which jobs it suspended. An unreadable file counts as no stop.
- Each press and each end is also a **signed entry in the fleet channel's ledger** (kind
  `full-stop` / `full-stop-end`), signed with this machine's identity, saying who stopped
  the machine, why, until when and how many jobs were suspended. A single-machine root with
  no fleet channel still stops; it just has nowhere fleet-wide to say so, and
  `ferry sched stop --json` reports `recorded_in_channel: false`.

## For developers

- Logic: `crates/ferryman-ops/src/fullstop.rs` (state, expiry, the local job list, and the
  channel record; suspend/resume behind the `Suspend` trait, and the process table behind a
  closure, so tests use a fake and no real processes).
- GPU part: `Gpu::step_at` in `crates/ferryman-ops/src/gpu.rs`; `Lane::halt` in `sched.rs`.
- Claim gate: `hold_off` and the run loop in `crates/ferryman-ops/src/agent.rs`.
- Tray button: `crates/ferryman-tray/src/main.rs`, which runs `ferry sched` so both paths
  are one code path.
- Lanes: the `gpu` lane is the only lane implemented today (ADR 0033's `cpu-heavy` and
  `local-text` lanes are not built). A lane added later asks `fullstop::holds()` before it
  grants, and lists its jobs with `LocalJob` so the stop can suspend them.

