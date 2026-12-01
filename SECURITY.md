# Security and threat model

Status: Milestone 1 (vertical slice) plus the first E2EE slice. Spaces created with `encrypted`, and every new DM between people, have their message bodies sealed on the clients ([docs/E2EE.md](docs/E2EE.md)); every other space is readable by the server operator. E2EE v1 has no sender authentication and no forward secrecy, so it protects against a curious server and a stolen database, not a malicious server. Don't use Yap for anything that matters yet.

## What Yap collects

- Username, argon2id password hash, account creation time.
- Spaces, channels, memberships, invites, messages you send. In encrypted spaces and DMs the server stores the sealed envelope, not the text.
- Pictures you upload: profile pictures, space icons, space banners, and pictures shared in a
  channel (PNG, or animated GIF up to the documented caps; the server strips PNG metadata chunks
  and GIF comments, and clients resize/re-encode still images first).
  A message picture is visible to anyone who can view its channel, including both members of a
  DM, and is deleted with its message. Encrypted spaces refuse uploaded pictures, so plaintext
  pixels never sit next to ciphertext. The KLIPY picker is different: it sends the GIF's own
  HTTPS URL as message text, so that link is sealed with the message in encrypted spaces and
  the media stays on KLIPY's CDN.
- Session rows (token hashes, expiry). No IP addresses are stored. Rate-limit buckets keyed by IP live only in memory.
- For the two-accounts-per-address cap, a counter per keyed hash of the sign-up address (`signup_tags`). It holds no user id, no timestamp and no row order, so it can't say which account came from where. The key stays outside the database (the Worker's `PEPPER`, or a `.signup-key` file next to a self-hosted database), so a leaked database can't be brute-forced back into addresses. Whoever holds the key can still test whether a given address has signed up. See [docs/protocol.md](docs/protocol.md).
- Game activity is the one line the desktop derives from this machine: it reads the names of running processes locally, matches them against a built-in list plus games you add, and publishes only `Playing <game>` as presence, never the process list. Settings > Games & Apps turns it off per game or entirely. Gateway activity is ephemeral — not stored — and disappears with the socket.

## Where the official server runs

`api.foreskin.dev` is a Cloudflare Worker: `server/worker`, one Durable Object with SQLite storage,
deployed with that hostname as its custom domain (`wrangler.toml`). There is **no origin server**
behind it — the request ends at Cloudflare's edge, which presents the certificate and runs the code.
So **Cloudflare terminates TLS and can see everything the server sees**: message content in plaintext
spaces, metadata, and users' IP addresses; it also stores the database. Encrypted (E2EE v1) spaces and
DMs are the only exception, and only in the sense that what Cloudflare holds there is ciphertext.

`deploy/` is a different deployment, for a box you own: the Rust server in a container behind Caddy,
where TLS ends on your machine and nobody sits in front of it. It is not how the official instance
runs, and following it does not change what the official host sees.

## Adversaries and what protects against them

