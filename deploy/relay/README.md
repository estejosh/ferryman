# Relay deployment handoff

The steward installs the Linux x86_64 `ferry` binary at `/usr/local/bin/ferry`,
creates the unprivileged `ferry-relay` user and group, installs the unit and Caddy
site snippet, and supplies `/etc/ferry-relay/relay.conf` with the master's name
and **public** Ed25519 key (64 hex characters):

```ini
RELAY_MASTER=josh
RELAY_MASTER_PUBLIC_KEY=<master-public-key>
```

The service listens only on `127.0.0.1:7880`; Caddy supplies HTTPS. The state
directory contains the accepted signed key list and mailbox files and must be
preserved across restarts. A master-signed list is required before clients can
use the mailboxes. Check the unit with `systemd-analyze verify` and the proxy
configuration with `caddy validate` on the target before enabling either.
