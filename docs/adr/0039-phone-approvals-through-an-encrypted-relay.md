# ADR 0039: Phone approvals through an encrypted relay on the VPS

For the plain-words version of how this applies to releases specifically — the one-time
setup and what happens per release — see [PHONE_RELEASE_SIGNING.md](../PHONE_RELEASE_SIGNING.md).

## Status

Proposed, 7 Dec 2026. Josh chose this (question 255, options 1 and 3): he will be away from
beastly and grouchly, and approving from the phone has to work with both of them off. Builds
on ADR 0036 (the phone's own approval key, on branch `approve-app`), ADR 0018 (releases),
ADR 0035 (the VPS as the remote) and `delegation.rs`.

## Context

Today the phone app is a remote control for beastly's dashboard. It holds a secret behind
the fingerprint that unlocks a sealed copy of Josh's operator key on beastly, and beastly
signs. With beastly off, the app, the approval list and the notifications all stop.
Telegram keeps running on grouchly, but it stops when grouchly is off too.

Moving the dashboard to ferryvps as it is would put Josh's key and every project's orders on
a rented server. Josh wants neither: the VPS only relays, and it only holds ciphertext.

## Decision

### 1. The phone signs (ADR 0036, adopted with one change)

- The phone makes its own key in Android Keystore: StrongBox where present, else the TEE.
  The key can't be exported, and every use needs a fresh fingerprint. Following 0036 it is
  ECDSA P-256, because StrongBox has no Ed25519. The verifier gains P-256 for delegate keys.
- **Change from 0036:** no PC is needed to admit it. Josh does it once from the phone while
  beastly is up and reachable over Tailscale: the app's "Make this phone a signer" sends the
  public key over his existing device sign-in, and beastly, which holds his operator key
  unlocked for that session, puts the key on every project's roster as `phone-josh` (role
  `delegate`, by public key only, as ADR 0030 allows) and signs a delegation for it in every
  project where Josh is the master. Scopes: `improve` (answering asks), `review` and
  `orders`, plus `release` (below), for 30 days. The app renews it before it runs out, from that same screen, the
  next time beastly is reachable.
- Releases: the phone key may also approve a release (Josh, 7 Dec, question 257). This is
  a new delegation scope, `release`, granted to the phone key only; the release approval
  verifier (ADR 0018) accepts a `release` delegate's approval of the exact commit, signed
  `josh via phone-josh`. No other delegate gets it.

### 2. The relay on ferryvps holds ciphertext only

A small service, `ferry relay`, with one public name (`relay.ferryman.im`) behind the
existing caddy. It stores opaque blobs in three mailboxes:

| Mailbox | Written by | Read by | Holds |
|---|---|---|---|
| `asks` | home machines | the phone | the open ask list, sealed |
| `answers` | the phone | home machines | signed answers, sealed |
| `app` | home machines | anyone | `version.json` and the APK, so updates work with home off |

- **Sealing:** age, to X25519 recipients. Asks are sealed to the phone's key; answers to
  every home machine's key (the roster's `encryption_key`, already there for
  recipient-bound secrets). The phone's X25519 key is software, wrapped by a Keystore key
  that needs the fingerprint, like the app's vault today. The VPS never has a key that
  opens anything.
- **What the VPS can see:** blob sizes, times, and which device talked to it. Not project
  names, ask text, or answers.
