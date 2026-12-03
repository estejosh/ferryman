# Plan: serve the FeralTrek digest from ferryvps at digest.fu.observer

Status: proposed, 2 Dec 2026. Design only. Nothing has been changed on the VPS, in
DNS, in n8n, or in the feraltrek repository. Needs one yes/no answer from Josh (§11)
and, after that, one steward tap.

Order: `o-claude-ai-josh-1796250367914` (ferryman). Everything in §1 was checked from
grouchly on 2 Dec 2026 (`dig`, `curl`, `openssl`, the feraltrek checkout,
`KNOWLEDGE.md`, birderlands `server/DEPLOY.md`). Nothing was read off the VPS itself:
this session has no login there and must not attempt one until the steward confirms a
login exists (§2).

## 1. What is live today

- `digest.fu.observer` is a CNAME to `estejosh.github.io`, GitHub Pages answers 200
  (`server: GitHub.com`), and `https://estejosh.github.io/feraltrek/` 301s to
  `https://digest.fu.observer/`. Verified.
- `fu.observer` and a wildcard probe (`zz-probe-wildcard.fu.observer`) both answer
  `A 162.35.10.46`, so any subdomain already resolves to the box. The name is not the
  problem; the box has to have a route for it (§6).
- The zone is at Namecheap (`dns1`/`dns2.registrar-servers.com`). Verified.
- The box: 443 and 22 open, 80 shut (nothing answers there from grouchly). Verified.
- Caddy answers there: a 404 on `fu.observer` returns `server: Caddy`, and so does
  `birderlands.com`. Verified.
- Certificates are per-name Let's Encrypt, one SAN each, never wildcard:
  `CN=fu.observer`, `CN=bullship.xyz`, `CN=birderlands.com`, `CN=ferryman.im`.
  Verified with `openssl s_client`.
- Port 80 is shut, so Let's Encrypt cannot use HTTP-01 here. The house answer is
  TLS-ALPN-01 behind haproxy — birderlands `server/DEPLOY.md`: "Caddy site …
  (TLS-ALPN behind haproxy, like the other sites)". Consequence: the proxy route must
  exist **before** a new name can get a certificate (§6).
- The apex `fu.observer` already serves the FU.Observer site from this box (200,
  `last-modified: 2 Dec 13:45`), so the Creative side of this is the working example
  of what FeralTrek would get. Whether that block is `file_server` over a directory or
  a proxy to a machine at home could not be confirmed without logging in; the steward
  request says which.
- The feraltrek site is 380 KB of static files in `docs/`: `index.html`, 47 pages under
  `docs/p/`, 12 per-DAO feeds under `docs/feeds/`, `rss.xml`, `sitemap.xml`,
  `robots.txt`, `.well-known/nostr.json`. Built by `scripts/build_site.py`. Verified.
- Every absolute URL in that output comes from `config/project.json` → `site_url`,
  today `https://estejosh.github.io/feraltrek/`. Verified (`docs/robots.txt` still
  advertises the github.io sitemap). The site already has a single switch for this
  move, and it is that one value.
- `scripts/daily_post.ps1` runs `scripts/set_domain.ps1` before `build_site.py`.
  `set_domain.ps1` returns at once when `site_url` already equals
  `https://digest.fu.observer/`; otherwise it calls the GitHub Pages API and writes
  `docs/CNAME`. So setting `site_url` to the new host turns the GitHub step off by
  itself — no script has to be deleted to stop depending on GitHub.
- The daily job pushes to `origin`, which is `forgejo:estejosh/feraltrek.git`
  (verified `git remote -v`). GitHub is already only the relay's copy.

## 2. Who has access to the VPS, and how

- **Josh** — the InterServer account holder. The root password exists only in his
  email: not on any machine, not in the vault the fleet reads, never printed. Every
  root-level change on the box is his tap.
- **Cerberus** (`steward.ferryvps`) — the only administrative login. Projects never get
  root. Anything needing root is a short script filed with
  `sudo steward-ctl ask FILE REASON` and approved by Josh in Telegram; the script backs
  up, validates, and restores on failure.
- **One login per project**, each with its own key, its own home, its own tree:
  `bullship` (key `~/.ssh/ferryvps_bullship` on beastly, code in `/opt/bullship`, web on
  127.0.0.1:8100); `birderlands` (`/opt/birderlands-server`, 127.0.0.1:9464, with
  `ferryvps_edge`, `birderlands_publish` and `birderlands_service` keys on grouchly);
  `fructly` (venv + systemd on 127.0.0.1:8120, steward request
  `20261126-152550-0c206c`); `ferryvps_hooks` and `ferryvps_defense_limits` for their
  services. There is **no `feraltrek` login today**.
