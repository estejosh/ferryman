# ADR 0034: The orchestrator keeps the keys

Status: proposed, 2026-12-01. Builds on 0013 (grants are renewable leases), 0014 (a role is
conferred), 0015 (encrypted per-agent keystores), 0016 (one seed, every identity derives),
0029 (timed access). Josh's decisions, 1 Dec 2026: keys first, then the fleet-wide log, then a
live Channels panel; access checks turn on one project at a time after a week of report-only.

## Context

Every agent already has its own ed25519 signing key, and leases, grants, renewal and revocation
exist as primitives (`lease.rs`, `ferry channel lease grant|renew|revoke|list`). Three things keep
them from meaning anything in the live fleet:

1. **Nothing issues or renews leases on its own.** ADR 0013 left "automatic renewal processes" out
   on purpose. So every live project runs `grants = "open"` (absent counts as open), and the gate
   in `master.rs` never fires.
2. **Keys sign, they do not limit.** An agent's key proves who wrote a file. It does not decide
   what the agent can reach outside the channel. Every agent on a machine reads the same
   Forgejo credential (the shared `forgejo` ssh alias) and the same `credentials.json`, filled
   from the plain-text `X:\ferry\secrets\.env`.
3. **Josh will not watch any of this by hand.** He said so: the orchestrator issues, rotates and
   revokes; he hears only when something is taken away.

## Decision

### 1. A key steward, inside the head's worker

The steward is a pass in the worker loop of whichever machine holds head (the same ten-minute
loop that runs the TTL pass). No new daemon, no scheduled task, no window (directive v21). It
runs only where this machine's agent is the project's declared master; elsewhere it is a no-op.

Each pass, for every project this master owns, for every agent in the roster:

| agent state | steward action | ledger kind |
|---|---|---|
| admitted, heartbeat < 24 h, no live steward lease | issue lease `steward-<agent>`, scope from its role profile, 26 h | `grant` |
| live lease with < 6 h left, heartbeat < 24 h | renew from now, 26 h | `grant-renew` |
| heartbeat 24 to 72 h old | leave it; the lease lapses by itself | none |
| heartbeat > 72 h | let it lapse and remove its Forgejo key (section 3) | `grant-lapse` |
| tripwire (below) | revoke at once, remove its Forgejo key, tell Josh | `grant-revoke` |

Tripwires: a signature from that agent fails to verify; it presents a different key under a
pinned name; the adversary returns a block verdict on its hand-in; it touches a path or repo
outside its scope (section 2 reports this); Josh revokes it from the dashboard or Telegram.

Scope comes from the agent's role (`examples/roles/*.roles.toml`, copied into the master folder),
never from what the agent asks for (0014). A lease never carries a `_PAID` key (directive v19):
the steward refuses to put one in scope, whatever the role file says.

Telegram hears about revocations and about a project switching to enforced. Nothing else.
Issuance and renewal are visible on the dashboard and in the ledger, not pushed to Josh.

### 2. Report-only first: `grants = "audit"`

A third value beside `open` and `required`. With `audit`, every check that `required` would make
is made, and a would-be denial is written to the ledger as `grant-would-deny` (who, what, which
scope was missing) instead of blocking. Work goes on.

When a project has run seven days in `audit` with no `grant-would-deny` the steward cannot explain
(an agent that genuinely lacked a lease because it was asleep counts as explained), the steward
calls `set_grants_required` for that project, writes `grants-enforced` to the ledger and tells Josh
in one Telegram line. One project per day at most, starting with the quietest. A project with
unexplained denials stays in `audit`, and the daily summary names it, with the fix.

Every live project moves from `open` to `audit` in the first release that has the steward.

### 3. Each agent gets its own read-only Forgejo key

Each agent derives a second ed25519 key from its seed, purpose `forgejo-ssh` (0016), kept in its
own keystore (0015) and never synced. Its public half goes into the agent's signed roster
profile. Signing and git access never share one key.

For each repo in an agent's live scope, the steward adds that public key to the repo on Forgejo
as a **read-only deploy key** titled `ferry:<agent>:<grant id>`. When the lease lapses or is
revoked, the steward deletes those deploy keys. A daily sweep removes any `ferry:` deploy key
whose lease is no longer live, so a missed pass cannot leave access behind.

Rotation: the derived key carries a generation number. On the first of each month, and at once
after any tripwire, the steward bumps the generation, the agent re-derives, and the old deploy
keys are deleted. The worker's git config points at the agent's own key, so the shared `forgejo`
alias stops being used by agents (the head keeps its own write access, RULES.md).

The steward holds one Forgejo API token, with permission to manage deploy keys on estejosh repos
only. It is sealed in the channel vault to the head's machines, never in `.env`, never printed.

### 4. Secrets follow the lease

`credentials.json` stops being one flat map for every agent. The worker injects a secret into an
agent's run only when that agent's live lease names it as `resource`. Moving the existing
`.env` values into the vault is its own step (Custodly is the target store), and comes after
sections 1 to 3.

## Order of work

1. `audit` mode and the steward's issue, renew, lapse and revoke pass, with tests. Every
   project moves to `audit`. (Order A)
2. Per-agent Forgejo deploy keys, the daily sweep and monthly rotation. Needs the steward's
   Forgejo token, set up by Ash on grouchly. (Order B)
3. The seven-day automatic switch to `required`, one project at a time. (Order C)
4. Secrets follow the lease. (Order D, after the vault move)

## What this does not do

It does not stop an agent from misusing access it legitimately holds within its scope; the
adversary and review do that. It does not prove a key belongs to the machine it claims until
someone checks a fingerprint out of band (SIGNING.md); the steward only admits agents the master
already admitted.