- **Who may write:** every request is signed by a roster key (a home machine's agent key,
  or the phone's key), over the method, path, body hash and time. The relay keeps a copy
  of the public keys it accepts, pushed by a home machine and signed by Josh's operator key
  at admit time. Unsigned requests are refused, and a request time more than 5 minutes off
  is refused. The APK is public and its signature is checked by Android.
- **Limits:** 1 MB a blob, 10,000 blobs, 30 days, a request rate per key. The relay is a
  mailbox and has no other state.

### 3. Home machines sync when they're on

`ferry relay sync` runs in the watchdog on beastly and as a user service on grouchly, every
minute while it's up:

1. It builds the ask list (the same `approval_list` the dashboard serves), seals it to the
   phone and uploads it, replacing the old one.
2. It downloads new answers, opens them, verifies the phone's signature and delegation the
   way every machine verifies a delegate, and writes each answer into its channel as a
   normal answer file (`josh via phone-josh`). Channel sync carries it to the other machine.
   An answer for an ask that has changed since the phone showed it is refused (the `shown`
   hash from 0036).
3. It uploads the APK and `version.json` when a new phone build exists.

Either home machine can do this alone. Both doing it is safe: answers are files named by
ask, and the first one wins.

### 4. The phone

- The ask list comes from the relay. Approve, Deny and Answer sign with the phone key (one
  fingerprint) and seal to the home keys. While home is off, answers wait on the relay and
  the app shows "sent, applies when a home machine is on".
- The background check polls the relay every 15 minutes (Android's minimum) and raises the
  same notifications it does today.
- The updater reads the relay's `app` mailbox, then falls back to beastly. Updates still
  install themselves (Josh's rule).
- The current dashboard path stays: when beastly is reachable the app uses it as now.

## What this does not defend against

- A home machine that is compromised: it holds keys that open the asks. Same as today.
- Delay: an answer given while both home machines are off does nothing until one comes back.
  Approving is instant; acting on it waits for a machine.
- Traffic analysis on the VPS: it sees when Josh is answering.
- Everything listed in ADR 0036 (a phone handed over, a lying screen, a deleted revocation).

## Order of work (Josh, 7 Dec, question 258: he may leave at any time)

The smallest path that lets him approve with both home machines off ships first:
relay server (3) and the steward taps (6) in parallel with the verifier (1); then the
admit endpoint (2) and sync (4); then the app (5) and the judges (7). The steward asks go
out as soon as the relay builds, before the app is done.

## Steps (filed as Ferryman orders)

1. Verifier: P-256 delegate keys and the `shown` hash on answers, with tests. (0.5 day)
2. Server: the "make this phone a signer" endpoint (roster by public key + delegation in
   every project, renewal). (0.5 day)
3. `ferry relay`: the server, its limits, and signed requests, with tests. (1 day)
4. `ferry relay sync` for beastly and grouchly. (1 day)
5. Phone: the Keystore key, the signer screen, the relay list, sealed signed answers, the
   updater fallback. (1.5 days)
6. Steward on ferryvps: DNS for `relay.ferryman.im`, a caddy route, a systemd unit for
   `ferry relay`. **Tier 2**, Josh taps. (0.5 day after step 3)
7. Before release: non-technical judges try the new app (setup, approving with home off,
   answering, a lost phone) and the end-to-end test from 0036 passes against the real relay.
   (0.5 day)

About 4 working days with the fleet on it. A full dashboard on the phone comes later.

## Done when

With beastly and grouchly both switched off, Josh approves an ask on his phone, and when
either machine comes back the answer is in the channel, signed `josh via phone-josh`, and
the worker acts on it.

## Amendment, 8 Dec 2026: one relay for every Ferryman owner

Josh, 8 Dec, question 272 (option a): "How will others get it to work on their systems?"
`relay.ferryman.im` becomes a shared relay for every owner, not Josh's alone. Shipped so
far (relay 1/7 to 6/7, PRs 193 to 197) is single-owner: the relay starts knowing one
master key, and the app's fallback addresses are Josh's computers. That stays working
until the steps below replace it.

### Decision

- **An owner is a key, nothing else.** A mailbox is named by the owner's id: the SHA-256
  of their master's Ed25519 public key, in hex. The owner's first key list, signed by that
  master key, opens the mailbox; nobody registers, and nobody but that key can change who
  writes there. The relay still holds no key that opens anything. Routes become
  `/v1/o/{owner}/keys|asks|answers`; the single-owner routes stay as an alias for the owner
  the relay was started with, so beastly and Josh's phone keep working through the switch.
- **Limits are per owner,** on top of the global ones: 100 MB, 2,000 blobs, and a request
  rate per key, as now. New owners are rate-limited per IP address (a few a day). A
  full owner is refused with 507, and no other owner is affected.
- **The app files are one, not per owner.** `/v1/app` stays the official Ferry build, put
  there only by the release owner (Josh's master key, given at start). An owner who builds
  their own app sets their own update address.
- **The pairing code carries the addresses.** It holds the computer's address, the relay's
  address and the owner id. The app saves all three and builds no address from anything
  else: the fallback list of Josh's computers (Address.kt) goes, except as a migration for
  a phone paired before this change (it keeps what it saved).
- **Self-hosting stays a setting.** `ferry relay serve` runs the same server for one owner
  or many; `ferry relay sync --url` and the pairing code point at it. The default is
  `https://relay.ferryman.im`.
- **What the VPS can see** grows by one thing: which owner ids exist and how much each
  uses. Still no names, no ask text, no answers.

### Steps (filed as Ferryman orders, high priority)

8. `ferry relay`: owner mailboxes, the alias for the starting owner, per-owner limits,
   new-owner rate limit, release-owner-only `/v1/app`, with tests (another owner can read,
   write or replace nothing of yours; a full owner hurts nobody else). (1 day)
9. `ferry relay sync` and "make this phone a signer" use the owner routes; the relay
   address comes from config, default `relay.ferryman.im`. (0.5 day, after 8)
10. Pairing code v2 (computer, relay, owner id) and the app reading it; Address.kt's
    fallbacks only for phones paired before. (1 day, after 9)
11. Steward on ferryvps: the new relay binary, Josh's mailbox moved under his owner id.
    **Tier 2**, Josh taps. (after 8)
12. Docs: setting up the phone for a new owner, and running your own relay. (after 10)
13. Judges: a non-technical new owner, on their own computer, pairs a phone and approves
    with their computer off, through `relay.ferryman.im`. (after 10 and 11)

### Done when

Someone who is not Josh runs `ferry enable`, pairs their phone with the code, switches
their computer off, and approves an ask on their phone; when the computer is back the
answer is in their channel. Josh's phone and machines kept working throughout.

## Amendment, 9 Dec 2026: every approval is signable from the phone and from the PC

Josh, 9 Dec: if the owner must be at their PC to sign, that defeats Ferryman's premise. This
is a firm principle from now on:

- **Requiring the owner to be at the PC to sign defeats Ferryman's premise.**
- **Every approval type can be signed from the phone and from the PC** (the dashboard, and the
  tray app, which opens the dashboard). No type may be limited to one of them.
- **Each phone approval shows the exact action and needs a fingerprint every time.** The card
  says in plain words what Approve does ("Seat prism-chat as a Member of prism.", "Make
  grouchly head agent of hone", the exact engine-policy change), the answer's `shown` hash
  binds those words, and the app asks for the fingerprint on every answer, naming it.
- **No new feature may require the PC (or only the phone) to sign**, and reviewers must flag
  any change that does.

This replaces the old list of dashboard-only questions (engine policy, head, seat, review
delegation; `questions::on_the_phone`). Only the daily digest stays off the phone, because
it is a notice, not a question.

### How a phone answer takes effect with no master key at home

Nothing at home holds the master's key unattended, so the answer itself is the authority,
and every machine checks it rather than trusting the machine that filed it:

- An answer carries an effect only when it is the master's, given after the ask, and signed by
  the master's own key (dashboard) or by a phone (P-256) key under the master's `improve`
  delegation, naming what it was shown. A bridge's answer never does. The phone's delegation
  is judged at the time of the answer, so an approval outlives the delegation's expiry; a
  revocation ends it.
- The verifier writes the card's words itself from what it checks and requires the card to
  say exactly that, so an asker cannot show one action and have another approved.
- Seat: an Approve to `seat-<alias>` makes the name a Member (a master-signed level still
  comes first). Head: the agent claims on the Approve to `head-<agent>`, carried whole in its
  head file. Review: an Approve to `review-<agent>` is a `review` delegation in that project
  only, until the agent is revoked or a later delegation file decides. Contract: a Lock on the
  contract's card locks exactly that digest; the adversary's say is taken when the phone
  answer is filed, and on the dashboard by the normal lock.
- Engine policy: each card that changes the policy has its exact change written beside it
  (`policy-changes/<question>.json`) and spelled out on the card; an approval after the
  signed policy applies exactly that, and never the adversary's terms. A card asked before
  this existed stays on the dashboard. `ferry engines policy set ... --ask` files such a card.
- The dashboard path is unchanged: it still signs the grant, the words, the delegation and
  the policy with the master's key, and now locks or rejects a contract when its card is
  answered there.

What this does not defend against, beyond the list above: a peer who can write the channel
can delete an answer or a change file, which undoes that derived effect (the same limit as any
signed record in a synced folder); and a replaced phone key no longer verifies the old phone's
approvals, so the master re-approves what should stand.

## Amendment, 9 Dec 2026 (card 285): custody

Josh, 9 Dec, card 285: "Yes, key service on beastly." Some approvals cannot be carried by the
answer alone, because what they make needs the master's own signature: setting up a new
project (it has no master yet, so nothing in it can delegate) and changing the relay key list
(the relay and every home check it against the master's key). Beastly may now hold the
master's key and sign exactly those, and only after the master approved them.

- **The custodian** runs inside the dashboard process on beastly, which the watchdog already
  keeps alive (`dashboard_watch`). Every 30 seconds it reads the fleet home's custody cards. A
  card counts only when `questions::approved` holds: an Approve from the master's own key (the
  dashboard) or from the phone's key under its `improve` delegation, bound by `shown` to the
  words the verifier writes itself. It then does that action once with the master's key.
- **What it may sign**, and nothing else (there is no call that signs bytes for a caller):
  - `project-setup`, id `setup-<project>`: "Set up <project> under you: you become its master,
    the fleet's workers may work it, and your phone may answer its cards." It declares the
    master, grants the head project's workers (as `ferry intake accept` does), pins the focus,
    and delegates the phone in that project (the scopes "make this phone a signer" grants).
  - `relay-home`, id `relay-home-<machine>`: "Let <machine> pass your phone's cards and answers
    through the relay, as <first home> does." It signs a relay key list adding that machine as
    a home, with the keys the machine signed for itself beside the card
    (`fleet/custody/relay-home-<machine>.json`, which counts only if the master admitted that
    machine to the fleet and the key is the one the fleet roster holds).
  The cards are asked in the fleet home, which the master masters (`ferry custody ask setup
  <project>`, `ferry custody ask relay-home <machine>` run on that machine). The relay sync now
  serves the fleet home's cards to the phone, and the dashboard lists and answers them; an
  Approve on the dashboard is done at once with the signed-in key, by the same code.
- **The switch.** The dashboard's "This PC signs" page (`/#custody`, usable from the phone over
  Tailscale) has a one-time "Turn on". It keeps the signed-in master's key on beastly and holds
  it; the first time, it also signs the phone's `improve` delegation in the fleet home (the one
  bootstrap done by hand). "Stop" deletes the kept key and drops it from memory. The passphrase
  goes from the browser to beastly over Tailscale, never through the relay. Windows only.
- **Storage.** The seed is sealed (XChaCha20-Poly1305) in `fleet/local/custody.dpapi`, which is
  never synced, under a random wrapping key kept in Windows Credential Manager, which Windows
  protects with DPAPI for Josh's account. So the key is back after a reboot without the
  passphrase, and work does not stop.
- **The log.** Every action is one JSON line in `fleet/local/custody.log`: time, project,
  card, action, who answered (`josh via phone-josh`), and what was signed (or why nothing
  was). The log is also the record that an approval was done, so nothing is signed twice.
  `ferry custody status` and the switch page show the last lines.

### The trade-off

- A stolen copy of the key file is useless off beastly's Windows account: the wrapping key
  never leaves Josh's DPAPI-protected credentials there.
- Anyone who controls Josh's Windows account on beastly can use the key, and so can anything
  that compromises beastly while the dashboard runs. That was already true while Josh was
  signed in to the dashboard; with the switch on it is true all the time. The custodian limits
  what it will sign, not what an attacker with the account could do with the key.
- Stop removes both halves. Turning it off is the answer to a lost or suspect beastly.