- `ferryman_rescue_ed25519` on grouchly is the rescue-drill key. Not used here.
- Access is ssh key only. No project password, no project root. fail2ban watches ssh,
  and the rule after the 21 Nov incident stands: nothing logs in on its own before the
  login is confirmed to exist. The steward checks with a command that answers plainly
  (`id -u feraltrek && echo EXISTS`) and reports it; only then does a key go in and a
  connection happen — by hand, once, watched. No retrying watchers: a handful of failed
  logins from the shared home IP blocks ssh from home for every machine,
  ferryman.im included.
- What this plan needs: exactly one new login, `feraltrek`, and one key for it kept
  where the others are (grouchly `~/.ssh/ferryvps_feraltrek`). The private half never
  leaves grouchly. This plan names the key; it never carries its value.

## 3. Web server in use

haproxy on 443 is the SNI router: it picks a backend by hostname and forwards the
stream to a Caddy listener on a loopback port, which is what holds the certificate and
does TLS-ALPN. That is the summary of birderlands `server/DEPLOY.md` ("Caddy site …
TLS-ALPN behind haproxy"), and each site is its own Caddy block bound to `host:port`
with its own upstream — `birderlands.honemesh.net:9455` → `127.0.0.1:9464` is the
documented example. The steward's request confirms the exact listener on the box.
Therefore:

- one name = one haproxy ACL + one backend + one Caddy site block + one loopback port;
- certificates come from Caddy/Let's Encrypt over TLS-ALPN-01, not HTTP-01 (80 is shut);
- a static site needs no application process and no systemd unit: Caddy's
  `file_server` is the web server.

No new package, no new firewall port, no new systemd unit on the box.

## 4. What goes on the box, and under whose name

One steward request (`vps:`, kind chore, project feraltrek) does all of this and
nothing else:

- user `feraltrek`: no root, no sudo beyond `steward-ctl ask`, home `/home/feraltrek`,
  no other project's group;
- `/opt/feraltrek-site` owned `feraltrek:feraltrek`, mode 755, holding `releases/` and
  `current -> releases/<UTC>-<sha7>`. Readable by Caddy (the content is public),
  writable by nobody else;
- `/usr/local/bin/feraltrek-deploy`, root-owned, mode 755 — the only thing the
  `feraltrek` key may run (§5);
- one line in `/home/feraltrek/.ssh/authorized_keys`:
  `command="/usr/local/bin/feraltrek-deploy",restrict,no-port-forwarding,no-agent-forwarding,no-pty,no-x11-forwarding`.
  The key deploys and does nothing else; it is not a login;
- the Caddy block:

  ```
  digest.fu.observer:9466 {
      root * /opt/feraltrek-site/current
      file_server
      encode zstd gzip
      header {
          X-Content-Type-Options nosniff
          Referrer-Policy strict-origin-when-cross-origin
      }
  }
  ```

  (9466 is the proposal; the steward picks an unused loopback port and says which);
- haproxy: `acl sni_digest_fu req_ssl_sni -i digest.fu.observer` with
  `use_backend digest_web`, backend `digest_web` → `server caddy_digest 127.0.0.1:9466`,
  placed so no existing rule catches the name first;
- both config files backed up with a `-pre-feraltrek-digest` suffix, validated
  (`haproxy -c -f …`, `caddy validate`), reloaded only if valid, and restored
  automatically if the reload fails;
- no change to any other site's block or ACL, no firewall change, no package, no n8n on
  the box.

Everything in this section is one approval, so the box is never left half-built.

## 5. Deploy: Forgejo push → n8n on grouchly → the box, no GitHub step

Two halves: a trigger in n8n, and a deploy script both sides share.

**Trigger (n8n on grouchly).** Workflow "FeralTrek digest deploy": Schedule Trigger
every 2 minutes → HTTP Request `GET http://127.0.0.1:3000/api/v1/repos/estejosh/feraltrek/branches/main`
(Forgejo, read token from the vault) → if `commit.id` differs from the last deployed
sha, call the loopback deploy API with that sha. Polling rather than a Forgejo webhook
because Forgejo runs in a container and n8n runs with host networking: a webhook would
need a container→host path and a change in Forgejo's settings, while a poll compares the
branch tip against what is shipped and therefore self-heals a missed event instead of
silently never deploying again. Cost: one small API call every two minutes.

**Work (on grouchly).** A loopback-only unit `feraltrek-deploy-api.service` plus
`/home/ubuntclaw/ferry/service/feraltrek-deploy-http.py` — the same shape as the two
loopback triggers n8n already uses (`ferry-backup-api.service`,
`grouchly-data-backup-api.service`). n8n cannot do this itself: its container has no
host filesystem. The script it calls, `scripts/deploy_ferryvps.sh`, lives in the
feraltrek repo so it is reviewed with the site:

1. `git fetch` into a dedicated deploy clone, `/var/lib/feraltrek-deploy/repo` (not a
   worker checkout), and read the tree at `<sha>`.
2. `git archive <sha> docs | tar -t` first: refuse if any path escapes `docs/`, if
   `docs/index.html` is missing, or if any file is over 8 MB. Only `docs/` can ever
   ship — never `data/`, `log/`, `vault/`, `.env`.
3. `ssh -i ~/.ssh/ferryvps_feraltrek feraltrek@162.35.10.46 push <sha>` with the tar on
   stdin. The forced command is the whole interface.
4. The receiver unpacks to `releases/<UTC>-<sha7>`, checks `index.html` and
   `sitemap.xml` are present, writes `deploy.txt` (sha and time — public, harmless, and
   what the health check reads), swaps `current` with `ln -sfn` + `mv -T` (atomic),
   keeps the last five releases, and prints `ok <sha>`.
5. Health check from grouchly after the swap:
   `curl -fsS https://digest.fu.observer/deploy.txt` must show the new sha, and
   `https://digest.fu.observer/sitemap.xml` must contain `https://digest.fu.observer/`.
   If either fails, the script calls `feraltrek-deploy rollback` (a second verb on the
   same forced command, so still no general login) and reports the failure.
6. Report: one line to feraltrek's channel through the same n8n→Ferryman path the other
   workflows use; failures alone escalate with `ferry notify --level act`.

Nothing in that path reads GitHub. The daily job keeps pushing to `origin` (Forgejo),
the site follows within two minutes, and the relay's copy stops mattering to it.

**One rule departure, stated so it can be overruled.** RULES.md puts recurring
automation on the n8n of the machine where the service runs — ferryvps n8n for a site
on ferryvps — and the order prefers n8n on grouchly. This plan follows the order: the
deploy source (a Forgejo clone), the project's deploy key, and the existing
loopback-trigger pattern are all on grouchly, and running it on ferryvps would mean a
Forgejo credential on the VPS or a key from the VPS back into grouchly, both worse. If
Josh prefers the rule, the same script runs unchanged on ferryvps n8n; only the trigger
moves.

## 6. HTTPS for digest.fu.observer

- Caddy issues the certificate for `digest.fu.observer` itself over TLS-ALPN-01 (80 is
  shut, so no HTTP-01), the same way every other name on the box is done.
- Order matters, because the challenge arrives before the certificate exists:
  1. haproxy ACL + backend to `127.0.0.1:9466` — SNI only, no certificate needed;
  2. the Caddy block listening on that port;
  3. only then the DNS move. The first HTTPS request afterwards triggers issuance, and a
     failure shows up as a TLS error rather than silently.
- Verify: `openssl s_client -connect 162.35.10.46:443 -servername digest.fu.observer`
  → `subject=CN=digest.fu.observer`, `issuer=…Let's Encrypt`; and
  `curl -sSI https://digest.fu.observer/` → 200.
- Certificates here are per-name and renew through Caddy; nothing to schedule.
- HSTS: fu.observer has none today, and `includeSubDomains` on a name that may later
  move would pin browsers to this box. Recommendation: no HSTS for 30 days, then
  `max-age=15552000` **without** `includeSubDomains`. (Bullship opts in today; that is
  not the house default.)

## 7. The DNS switch, from CNAME to the box

At Namecheap, in `fu.observer`:

1. A day before: set the existing `digest` CNAME's TTL to 60 s, so the old answer drains
   quickly.
2. At cutover: delete `digest CNAME estejosh.github.io`; add `digest A 162.35.10.46`,
   TTL 60 s. No AAAA: the box answers IPv4 only, and a leftover AAAA would black-hole
   the site for IPv6 clients.
3. Verify: `dig +short CNAME digest.fu.observer` empty; `dig +short A digest.fu.observer`
   → `162.35.10.46`; `curl -sS https://digest.fu.observer/robots.txt` shows the new
   sitemap URL; `dig +short A zz-probe-wildcard.fu.observer` still `162.35.10.46` (the
   wildcard untouched).

Who does it: Josh, or whoever holds the Namecheap account, by hand. The zone belongs to
FU.Observer (Creative topic); FeralTrek (Markets) gets one record, not the account, and
the fleet holds no Namecheap credential and will not be given one. This is the second
thing Josh does, after the steward tap.

At the same cutover, in the feraltrek repo: `config/project.json` →
`"site_url": "https://digest.fu.observer/"`, then let the daily job rebuild. That one
value fixes the canonical links, `rss.xml`, all 12 per-DAO feeds, `sitemap.xml` and
`robots.txt`, and — as §1 notes — makes `set_domain.ps1` a no-op so the GitHub Pages API
is never called again. It can be merged before the DNS move (for a few hours the Pages
copy would then advertise the new host) or at the same moment; which order is a detail,
not a risk.

## 8. Rollback

- **One release:** `feraltrek-deploy rollback` — `current` points back to the previous
  directory, and four earlier releases are on disk. The deploy script does this by
  itself when its own health check fails.
- **The whole move, in a minute:** put the CNAME back (`digest` → `estejosh.github.io`).
  GitHub Pages stays published and keeps its custom domain until the new host has been
  stable for a week, so this is a DNS edit and nothing else. Nothing on the box changes.
- **Take the VPS side out:** one steward request removing the Caddy block and the
  haproxy ACL, restoring the `-pre-feraltrek-digest` backups; then
  `/opt/feraltrek-site` and the `feraltrek` login can sit dormant or go.
- Never needed on rollback: a rebuild, a redeploy from GitHub, a restored backup, or a
  second change to the site's code.

## 9. Keeping Creative and Markets apart on one box

FU.Observer is Creative (`X:\ferry\creative\FU.Observer`, and the apex of fu.observer is
already served from this box). FeralTrek is Markets. On one server that separation is
made of owners and paths, not promises:

- two logins, `fu-observer` and `feraltrek`; two trees, each 750, owned by its own user
  and group, no shared group, no sudo, no root;
- two Caddy blocks, two haproxy ACLs, two loopback ports; no block names both hosts, so
  a reload for one cannot serve the other's content by accident;
- one deploy key per project, each pinned to its own forced command, so a Markets key
  cannot write into the Creative tree even if it were copied;
- separate n8n workflows and separate n8n credentials: the Markets workflow holds the
  feraltrek key only;
- separate backup directories, separate owners;
- the DNS zone stays with FU.Observer; FeralTrek's single record is set by the account
  holder, not by FeralTrek;
- shared, unavoidably: the OS, the root login (Cerberus), the haproxy config file, and
  Caddy's process with its ACME account. Each of those changes is its own steward
  request naming its own project, approved separately, so a Markets change can never
  ride inside a Creative tap.

This plan touches nothing FU.Observer owns except the single `digest` record; it does
not read its folder, its key, or its site.

## 10. Cost

Disk ~380 KB per release × 5 ≈ 2 MB, bounded. Memory 0: no process, no unit — Caddy is
already running. CPU: one API poll every two minutes and one `curl` per deploy.
Certificate free. New packages: none. New firewall port: none. The lasting cost is one
haproxy ACL and one Caddy block to keep correct.

## 11. The question for Josh

**Yes or no:** "Put `digest.fu.observer` on ferryvps as FeralTrek's own static site — one
`feraltrek` login, one Caddy block on a spare loopback port behind haproxy, an A record
at Namecheap replacing the CNAME to GitHub Pages, and an n8n workflow on grouchly that
deploys `docs/` on every Forgejo push to `main`, with no GitHub step?"

- **Yes** → three things, in this order: (1) the steward request goes in and you tap it
  in Telegram — the only root-level change; (2) the deploy path is built and tested
  against the box while the site still serves from GitHub; (3) you make the Namecheap
  change when the box is ready, and the site moves within a minute.
- **No** → nothing changes; the site stays where it is and this document is the record
  of why.
- **Yes, but on ferryvps n8n** instead of grouchly (§5) is a valid variant: say so and
  the trigger moves; the rest is identical.
- Two later yes/no's, each separate and not part of this one: turning GitHub Pages off
  once the new host has a week behind it, and (optional) a build stamp on the site so
  the served sha is visible to a reader.

## 12. What this plan does not do

No account created, no credential moved or copied, no root work outside the steward
flow, no change to any other site on the box, no GitHub change of any kind, no new
repository, and no change to feraltrek's daily job beyond the one `site_url` value at
cutover.
