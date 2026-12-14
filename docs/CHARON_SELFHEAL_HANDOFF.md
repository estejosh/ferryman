# Charon deploy, in the live selfheal deployer

The deployer that actually runs is **not in this repo**: `/home/ubuntclaw/ferry/tools/selfheal/selfheal.py`
on grouchly (`X:\ferry\tools\selfheal\selfheal.py` on beastly, its own `beastly.py`). It is a
fleet script, outside git, edited by hand with `.bak-<date>-<feature>` copies kept next to it.
`scripts/selfheal-grouchly.py` in this repo is a read-only mirror of that live file, for
review; it is not executed from here and must be kept byte-identical to the live copy by
whoever edits either one.

`install_charon(want)` (live file, called from `deploy_run` right after the ferry binary
install) already does exactly this: run `scripts/charon_test.py` in the deploy's checkout;
on pass, copy `scripts/charon.py` and `scripts/charon-prompt.md` to `~/.local/share/charon/`
and restart `charon.service`, logging `charon: installed <sha>`; on failure, keep the old
copy and log why. It has been running in production: `~/.local/state/ferry-selfheal/selfheal.log`
shows `charon: installed <sha>` after every successful deploy since it was added, most
recently `2026-12-13T23:47:47Z charon: installed e6e6df4800f796dc1116efb8832ffa8e7ed23759`,
matching that deploy's `deploy: installed e6e6df48 (was b1e9dda5)` line and the `main`
field in `/mnt/nvme-storage/repos/ferry/fleet/deploy/grouchly.json`.
