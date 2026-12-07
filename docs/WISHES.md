# Wishes

Say "this should be built into <project>" anywhere Ferryman listens and it is saved as a
draft order, so the head can see it and turn it into work. No agent has to remember to file
anything.

## What counts

Every inbound path passes what a person says through one capture step:

| Path | Where it hooks in |
|---|---|
| `ferry channel send` | after the message is written; the reply is printed to the sender |
| MCP `ferry_talk post` | the reply carries `wish` |
| answers to `ferry_ask_human` | when the master answers, the asker is messaged |
| Telegram bridge | replaces the order the line would have become |
| mail lane | messages that arrive in a bundle; the reply is sent back to the sender in the channel |
| dashboard chat | the reply is added to the same thread |
| `ferry wish "<text>" [--project <p>]` | the same step, from the command line |

A message is a wish when it:

- starts with `/wish [<project>] <text>`, or
- contains a firm phrase naming a project this channel serves. Defaults: `build this into <project>`,
  `should be built into <project>`, `this should be in <project>`. A phrase naming some other word is not a wish.
- contains a soft hint (`should be built in`, `we should build`, `would be nice if`). Soft matches are
  never filed silently: the person is asked once in the same thread, and `yes` files it (quoting the
  original words) or `no` drops it with a reply. A cheap judge engine may settle these instead; no
  judge is wired in yet, so today every soft match is asked.

Only operators and the project's master may file wishes. Anyone else who uses a wish phrase is told
they are not an operator, and nothing is filed.

## What is filed

A signed order tagged `wish` on the named project (default: the project the message was sent in). Its
payload keeps the words verbatim and who said them, where (`via`, `thread`) and when:

```json
{ "tags": ["wish"], "task": "Wish from <who>: <quote>",
  "wish": { "quote": "...", "who": "...", "via": "telegram", "thread": "...", "at": "...", "project": "..." } }
```

It depends on `wish-undecided`, which never completes, so no worker is offered it. The reply in the
thread names the order id.

## What the head does

`ferry_catchup` lists undecided wishes first (`wishes`, and ahead of other open orders).

```sh
ferry wishes list
ferry wishes promote <wish-id> --order <real-order-id>   # after issuing the real order, with a why and a done-when
ferry wishes decline <wish-id> --reason "<why>"          # the person is messaged the reason
```

Either decision is signed and takes the wish out of the list.

## Configuration

`wishes.toml` in the channel (every key optional; these are the defaults):

```toml
phrases  = ["build this into <project>", "should be built into <project>", "this should be in <project>"]
hints    = ["should be built in", "we should build", "would be nice if"]
command  = "/wish"
yes      = ["yes", "y", "yep", "file it", "do it"]
no       = ["no", "n", "nope", "don't", "dont"]
operators = []   # people allowed to file wishes besides the master and operator-role agents
```
