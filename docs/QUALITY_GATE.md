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
- `pyproject.toml`, `setup.py` or `pytest.ini`: `pytest -q`.

A default check that fails is run again at the base commit in a throwaway worktree. If it failed there too, it is the project's old debt: the check stays in the evidence, marked `already_failing`, for the reviewer to see, and is not held against the change. Only breakage the change caused refutes it. A project's own gate file is strict: any failure refutes.

## Charon's review of code

Charon, the always-on head on grouchly, reviews code hand-ins itself, in the order of the layers above:

1. **Gate, no model.** It reads the checks the worker ran on the hand-in (layers 1 and 2, signed into the result's evidence). Any failure sends the work back naming the failed check. A default check marked `already_failing` is not this change's fault and does not count.
2. **Back to the worker, with what to fix.** The change is not where its checks run (hand it in as a signed patch), a check did not finish, there is no change to check, the diff is over 20,000 characters (split it), or an added line looks like a secret (use the vault). The master is never handed code to fix.
3. **Fault review.** Anything else is read by the model with the order and the diff, for faults only: bugs, behaviour the order did not ask for, lost data or swallowed errors, security holes, code that cannot work. Not style. The verdict is accept or send back with each fault named; a review that cannot settle is tried again the next day. A project with no checks configured is reviewed on its diff alone.
4. **The master decides, only when it is clean.** A change to secrets and keys, signing, sign-in, how releases are built or deployed, the fleet's safety rules, or tier 2 or 3 work is reviewed the same way; if the review finds no fault, Josh gets one yes or no in plain words. Yes accepts it, and it is merged once its tests pass; anything else sends it back. When these rules change, what earlier rules sent him is looked at once more.

A hand-in from before workers ran the gate has no gate result. Charon runs it with `ferry channel gate <id>` before step 1: the project's gate, the worker's own code, in a scratch work copy made from the worker's commits (when the checkout on Charon's machine has them) or from the signed hand-in patch on its base. One per wake, each check at most 15 minutes and the whole run 40, its build output kept in the scratch folder, everything removed afterwards, and none started with under 20 GB free; a hand-in waiting its turn is not sent to Josh. The answer is kept per revision, so a gate runs once. When the change is nowhere on that machine, or the project has no gate, the gate could not run and it goes to Josh.

An accept never merges by itself. `scripts/fastlane.py` runs every five minutes on Charon's machine, with no model: a hand-in whose newest verdict is a signed yes from someone other than its author, given after the patch was signed and on the round that was handed in, is put on top of the project's main in a checkout of its own, the gate and the project's tests run on the result, and it is pushed to Forgejo (never forced). A conflict or a test that fails only with the change goes back to its author with the reason. It leaves alone, and lists in `lane.json`, a yes that only passed the work on, code in the areas only the master approves (step 4) without his yes, improvement orders (two keys), paused orders and orders listed in `lane-hold.json` beside `lane.json` (`{"project/order": "why"}`; delete the line to let it go). Projects that land their own work are not listed at all. The tests run with their temp folder outside the ferry root and with the fleet, comms and secrets folders read-only (`bwrap`; without it nothing is tested or landed). What lands is the exact patch that was approved, and the approval is read again just before the push. A patch that still applies though the same change, or newer work with the same title, is on main waits for a person. Accepted code that is still not on main a day later is told once in the day's digest, one line per project (a walled project hears it only in its own channel). The review runs inside Charon's spending limits and its `per_wake_items`, and one wake's call carries at most 120,000 characters of diff; what does not fit waits for the next wake, unjudged.

## The review limit

A project with `improve.max_waiting` hand-ins (5 by default) waiting for review starts no new order until some are reviewed. The master's own orders and verifications are not held, and rework that was sent back is not a new start. The worker records the hold on the order, where everyone can read it.

## Clearing the backlog

`ferry channel triage` sorts a project's unfinished orders into superseded copies, stale self-improvement work, old work (over two weeks), hand-ins waiting on review, and live work. Reading changes nothing. `ferry channel triage --close <file>` kills only the ids in the file that are still in a closing bucket, each with its reason, so anything that moved on since the list was made stays open. `charon.py triage` runs the read over every project and writes the lists to `triage/` in Charon's state; `charon.py triage --close` closes them, and is run only after the master has seen the lists and said yes.

## How often the fleet needed you

Charon's daily health line ends with how many times the fleet needed the master in the last day: questions put to him (taps included, notices left out) and hand-ins that went to review, against the day before and the week's average. If that number does not fall, Ferryman is not yet doing its job.
