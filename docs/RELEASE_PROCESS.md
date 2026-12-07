# Release process

Third-party commits never update Ferryman installations directly.

1. A contributor opens a signed-off pull request.
2. A maintainer reviews the exact diff and all CI checks pass.
3. A maintainer merges it and deliberately creates a versioned release with updated `bridge-release.toml`.
4. The release is tested, checksummed, and (for a production release) signed.
5. A Ferryman operator runs the opt-in updater against that approved release.

Until a signing key is configured, releases are **preview** releases and must not be treated as production security attestations. The updater must refuse dirty installations and never adds a remote.

For this private repository, invite trusted collaborators in GitHub to submit PRs. If the repository becomes public, contributors can fork it and follow the same PR process.

## Verifying a release

**From v0.6.5 (Josh, 7 Dec 2026, question 256):** tags made by the release watchdog are
annotated and **unsigned**. The signature is Josh's signed approval in
`fleet/releases/approval.josh.json`, which names the exact commit (ADR 0018); the tagger
tags only after `ferry release status --at <commit>` says APPROVED. To check a release,
check that approval: `ferry release status --at <tag commit>`. The SSH-signed tags below
remain valid for the versions they cover.

Release tags are signed. The public half of the signing key is in this
repository at `keys/estejosh.asc`, with this fingerprint:

```
4432 6FD9 19BA A67D 9DEE  3B95 AC2E 0A22 B11B 207D
```

To check a tag:

```sh
gpg --import keys/estejosh.asc
git tag -v v0.5.1
```

## Releases are signed with SSH from v0.5.7

GPG is no longer used for signing here. It was replaced rather than repaired, and the
reason is the section below: the GPG key's UID does not match the tagger address GitHub
requires, every release since carried a `bad_email` badge, and the documented fix -
re-uploading the key - is refused by GitHub with "Key already exists" unless the existing
key is deleted first. Deleting it would invalidate the verification status of every tag
already signed with it, so it stays.

SSH signing sidesteps all of that: a separate key, added to GitHub as a **signing** key
(not an authentication key - that dropdown is the easy thing to get wrong), with nothing
deleted and no UID to reconcile.

```sh
git config --global gpg.format ssh
git config --global user.signingkey ~/.ssh/ferryman_signing.pub
git config --global gpg.ssh.allowedSignersFile ~/.ssh/allowed_signers
git config --global tag.gpgsign true
```

Set globally on purpose: per-repository configuration is how this silently reverts, and a
release signed with the old key would put the badge straight back.

`allowed_signers` is one line - `<tagger-email> <contents of the .pub>` - and is what
makes `git tag -v` verify locally rather than only on GitHub.

To check a tag signed this way, nothing needs importing:

```sh
git tag -v v0.5.7
```

Tags up to and including v0.5.6 are GPG-signed and verify with the key above. They are
left exactly as they are: re-tagging a published release invalidates it and can break the
auto-update path for anyone who already has it.

### Why the key is in the repository

It was not, and the first signed release nobody could verify made the case.
`v0.5.0` was signed correctly, and the tag object was byte-identical on the
machine that made it and on GitHub - nothing had been tampered with. It was
still unverifiable everywhere: GitHub could not export the key it holds
(`the keys with the following IDs couldn't be parsed`), the public keyservers
had no copy, and every machine in the fleet answered `NO_PUBKEY`.

Signed and unverifiable is worse than unsigned, because from a distance it
looks checked. So verification does not depend on a third party being able to
serve the key: it is here, in the tree, and the fingerprint above is what a
reader compares against.

That is also the limit of what this buys. A key committed beside the thing it
signs proves the release and the repository came from the same place; it cannot
prove that place is the one you meant. For that, compare the fingerprint with
one you obtained some other way.

### The tagger address has to be a UID on the key

GitHub reported `"verified": false, "reason": "bad_email"` on v0.5.0 through
v0.5.2 while `git tag -v` reported a good signature on all of them. Both were
right. GitHub matches the tagger address on the tag object against the UIDs of
the key registered on the account; the tagger address here is the
`users.noreply.github.com` one, and it was not a UID on the key, so there was
nothing to match.

The obvious fix is the wrong one. Setting the tagger address to the address the
key already carried made GitHub refuse the push outright:

```
! [remote rejected] v0.5.3 -> v0.5.3 (push declined due to email privacy restrictions)
```

That is the account's "block command line pushes that expose my email" setting
doing its job. The key is the thing to change, not the privacy setting:

```sh
gpg --quick-add-uid <KEYID> "Your Name <ID+user@users.noreply.github.com>"
gpg --batch --yes --armor --output keys/estejosh.asc --export <KEYID>
```

Export with `--output`, not by piping into a shell redirect: PowerShell's
pipeline flattens the armor onto one line and produces a key file that looks
present and parses as nothing.

**Then re-upload the public key in GitHub → Settings → SSH and GPG keys.**
Verification is computed against the copy GitHub holds, not the copy in this
repository, so a UID added locally changes nothing until that copy is replaced.
Adding a UID does not change the key or its fingerprint, and tags signed before
the change still verify.
