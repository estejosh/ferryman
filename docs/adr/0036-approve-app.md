# ADR 0036: Ferryman Approve, an Android app whose taps are master signatures

## Status

Proposed. Step 1 of order approve-app-1201. Not accepted until Josh accepts it. No app
code exists yet; this describes a target.

(The order asked for 0035. That number is taken by the remote-MCP ADR, so this is 0036.)

## Context

Josh decided (1 Dec, q73): Telegram taps now; a dedicated sideloaded Android app for
tier-3 steps first, then every tap. A Telegram tap proves that someone holds the Telegram
session, nothing more (ADR 0008, ADR 0018). The app has to prove it is Josh.

Ferryman already has the pieces: master-signed, scoped, revocable delegations to a
named key (`delegation.rs`, `ferry team delegate`/`revoke`), signed files that any peer
verifies, and a roster. The app is one more delegate whose key cannot leave a phone and
cannot be used without a fingerprint.

## Decision

### The approval key

- Generated on the phone in Android Keystore, StrongBox where present, else the TEE.
  Non-exportable. Every use requires biometric (fingerprint/face) authentication
  (`setUserAuthenticationRequired(true)`, per-use, no validity window, invalidated when
  biometrics are re-enrolled).
- Algorithm: ECDSA P-256. Keystore has no dependable Ed25519 across the phones in use, so
  Ferryman's verifier gains P-256 as a second key type for delegates and for decision
  files. Nothing else about identity changes; the master key stays Ed25519.
- Admitted once, from beastly, by the master: the phone shows its public key and a short
  code (QR); Josh runs the admit in the dashboard (no command line needed), which writes a
  normal master-signed delegation for that key. It has its own name (`approve-<phone>`),
  appears on the roster, and is listed in the dashboard with last-seen time.
- Scopes: only `approve` (and `deny`) on named step kinds. It cannot create orders, issue
  delegations, or sign releases. A delegate cannot delegate (existing rule).
- Lost phone: revoke from the dashboard. That writes a master-signed revocation, exactly
  as for any delegate. Once a verifier holds that revocation, it refuses every decision
  from the key, whatever the decision's `at` says. The phone's clock is never trusted to
  order a decision against a revocation.
- Biometrics prove that an enrolled fingerprint or face matched, not which enrolled person
  it was. The phone must be used by Josh alone, with only his biometrics enrolled.

### The decision file

Each tap writes one signed file:

```text
<channel>/decisions/<ask-or-order id>.<key name>.json
  id        the ask/order id being decided
  verdict   approve | deny
  shown     SHA-256 of the exact text the app displayed (summary + diff summary)
  at        time on the phone (advisory only; see below)
  expires   time after which the decision is void, set by the phone; signed
  nonce     random, one use
  sig       ECDSA P-256 over all the fields above, including expires
```

Ferryman verifies it like any signed file: the delegation exists and the verifier holds
no revocation for it, the key matches the roster, the scope covers this step kind, the
verifier's own clock is before `expires`, and the `shown` hash equals the hash Ferryman
computes for the same item (so a tap approves what was displayed, not whatever the item
later became; if the item changed, the decision is refused and the app re-prompts). A
nonce is accepted once. A refusal says why.

The verifier decides order from what it has seen, not from the phone's `at`. A decision
is accepted only if the verifier has no revocation for the key when it verifies the
decision. `expires` is signed, so the phone cannot extend it after the fact.

### Transport

The app talks to the channel over iroh peer to peer, with the VPS relay as the fallback.
No Telegram, no Firebase, no push service. The app fetches the list of waiting taps and
posts decision files; it never sees secrets or file contents beyond the summary. An
offline phone queues decisions locally and sends them on reconnect. Queued decisions go
stale: each carries the item's `shown` hash and an expiry, so a late one on a changed or
closed item is refused, not applied.

### The app (step 2)

Kotlin, minimal: a list of waiting taps; a detail screen with the diff summary; Approve and
Deny, each behind a biometric prompt. No settings beyond "forget this device".

### Ferryman side (step 2)

Ferryman accepts app-signed decisions as master approval for the scoped step kinds.
Tier 3 becomes "app-only" when Josh switches that on in the dashboard; until then Telegram
taps still work. Switching it on is itself a master-signed setting, and while it is on a
Telegram tap on a tier-3 step is refused with a message saying to use the app. The switch
is per tier so it can be rolled back by the master.

### Releases and signing

Release signing stays Josh's. He signs the APK; the fleet never holds the keystore or
passphrase (RULES.md). The app does not sign releases of anything; ADR 0018 is unchanged.

## What this does not defend against

- A phone unlocked and handed over with the owner's biometric enrolled for someone else.
  A tap approves what was shown; the user still has to read it. Biometric proof does not
  name the person; a second enrolled person on the phone is out of scope.
- A compromised phone OS that shows false text with a true hash. Keystore protects the key,
  not the screen. Android Protected Confirmation (where present) is a later hardening.
- Deleting a revocation file in a synced folder; the same limit as every master-signed
  record (see `delegation.rs`). The decision's expiry bounds it.

## Consequences

- One new key type (P-256) in the verifier, with tests; the decision file is a new signed
  record kind.
- A new repo or directory `android/approve` with its own build; CI keeps it separate so
  Rust CI is unaffected.
- Telegram stays as the doorbell (ADR 0018); the app is what authorises.

## Done when

1. Josh accepts this ADR.
2. The app builds an APK.
3. An end-to-end test approves a test ask: app-signed decision, verified by Ferryman,
   with a wrong hash, a revoked key, a replayed nonce and an expired decision each refused.

## Open questions for Josh

1. Is Android Protected Confirmation worth requiring on phones that have it?
2. Should "forget this device" on the phone also write a revocation request, or only the
   dashboard revokes?
