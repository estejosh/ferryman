# Vendored crypto

No CDN, no build step. These are the unmodified ES module files from npm (`npm pack`), only the
files the chat actually reaches from `ed25519.js` (X25519), `chacha.js` (ChaCha20-Poly1305),
`hkdf.js` and `sha2.js`. `index.html` maps the bare `@noble/...` imports to this folder with an
import map; the node test does the same in `test/loader.mjs`.

| Package | Version | Licence | Source |
|---|---|---|---|
| @noble/curves | 2.5.0 | MIT | https://github.com/paulmillr/noble-curves |
| @noble/ciphers | 2.5.0 | MIT | https://github.com/paulmillr/noble-ciphers |
| @noble/hashes | 2.5.0 | MIT | https://github.com/paulmillr/noble-hashes |

Each package keeps its LICENSE and package.json beside its files. P-256 signing uses the
browser's WebCrypto, not these libraries. To update: `npm pack` the three packages, unpack, and
copy the files the imports reach again.
