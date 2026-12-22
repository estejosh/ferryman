# Approving a release from your phone

This explains what works today for release approval and phone updates, and what still
needs building. It is based on the dashboard and Android app code, not a promise that
the entire proposed release flow is complete.

## Who signs what

Today the release card comes from the home dashboard's approvals list. When you tap
Approve on your phone and confirm with your fingerprint, the dashboard on beastly signs
the approval with your signed-in operator key. Your key stays on beastly. The approval
names the version and exact commit; it does not approve a later commit. This is separate
from the "This PC signs" custodian, which handles project setup and relay-home cards.

The release verifier can accept a release approval signed by a delegated phone key, and
there is a test of that verification. The phone-key release signing and home-off release
card/answer path are **not built**. Do not rely on the relay to show or queue a release
approval while the home machines are off.

## One-time setup

1. Make sure beastly is on and reachable from your phone, and sign in to Ferryman.
2. In the app, choose **Make this phone a signer** and confirm with your fingerprint.

The computer adds the phone's key to projects you master and grants scopes including
`release` for 30 days. This enables supported phone-signed cards; it does not make the
phone sign release cards today. When the phone's permission needs renewal, the app asks
you to renew it with one fingerprint while the computer is reachable; it is not automatic.
If the phone is lost or replaced, its signer setup must be addressed again.

## What happens per release

1. Someone prepares a release at an exact commit. The approval card appears when its
   tests passed, the request is current, and it has not already been decided.
2. With beastly on and reachable, open the approvals list on your phone and review the
   release, version, commit and test information.
3. Tap **Approve** or **Deny** and confirm the answer with your fingerprint. The
   dashboard signs and records the answer using your signed-in key on beastly.
4. An approval applies to that exact commit. The release can proceed only after the
   approval and the other release checks succeed.

Release approval through the relay with the home machines off remains to be built.

## Getting the new build back onto your phone

The updater checks beastly first. If beastly has no newer build, it checks the relay's
app mailbox. A newer build is downloaded and handed to Android's installer. After a
manual installation, the first update requires you to allow Ferry to install apps and
tap to confirm the installation. The app requests unattended installation for later
updates, but Android can still ask for confirmation; follow the prompt if it does.

The signed release-to-phone update flow still needs an end-to-end check; a signed
approval alone does not establish that a build has been uploaded or installed.
