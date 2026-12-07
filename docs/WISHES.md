# Wishes

A request that says "build this into <project>" is saved as a draft order, so the head can see it
and turn it into work. Charon does it (its wish route); no other inbound path captures wishes, so a
request is handled once.

## What counts

Charon (`scripts/charon.py`) sees every request a project files. When the request text has a firm
phrase naming a project in this fleet (`build this into`, `should be built into`, `this should be in`),
Charon runs `ferry wish "<text>" --project <project> --via charon` with no model, then ends the request
with the new draft's id. If the draft cannot be filed (the asker is not an operator there), the request
goes on to Charon's normal judgment as an ask. You can also run `ferry wish` yourself.

`ferry wish` treats a message as a wish when it:


- starts with `/wish [<project>] <text>`, or
- contains a firm phrase naming a project this channel serves. Defaults: `build this into <project>`,
  `should be built into <project>`, `this should be in <project>`. A phrase naming some other word is not a wish.
- contains a soft hint (`should be built in`, `we should build`, `would be nice if`). Soft matches are
  never filed silently: the person is asked once in the same thread, and `yes` files it (quoting the
  original words) or `no` drops it with a reply. A cheap judge engine may settle these instead; no
  judge is wired in yet, so today every soft match is asked.

Only operators and the project's master may file wishes (add `charon` to `operators` in `wishes.toml` for its route). Anyone else who uses a wish phrase is told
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
