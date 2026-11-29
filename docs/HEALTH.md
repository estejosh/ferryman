# Plumbing health

The all-projects worker watches what the operator names in `[health]` of `<root>/ferry.toml`.
Nothing is built in: no machine, path, service or provider.

```toml
[[health.service]]
name = "sync"
check = "systemctl --user is-active --quiet sync"   # exit 0 = up

[[health.job]]
name = "hourly-import"
marker = "/var/lib/import/last-ok"                   # every good run touches it
max_gap_secs = 10800                                 # must have run in the last 3 hours

[[health.mount]]
name = "data"
path = "/mnt/data"                                   # must list, and not be empty
heal = "umount -l /mnt/data; mount /mnt/data"        # optional
```

- Once a minute the worker runs every check. A check that starts failing raises one `act`
  notice through `ferry notify` (source `health`); when it passes again, one recovery notice,
  also `act`, so it reaches the operator's chat (the ledger edits the failure message to say
  "is back"). A check that stays down says nothing more.
- A mount that fails its listing (stale handle, unmounted) is healed first: its `heal`
  command runs, then the mount is checked again. Only a mount that stays down is reported.
- `ferry health` prints every check and exits 1 if any fails. `ferry health heal` only heals
  mounts and exits 1 if one stays down: call it at the top of a container job's wrapper
  instead of carrying a copy of the repair in each wrapper.

Test: `cargo test -p ferryman-ops health` (a service that stops gives one notice, one more
after it starts; a stale mount is healed before it is reported; a job past its gap fails).
