# Charon deploys from tested main

The deployer that actually runs is **not in this repo**:
`/home/ubuntclaw/ferry/tools/selfheal/selfheal.py` on grouchly (`X:\ferry\tools\selfheal\beastly.py`
is beastly's own). It is a fleet script, outside git, edited in place with `.bak-<date>-<feature>`
copies kept beside it. `scripts/selfheal-grouchly.py` here is a read-only mirror of that live
file, kept byte-identical so the change can be reviewed and reinstated; it is never executed
from this repo.

## What the deploy does for Charon

`install_charon(want)` is called from `deploy_run` immediately after the new ferry binary is
installed and the worker restarted — so only after that deploy's own tests have passed:

1. `python3 scripts/charon_test.py` in the deploy's checkout (`BUILD_DIR`).
2. If it fails: log `charon: tests failed for <sha>: <tail>; old copy retained` and return,
   leaving `~/.local/share/charon/` untouched.
3. If it passes: copy `scripts/charon.py` and `scripts/charon-prompt.md` into
   `~/.local/share/charon/` via `<name>.new` + `os.replace`, so a half-written file is never
   left behind.
4. `systemctl --user restart charon.service`.
5. Log `charon: installed <sha>`.

Failure at any later step logs the reason (`charon: installation failed …`,
`charon: restart failed …`) and never aborts the rest of the deploy.

## Keeping the mirror honest

Whoever edits either copy updates the other in the same change. To check:

    diff -u scripts/selfheal-grouchly.py /home/ubuntclaw/ferry/tools/selfheal/selfheal.py

## Evidence it runs

`~/.local/state/ferry-selfheal/selfheal.log`, every successful deploy since it was added:

    2026-12-13T23:47:46Z deploy: installed e6e6df48 (was b1e9dda5); worker restart ok
    2026-12-13T23:47:47Z charon: installed e6e6df4800f796dc1116efb8832ffa8e7ed23759
    2026-12-14T01:19:20Z deploy: installed 9c0c5b8f (was e6e6df48); worker restart ok
    2026-12-14T01:19:24Z charon: installed 9c0c5b8fe278fa850bef96f5ca0d117a16471ba3
    2026-12-14T05:04:01Z deploy: installed 772f19d2 (was 9c0c5b8f); worker restart ok
    2026-12-14T05:04:05Z charon: installed 772f19d2be6f990af35d8971c7dec53ae225be19

`772f19d2be6f990af35d8971c7dec53ae225be19` is Forgejo `origin/main`'s head, and
`md5sum ~/.local/share/charon/charon.py scripts/charon.py` match at that commit: the running
Charon is main's Charon, not a hand-copied file.

## Opening a pull request from grouchly

Pushing a branch to `forgejo:estejosh/ferryman.git` works today over SSH (host alias `forgejo`,
key `grouchly-forgejo`). Creating the pull request through Forgejo's API does not: no Forgejo
API token is configured for any unit or agent on grouchly. That needs a bot account token with
`write:repository` (enough for `POST /api/v1/repos/estejosh/ferryman/pulls`) and no merge
rights. Not minted here.
