# The review lane: `ferry review`

Work is not slow to make; it is slow to close. `ferry review` is the head's queue across
every project under the ferry root on this machine, so results get a verdict instead of
piling up.

## What waits

A result waits when its order is awaiting review: a worker submitted it and nobody has
accepted it or sent it back.

```sh
ferry review queue          # a table
ferry review queue --json   # for machines
```

Columns: project, order, author, age, verification (`verified`, `unverified` or
`refuted`, from the worker's own evidence), the review engine's recommendation
(`accept` / `send-back` / `-`), the adversary's verdict (`pass` / `concern` / `block` / `-`)
and the project's focus tier (`ferry focus show`). Sorted by tier (focus first), then
verified before unverified, then oldest first.

## Closing by rule

```sh
ferry review sweep --dry-run     # the default: print what would close, change nothing
ferry review sweep --yes         # apply it
ferry review sweep --days 14     # stale after 14 days instead of the default 21
```

A result is closed by the first rule it meets:

| Rule             | Closes a result when                                              |
|------------------|-------------------------------------------------------------------|
| `landed`         | the commit it made is already on the project's main (the work landed another way) |
| `paused-project` | its project is in the `paused` focus tier                         |
| `stale`          | it has waited longer than N days (`--days`, else `FERRYMAN_REVIEW_STALE_DAYS`, else 21) |
| `unverified`     | its evidence says "no commit and no diff"                         |
| `blocked`        | the adversary said `block` **and** the review engine said send back |

The selfheal watchdog runs `ferry review sweep --yes --days 14` on every lead tick, so this
happens without anyone asking.

Each close is a signed `kill` interrupt on the order whose note names the rule. Nothing is
deleted and branches are kept. A sweep that cannot sign for one project reports it and
carries on with the others; the exit code is non-zero if any close failed.

### Which identity signs

You do not pass one. For each project the command takes the agents its roster has a
published key for, ordered master, then head, then the rest, and uses the first one whose
key this machine holds (in that project's attachment, any other project's, or the ferry
root). The held key must be the roster's key: a same-named key that does not match would
read as an impostor, so it is skipped. Sealed operator identities need a password and are
not used by the sweep. If nothing matches, the project is reported and left alone.

## Reading a result without the transcript

```sh
ferry review summarize <order> [--project <id>]
```

Asks the cheapest engine this machine may ask for five lines (what changed, proof, risk)
and caches them next to the result (`summary.<revision>.txt` in the order's folder), so
asking again is free. Engine choice follows the same rule as order labelling: only a
plain text endpoint, never a subscription engine unless the engine policy allows the
`chore` role, local before paid.

## Accepting past a contract mismatch

`ferry channel review --accept` refuses a result whose fields do not match the order's
`--require` list. The project's head or master can accept anyway:

```sh
ferry channel review <order> --accept --override-contract --notes "fields renamed, content is right"
```

`--notes` is required and the override, with the unmet fields, is written into the signed
verdict's notes. Anyone else is refused.

## For the head's agent

`ferry_catchup` (MCP) includes `review_waiting` (`count`, `oldest_days`) and a line under
`waiting_on_you` when results wait for a verdict.
