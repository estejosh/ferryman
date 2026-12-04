# Ferryman app protocol (version 1)

How to build any project so its web pages show up in the Ferryman dashboard's **Apps** page with one click.
Ferryman is the head: a person who runs Ferryman opens one dashboard and reaches every app of every project from there.
Nothing in this protocol is specific to one person's fleet. Any project, yours or anyone else's, follows the same rules.

## The short version

1. Put a file named `ferryman-app.json` at the root of your repo.
2. If your app has a web server, also serve the same file at `/.well-known/ferryman-app.json`.
3. Optionally serve a small status endpoint so the dashboard can show "running fine" or "needs you".

The dashboard finds the repo file by itself and shows the app under **Found in your projects** with an **Add** button. For an app on another machine, paste its address into **Add an app** and the dashboard reads the well-known file from it. Either way it is one click.

## The manifest: `ferryman-app.json`

```json
{
  "ferryman_app": 1,
  "apps": [
    {
      "id": "birderlands-web",
      "name": "Birderlands",
      "project": "birderlands",
      "description": "The game server's admin page.",
      "url": "http://127.0.0.1:8795/admin",
      "status": "/ferryman/status",
      "embed": false,
      "walled": false
    }
  ]
}
```

| Field | Needed | What it is |
|---|---|---|
| `ferryman_app` | yes | Protocol version. `1` today. A dashboard ignores a file with a version it does not know. |
| `apps` | yes | One entry per page a person would open. Most projects have one. |
| `id` | yes | Short, unique, lowercase letters, digits and `-`. Stays the same forever: the dashboard remembers apps by it. |
| `name` | yes | What a person calls it. Plain words, no version numbers. |
| `url` | yes | Where the page opens, `http://` or `https://`. In the well-known file it may be a path (`/admin`), read against the address it was fetched from. |
| `project` | no | The Ferryman project it belongs to, so the dashboard can group it. |
| `description` | no | One sentence on what you do there. |
| `status` | no | A status endpoint (below). A path is read against `url`. |
| `embed` | no | `true` if the page may be shown inside the dashboard. Default `false`: it opens in a new tab. Only set it if your page allows framing. |
| `walled` | no | `true` for client or confidential work. The dashboard then shows the status line only and never embeds the page. |

## The status endpoint

`GET` on the `status` address returns JSON:

```json
{ "state": "ok", "summary": "3 games running, last save 2 minutes ago", "needs_you": 0 }
```

| Field | What it is |
|---|---|
| `state` | `ok`, `warn` or `down`. |
| `summary` | One plain sentence a non-technical person understands. |
| `needs_you` | How many things wait on a person in this app. The dashboard shows it as a count. |

Rules for the status endpoint:
- Answer within 2 seconds. The dashboard waits no longer and shows the app as "not answering".
- No login. It is read by the dashboard's own server, not the browser.
- Never put secrets, client names, client material or personal data in it. Counts and plain words only. A walled project's summary is a count or a date, nothing more.
- If you have no status endpoint, the dashboard checks that `url` answers at all and shows "up" or "not answering".

## Sign-in

The dashboard never stores an app's password and never signs in for you. Clicking an app opens it; the app asks for its own login as it always does. That keeps each app's security its own, and it is why `status` must work without one.

## Where the dashboard looks

1. The root of every project repo this machine knows: `ferryman-app.json`. Found apps are offered with an **Add** button, never added silently.
2. An address you paste into **Add an app**: it reads `<address>/.well-known/ferryman-app.json`. If there is none, it adds the address as a plain link under the name you give.
3. Apps you added are kept in `apps.json` in your Ferryman folder (the ferry root). Remove one there or with its **Remove** button.

## Checklist for a project

- [ ] `ferryman-app.json` at the repo root, `ferryman_app: 1`, a stable `id` per app.
- [ ] The same file at `/.well-known/ferryman-app.json` if the app runs a web server.
- [ ] A status endpoint that answers in under 2 seconds, no login, no secrets, one plain sentence.
- [ ] `embed: true` only if the page allows framing.
- [ ] `walled: true` for any client or confidential work.
- [ ] The `url` is reachable from the machine the dashboard runs on (bind to the network the dashboard sees, or put it behind your reverse proxy).
