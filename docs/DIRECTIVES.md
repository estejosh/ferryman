# Directives: what changed since version N

The operator keeps a directives file with a `Version: N (...)` line and one `### Version N (date)` entry per change, newest first, and optionally a knowledge file whose lines carry ISO dates. Ferryman only reads them. Nothing is assumed: name them in the ferry root's `ferry.toml` (paths relative to the root, or absolute):

```toml
[directives]
file = "DIRECTIVES.md"
knowledge = "KNOWLEDGE.md"
```

- `ferry directives since <N> [--json]` prints the current version, every entry newer than N (oldest first), and the knowledge lines dated on or after version N's date.
- MCP `ferry_join` returns `directives`: the current `version`, and, when the session's last-seen version is older, `since` (one short line per entry) and a few knowledge lines. The last-seen version is the `directives_seen` argument, else what the agent last recorded. With neither, join says so and returns only the version.
- Joining records the version in the agent's presence (`directives_seen`, outside the signature). `ferry doctor` lists it per worker, and `ferry_join`'s `alive` rows carry it, so the head sees who is behind.
