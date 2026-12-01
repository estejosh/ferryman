# Scores: how well a tool did a kind of job

Every reviewed revision gets one score file in the channel:

```text
<channel>/scores/<order>-r<revision>.json
```

Fields: `tool` (`engine/model`, e.g. `claude-cli/sonnet`), `engine`, `model`, `machine`
(when the worker reported it), `agent`, `job` (`kind@project`, e.g. `code-change@ferryman`),
`score` (0 to 1), `worker_score`, `reason`, `source`, `reviewer`, `reviewed_at`, `note`,
`wall_secs`, `load_secs`, `units_planned`, `units_done`, `grade`.

## Scores

| Verdict | `score` | `worker_score` |
|---|---|---|
| Accepted | 1 | 1 |
| Sent back: `quality`, `incomplete`, `wrong-task` | 0 | 0 |
| Sent back: `process` (harness failure: no commit, not handed in, not pushed) | 0.5 | 0 |
| Refused by the evidence check on its own (no reviewer) | 0 | 0 |
| Graded (`ferry`'s grades) | grade / 10 | grade / 10 |

A `process` failure is 0.5 for the model and 0 for the worker wrapper, so a harness bug does
not drive a good model away. When no model is known, `score` is the tool's own value (0).

## Reasons

`ferry channel review --reason quality|incomplete|wrong-task|process`. Without a reason, the
note decides (`ReviewReason::from_note`): a note that says "no commit", "not handed in",
"not pushed", "never pushed" or "changed_commits is false" (the harness's own words) is `process`; "wrong task" or "different task" is `wrong-task`; "incomplete",
"missing" or "partial" is `incomplete`; anything else is `quality`.

Not yet wired: the MCP review, the dashboard and the Telegram buttons still send no reason,
so they take the note's reason.

## Rules

- A later review of the same revision replaces the score.
- A grade replaces the score with grade/10 and keeps doing so after a later review.
- `ferry channel scores-backfill --workspace <p>` (or `--comms <dir>` for every channel)
  scores the live verdicts in `learnings.jsonl` that have no score yet. A live score is never
  replaced; an earlier backfill is. Benchmarks (`source = "eval"`) are skipped: they have no
  task or reviewer.
- The file is derived from the signed review and result it came from. It is not signed on
  its own.

## Consumers

The router (`router-reads-scores-1201`) and the idle-time GPU scheduler read `job`, `tool`,
`wall_secs / units_done` and `load_secs`. A job that yielded early has a small `units_done`:
compare seconds per unit done, not seconds per job.
