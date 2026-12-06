# Buying and activating Ferryman

Ferryman is free for up to 2 people, 2 computers and 2 phones or tablets. AI agents are
never counted. If you need more than that in production, you buy a licence. See
[COMMERCIAL.md](../COMMERCIAL.md) for prices.

## 1. Find your licence ID

Open the dashboard and go to **Licence** (under System). Copy the long code under
**Your licence ID**. It comes from this machine's identity, so it stays the same if you
reinstall and restore your recovery phrase.

No licence ID shown? Create your identity on the **Identity** page first.

## 2. Buy

Send the seller your licence ID and how many people you need. Today that is by email or
the "Commercial license" issue described in COMMERCIAL.md. You get back one file, named
like `<your licence ID>.ferryman-licence`.

The file is signed, not secret. It only names your licence ID, so it is no use to anyone
else.

## 3. Activate

On the **Licence** page, under **Activate a licence**, choose the file (or paste its
contents into the box) and click **Activate**.

The check happens on your machine. Nothing is sent anywhere, and Ferryman never needs to
reach a licence server, now or later.

The page then shows:

- **Plan**: for example "10 seats" or "Unlimited".
- **People, Computers, Phones and tablets**: what the licence allows. "unlimited" means no
  limit.
- **Updates covered**: the licence covers every Ferryman build released before this date.
- **Counted now**: how many people and machines Ferryman counts today, and whether that is
  over what you bought.

If you run Ferryman on several computers, activate the same file on each one. A computer
whose licence ID differs from the one on the licence shows a note saying so. That is
expected on your own second computer.

## When it ends

A licence is measured against the date each Ferryman build was released, not against your
computer's clock.

- Builds released before the "Updates covered" date stay licensed for good. Nothing stops
  working when the date passes.
- From 30 days before that date, the Licence page shows **Renew soon**.
- If you install a build released after the date, the page says the build is newer than the
  licence. Ferryman keeps working; that build just counts you against the free allowance
  until you renew.
- Going over the allowance never stops anything either. The dashboard tells you, and you
  buy or widen a licence when you are ready.

## If activation fails

| Message | What to do |
|---|---|
| paste the whole licence file | The box was empty. Choose the file or paste it. |
| that is not a Ferryman licence | Part of the file is missing. Paste all of it, from the first `{` to the last `}`. |
| that licence has no signature | The file was not finished by the seller. Ask for it again. |
| that licence does not check out | The file was changed after it was signed, or did not come from the seller. Use the file exactly as you received it, or ask for it again. |

## From a terminal

The same thing works without the dashboard: `ferry license install <file>` activates and
`ferry license status` shows the standing.
