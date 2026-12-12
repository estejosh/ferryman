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
- `checks = []` turns the gate off for that project, in writing.

## The default gate

A project with no gate file still gets one, read from what the repo is at the base commit:

- `Cargo.toml`: `cargo fmt --all --check`, then `cargo check --workspace --all-targets`.
- `go.mod`: `go vet`.
- `package.json` with a `lint` script: `npm run lint`.

A default check that fails is run again at the base commit in a throwaway worktree. If it failed there too, it is the project's old debt: the check stays in the evidence, marked `already_failing`, for the reviewer to see, and is not held against the change. Only breakage the change caused refutes it. A project's own gate file is strict: any failure refutes.

## The review limit

A project with `improve.max_waiting` hand-ins (5 by default) waiting for review starts no new order until some are reviewed. The master's own orders and verifications are not held, and rework that was sent back is not a new start. The worker records the hold on the order, where everyone can read it.

## Clearing the backlog

`ferry channel triage` sorts a project's unfinished orders into superseded copies, stale self-improvement work, old work (over two weeks), hand-ins waiting on review, and live work. Reading changes nothing. `ferry channel triage --close <file>` kills only the ids in the file that are still in a closing bucket, each with its reason, so anything that moved on since the list was made stays open. `charon.py triage` runs the read over every project and writes the lists to `triage/` in Charon's state; `charon.py triage --close` closes them, and is run only after the master has seen the lists and said yes.

## How often the fleet needed you

Charon's daily health line ends with how many times the fleet needed the master in the last day: questions put to him (taps included, notices left out) and hand-ins that went to review, against the day before and the week's average. If that number does not fall, Ferryman is not yet doing its job.