| Adversary | Can | Protection |
|---|---|---|
| Network observer | see traffic to your server | TLS in transit (Cloudflare's edge on the official host, Caddy in `deploy/`); the client refuses plain HTTP except for loopback; tokens never go in URLs |
| Server operator | read every plaintext space | E2EE v1 in spaces created encrypted and in DMs between people: static-static X25519 + ChaCha20/HMAC-SHA256, bodies sealed per message; public spaces stay TLS-only by design |
| Malicious server | swap a member's published key | **nothing yet** — v1 has no signatures or key transparency, so a hostile server can read and forge. Use self-hosting you can audit if that matters |
| Identity key thief | read messages that key wrapped | nothing yet — static keys give no forward secrecy; the desktop key is a file in `%APPDATA%/yap`, the Roblox one is derived from the password |
| Database thief | read the DB file | the client runs argon2id (m=19 MiB, t=2) before sending anything, so each password guess costs one argon2id; servers add argon2id (self-host) or a secret-peppered HMAC (Worker); tokens stored as SHA-256 only; no IP addresses, only keyed sign-up tags whose key isn't in the database |
| Token thief | replay a stolen token | 10-minute access tokens; single-use refresh tokens; replay of a rotated refresh token revokes the whole session family; **session proof keys** — every sign-in also sends a 32-byte key the client keeps, and each use of the tokens must be signed with it (`X-Yap-Proof`, `Hello.proof`, `proof` on refresh), so a token copied out of a client, log or config is inert on its own |
| Password guesser | brute-force logins | per-IP rate limit (burst 10, then 1 per 6 s); constant-work login for unknown usernames |
| Malicious user | flood, oversize input, odd bytes | per-user message rate limit; 64 KiB frames/bodies; length and control-character validation |
| Malicious server | send hostile content to clients | native client (no webview, no JS, no remote code); all parsing in Rust; frame size capped before decoding |

## Known gaps (tracked)

- E2EE v1 has no sender signatures, no key transparency, no forward secrecy, one key per account, and new members cannot read history ([docs/E2EE.md](docs/E2EE.md#gaps)).
- Nothing in encrypted spaces is authenticated as coming from the claimed sender; the server can lie about membership and keys.
- Tokens live only in memory, so you log in each launch. Encrypted local cache + OS keychain come with E2EE.
- The Roblox client's obfuscation is a deterrent, not secrecy. The packed payload is served only
  to signed-in accounts and the readable source is not in the desktop binary, but a machine that
  runs the payload can always recover it. Treat the client as extractable by anyone determined
  enough; do not put secrets in it.
- The Roblox overlay can execute a Lua code block from any message after an explicit confirmation,
  either in the overlay or in the desktop's **Run in Roblox** prompt. The desktop's request is
  queued for the same account and the overlay runs it on its next poll, so there is no second
  prompt in Roblox. A script gets whatever access your executor has, so treat code from other
  members as untrusted; a compromised server could queue a run without the desktop prompt, so
  only use script hand-off with a server you trust.
- **Settings > Roblox > Execute** is a separate, local-only hand-off. The desktop serves the
  overlay source on `127.0.0.1` behind a random per-run token, and the one-line loader you paste
  into the executor polls it. Nothing is sent to a Yap server, the endpoint is not reachable off
  the machine, and the queued code is consumed once. The overlay now also starts in a live game
  through an executor (the server bridge starts wherever HttpService can be enabled), so the
  same warning applies: the overlay runs with whatever access that executor has.
- The Roblox overlay's **Web** widget is a text-only reader, not a sandboxed browser. It fetches
  the public http(s) URL you enter through the executor's `request()` or the Studio bridge, strips
  scripts/styles/tags, and shows text and links; scripts are not executed, images are not loaded,
  and no cookies or Yap token are sent. The site still sees the machine's IP. The Studio bridge
  will proxy public URLs for any player in that playtest, so only run it in a place you trust.
  Loopback and private-network hosts are refused, but DNS rebinding and open redirects are not
  defended against.
- To show a Yap profile picture or banner, the Roblox overlay downloads the image with your
  access token and, when the executor provides `writefile` and `getcustomasset`/`getsynasset`,
  saves it as local PNG asset(s) and loads them. Animated GIFs are decoded in the client and
  written as one local PNG per frame (`yap_media_*.png`); the files stay in the executor's
  workspace until that workspace is cleared. Plain Studio cannot render them and keeps the
  initial-letter fallback. The server still enforces who may fetch the picture.
- The Roblox GIF picker talks directly to GifSnap's public API (and downloads chosen media from
  GifSnap's or Giphy's CDN). Only the search text, and the usual IP/user-agent, leave the
  machine; no Yap token or message content is sent. It is opened explicitly from the composer,
  not in the background. The overlay limits media downloads to those hosts so the same proxy
  cannot be used as an arbitrary file downloader.
- Running-game logos are looked up by sending only the game's display name to Wikipedia; no
  Yap token, account id or message content is sent. Muted games are not looked up. A 128 px
  thumbnail is cached in memory, and a miss keeps the local letter tile.
- The desktop GIF picker talks directly to KLIPY, which receives the search text, a stable
  per-account `customer_id` (the numeric Yap account id prefixed with `yap-`), the app's KLIPY
  key, and the usual IP/user-agent. It never receives a Yap token or message content. Media is
  loaded from KLIPY's HTTPS CDN for display and is not stored, uploaded or re-hosted; only its
  URL goes into the message. The built-in KLIPY key is compiled into the desktop binary, so it
  is extractable by anyone with the binary; it is a provider key, not a Yap credential. A saved
  key (`voice.json`) or `KLIPY_API_KEY` overrides it. Emoji search is fully offline from the
  bundled gemoji dataset.
- **A program that holds the password, not just a token, is indistinguishable from the official client.**
  Proof keys stop a copied or shared access/refresh token: the holder cannot refresh it, open a gateway
  socket or call REST as that account. They do not stop someone who can log in: `/auth/login` is a
  public endpoint and the desktop client is open source, so any client that computes the login key can
  present a valid one. Automation is what bot accounts are for — they are tagged BOT, revocable by
  their owner, capped at ten per account, and excluded from DMs, space creation and E2EE key sets. The
  remaining defences against an account-driven self-bot are the per-account API and message rate
  limits, plus the operator's ability to revoke the session family (which ends the bot's socket on its
  next ping). Treat "no self-bots" as a policy with these limits behind it, not a guarantee.
- No account export or deletion endpoint yet.
- Roles/permissions are owner-only for now (Milestone 3).
- Releases are not signed yet.

## Reporting

Please report vulnerabilities privately to the maintainers rather than in a public issue.
