# A head identity next to the worker

One machine can hold more than one identity: the worker that does orders, and a head
that decides. Each is a separate name, key, roster entry and presence. Nothing about a
name is built in; use whatever the operator chose.

This change does not add a charter record: nothing in the code stores what a head is
for. A head's charter lives wherever the operator keeps it, not in Ferryman.

## Set one up

1. Mint the head's key and roster entry under its own name, role `head`:
   `ferry channel join --name <head> --role head`
2. Say who you are on every later command with `--as <head>` (every `--agent` flag also
   answers to `--as`), or put `FERRYMAN_AS=<head>` in the head service's environment. It
   beats the `agent.toml` the worker's name sits in, so the two stop sharing one identity.
3. The master names it head in one line (`ferry channel head claim --as <head>` records the
   claim on the master's words).
4. Give it its secrets. A holder of the secret runs
   `ferry channel secret reseal <NAME> --to <head> --as <worker>`; the value is re-sealed
   to the old recipients plus the head. The master asks for this in an order.

## Who sees which order

- An order addressed to an exact roster name is for that identity only, even when the name
  is also a segment of another agent's name (a head called after its machine).
- An agent whose roster role is `head` is not reached by a machine address: "send it to
  <machine>" means the machine's workers.
- `claim_order` writes nothing for an agent the order is not addressed to, so a worker
  cannot take the head's order by hand.
- Open orders (no address) are still first-come; address the head to keep a worker off.
