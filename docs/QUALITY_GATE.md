# The quality gate

Work is checked by programs first and read by a model last, so a hand-in that fails a cheap check goes back to the project without spending a model's time, and never reaches a person.

## The layers, in order

1. **The order's own checks.** The commands its acceptance criteria or `checks` name, at most three.
2. **The project's gate.** The checks in `.ferryman-gate.toml` at the root of the work repo, run in the order listed and stopped at the first failure. Only on work that changed something, and only when the order's own checks passed.
3. **Evidence.** Git facts: commits, diff, the hashes the answer names.
4. **Contract.** The result's shape, when the order sets one.
5. **Model review.** Reads only work that passed everything above, looking for faults.

A failing check in layer 1 or 2 makes the evidence refuted, and review sends the work back on that evidence alone.

## The gate file

```toml
checks = ["cargo fmt --all --check", "cargo clippy --workspace --all-targets -- -D warnings", "cargo test --workspace"]
```

- Cheapest first: a format check fails in seconds, tests can take minutes.
- Each line is read like an acceptance check. Only known check programs run (`cargo`, `npm`, `pnpm`, `yarn`, `go`, `pytest`, `make test`/`make check`) with their flags, never a shell line. At most six.
- The file is read from the commit the work started from, so a change cannot loosen the gate it is judged by.
- A file that does not parse is reported in the worker's log, and the gate does not run.
- No file means no project gate: layers 1 and 3 to 5 still apply.

## The review limit

A project with `improve.max_waiting` hand-ins (5 by default) waiting for review starts no new order until some are reviewed. The master's own orders and verifications are not held, and rework that was sent back is not a new start. The worker records the hold on the order, where everyone can read it.
