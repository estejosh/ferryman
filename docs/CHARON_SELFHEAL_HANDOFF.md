# Grouchly Charon deployment handoff

`scripts/selfheal-grouchly.py` is based on the live grouchly selfheal deployer
at `/mnt/nvme-storage/repos/ferry/tools/selfheal/selfheal.py`. After review and
merge, the fleet operator must reconcile it with that live file and install the
reviewed deployer there; committing this file alone does not change n8n's
forced-command target. Preserve any intervening live changes. The next successful
main deployment runs Charon's self-check before installing its two files and
restarting the user service. Confirm the full main commit in `selfheal.log` on
the `charon: installed` line. A failing check leaves the old Charon files in place.
