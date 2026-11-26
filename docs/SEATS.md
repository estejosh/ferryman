# Seats: one identity per chat session

A chat session (an AI app talking to Ferryman) used to sign as the machine's worker on the
command line and as a shared chat identity through MCP. Its orders looked like a worker's or
the head's, it had no charter, and a worker could claim its report seconds after it was filed.
A seat gives the session its own name, key and charter on one project.

```sh
ferry seat create <alias> --project <p> [--charter "what this session is for"]
ferry seat approve <alias> --project <p>     # the master's one tap (same as `ferry access set <p> <alias> member`)
ferry mcp serve --as <alias>                 # the connector signs as the seat
ferry channel order|claim|submit --as <alias> ...
```

- **Key and roster.** `create` mints the key in the machine keystore and puts the seat on the
  roster under role `seat`. First key wins; the master's name is refused. Until approved the
  seat is a Worker (claim, submit, talk); approval signs it in as a Member (file orders).
- **Never claimed by workers.** An order addressed to a seat, or filed by a seat with no
  address (a report or an ask), is offered to that seat alone (`work_for`), and a seat is
  offered nothing else. To have the fleet do work, a seat addresses a machine (`to`).
- **Charter.** Stored at `seats/<alias>.json` in the channel and returned by `ferry_join` as
  `charter`. It is the seat's own; a worker has none.

Nothing here names a machine, path, provider or person: the alias and the charter text are
the operator's.
