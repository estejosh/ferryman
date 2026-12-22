# Approving a release from your phone

This is the plain-words version of ADR 0039 for one question: how a release gets your
yes, and what you need to do, once, to make that work.

## Who signs what (resolved)

Your master key — the one on beastly — never touches a release. It is used exactly once,
when you turn your phone into a signer (below); from then on, **your phone has its own
key**, and that key signs each release you approve. Beastly's custodian (the "This PC
signs" switch, ADR 0039's card-285 amendment) is a separate, narrower thing: it only
signs two kinds of card — setting up a brand-new project, and adding a new home machine
to the relay. It never signs a release, with or without the switch on. So "the key stays
on beastly" is true for your master key, but the thing that actually signs a release
approval is the phone's own key, not beastly re-signing with yours.

If anything elsewhere says beastly signs releases with your key, that's out of date:
this page is the current answer.

## One-time setup

1. Make sure beastly is on and reachable (same Tailscale network as your phone).
2. Open the Ferryman app → **Make this phone a signer**.
3. Approve the fingerprint prompt once.

That's it. This does three things at once, for every project where you're the master:
adds your phone's key to the roster as `phone-josh`, and grants it the `release` scope
(along with `improve`, `review` and `orders`) for 30 days. The app renews this by itself
the next time beastly is reachable — you don't need to repeat step 2 unless the phone is
lost or replaced.

## What happens per release

1. Someone prepares a release at an exact commit.
2. Your phone gets a prompt naming the project, the version, and the exact commit.
3. You approve (or deny) with a fingerprint, same as any other phone card.
4. Your phone signs that one commit with its own key. The signature only ever covers
   that exact commit — approving one release never approves a later one, even if it
   looks similar.
5. Once a home machine (beastly or grouchly) is next reachable, the signed approval
   reaches the project's channel and the release proceeds.

If both home machines are off when you approve, the approval waits on the relay and is
picked up the moment either one comes back — approving is instant, shipping isn't.

## Getting the new build back onto your phone

Once a release is signed, the relay's `app` mailbox carries the new build: a home
machine uploads it there as soon as it's built, and your phone's updater checks that
mailbox (falling back to beastly directly if the relay has nothing newer). You don't
have to pull anything by hand — the update installs itself, the same as today.
