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
- **CPU jobs:** suspended, not killed, and continued when the stop ends. Suspension is
  `SIGSTOP`/`SIGCONT` on Unix. **On Windows it is not available yet** (the call needs
  `unsafe`, which this crate forbids), so a CPU job there keeps running and `ferry sched
  stop` says so. There is no CPU-heavy lane in the code yet, so no CPU jobs are handed to
  the stop today.
- **Queued work** keeps its place in line and runs after the stop ends.

Remote and central-engine work keeps running. Only this machine's heavy work stops.

## How it ends

- `ferry sched resume`, or Resume in the tray: suspended jobs continue and the line starts
  again.
- **Three hours** (`LIMIT_SECS` in `ferryman_ops::fullstop`), whichever comes first. The
  worker checks this on every pass, so a forgotten stop does not hold the machine all night.
- Pressing Stop again while one is in force does not extend it.

## Where it is recorded

`fullstop.json` in the machine's state directory: when it started, when it ends, why, and
which jobs it suspended. It is a local file, not yet a signed entry in the channel. An
unreadable file counts as no stop.

## For developers

- Logic: `crates/ferryman-ops/src/fullstop.rs` (state, expiry, suspend/resume behind the
  `Suspend` trait; tests use a fake).
- GPU part: `Gpu::step_at` in `crates/ferryman-ops/src/gpu.rs`; `Lane::halt` in `sched.rs`.
- Tray button: `crates/ferryman-tray/src/main.rs`, which runs `ferry sched` so both paths
  are one code path.
