# End-to-end encryption (v1)

Status: first slice. Encrypted spaces exist and both clients can talk to each other inside them; the construction is deliberately small and boring so it can be reviewed and replaced later. It is **not** MLS and it does **not** protect against a malicious server (see [Gaps](#gaps)).

## What is encrypted

A space is either encrypted or not, and the choice is made once, when it is created (`POST /spaces {name, encrypted}`). The flag is immutable: the server rejects plaintext bodies in encrypted spaces, so a space can never be silently downgraded halfway.

Inside an encrypted space every message body is sealed on the sending client. The server stores and forwards the envelope as an opaque string. Channel names, member lists, timestamps, message lengths (within a small fan-out overhead) and who talks to whom stay visible to the server.

Direct messages are encrypted without an opt-in: a **new** DM between two people is created sealed (`POST /dms`) and follows exactly the same rules as a channel in an encrypted space, edits and history included. The exception is a DM whose other member is a bot — a bot has no key, so a sealed DM would be one it could neither read nor answer, and that DM stays plaintext. DMs created before this slice are plaintext too: the flag is immutable, so closing one and opening it again is the way to a sealed conversation (the old space keeps its plaintext history).

## Keys

Each account has one long-term **identity key**: a static X25519 key pair.

- Desktop: generated on first login and stored in `%APPDATA%/yap/identity.json` (override the directory with `YAP_DATA_DIR`). One key per (server host, username). A reinstall without that file loses the ability to read past messages.
- Roblox overlay: derived from the password, because an executor has no key store worth trusting and no CSPRNG. `identity_secret = argon2id(password, salt, m=19 MiB, t=2, p=1, 32)` with `salt = SHA-256("yap/v1/e2ee/identity\0" + host + "\0" + username)[..16]`, and the key pair is X25519(secret, basepoint). The same password therefore yields the same identity on any machine, and nothing needs to be saved. The trade-off: anyone who learns the password can decrypt, and a remembered session (no password) has no identity until the password is entered again (see [Clients](#clients)).

The public half is published with `PUT /keys`. Members of a space fetch the current public keys with `GET /spaces/{id}/keys`; that list is the wrap set for every message. Missing keys are fatal to sending: if any member has no published key, the client refuses to send rather than deliver a message one person silently cannot read. Bots are the one exception — they never publish a key, so the list marks them and senders leave them out of the wrap set (they read placeholders) instead of freezing the whole space.

## Message format

`"yap1:" + base64url(...)` over a byte string, version 1:

```
u8      version = 1
u8      n = number of wrapped keys
n × {   u64be recipient_id | 24-byte nonce | 32-byte message key | 32-byte tag }   (96 bytes)
16-byte salt
24-byte body nonce
        body ciphertext || 32-byte tag
```

Per message the sender picks a fresh random 32-byte **message key** `mk`, a 16-byte salt and two 24-byte nonces. The body is sealed under `mk` once, however many recipients there are; each recipient gets `mk` sealed to their static key. The sender wraps one entry for themselves too, which is how their other view of the history stays readable and how a client can detect a missing self-wrap.

Derivations (HKDF-SHA256, `salt` as the HKDF salt, info as below):

| Key | Info |
|---|---|
| `K_wrap` | `"yap/v1/e2ee/wrpx" \|\| u64be(recipient) \|\| u64be(sender)` over `X25519(me, their_pk)` |
| `K_body` | `"yap/v1/e2ee/body"` over `mk` |
| AAD (42 bytes) | `"yap/v1/e2"[u8 version=1] \|\| u64be(sender) \|\| u64be(channel) \|\| salt` |

The AAD is fed to both the wrap seals and the body seal, so a body cannot be replayed into another channel, attributed to another sender, or moved to another message with the same key.

### Sealing (`seal_bytes`)

ChaCha20 with HMAC-SHA256, encrypt-then-MAC, independent keys — not an off-the-shelf AEAD, because pure-Luau Poly1305 is a large amount of arithmetic to get right and this construction is easy to audit:

```
HKDF-SHA256(key, salt = nonce, info = "yap/v1/seal/1", 76) -> enc_key(32) | mac_key(32) | chacha_nonce(12)
ct  = ChaCha20(enc_key, chacha_nonce, plaintext)
tag = HMAC-SHA256(mac_key, aad || nonce || ct)
```

Open recomputes the tag and compares it in constant time before decrypting; anything that fails returns `nil`/`None` and the client shows a placeholder, never partial plaintext.

## Limits

- Plaintext: 4000 characters (the existing message cap).
- Sealed body: 16 KiB of envelope (`MAX_SEALED_CHARS`), which fits a 4000-character message plus up to 255 wrapped keys. Recipients are capped at 255 by the one-byte count.

## Server rules

| Method | Path | Notes |
|---|---|---|
| PUT | `/keys` `{public_key}` | 43-character base64url of a 32-byte key; replaces the caller's key |
| GET | `/spaces/{id}/keys` | members only: `[{user_id, username, bot, public_key}]`, `""` when a member never published (always, for a bot) |

`Space.encrypted` travels in REST responses and in the gateway's `Ready`/`Space` protobuf. `SendMessage.content` carries the envelope unchanged. The server checks only the shape it can see — the `yap1:` prefix, a base64url body of at least 200 characters (no real envelope is shorter) and the 16 KiB cap — so a plaintext message cannot be stored in an encrypted space by accident or by a buggy client.

## Clients

- Desktop (`client/desktop/src/e2ee.rs`, `core.rs`): publishes its key after login, fetches member keys when `Ready`/space lists arrive, seals in `send`, decrypts history and `MessageCreate` before the row reaches the UI. Unreadable messages render as “Encrypted message. This device can’t read it.” and channels in encrypted spaces show a lock in the header.
- Roblox overlay (`client/roblox/YapOverlay.lua`): derives the identity from the password at sign-in, publishes it through the bridge (`setKey`), seals in `Live.send` and `Live.editMessage`, decrypts in `Live.poll`. The chat header reads “End-to-end encrypted” for those spaces, and “Create a server” has an encryption toggle.

  A session restored from a saved token has no password, so it starts **locked**: encrypted spaces and DMs show placeholders instead of messages and refuse to send, and the header reads “Encrypted · locked”. Opening one (or pressing send) asks for the password once; entering it re-derives the same identity, publishes its public half and reloads the open chat. The other way back in is logging out and signing in again, which does the same thing. Remember me restores the session, never the key.

Both sides share the byte format through one pinned envelope: `client/roblox/tests/e2ee.spec.luau` opens a Rust-produced envelope and reproduces it byte for byte, and `client/desktop/src/e2ee.rs` checks the same RFC 7748 / RFC 5869 vectors.

## Gaps

These are known and accepted for v1. Read them before trusting this with anything that matters.

- **No sender authentication.** There are no signatures and no key transparency, so a malicious server can substitute a member's public key and read or forge messages. Fixing this needs signed keys and a way to verify them out of band.
- **No forward secrecy.** Static-static X25519 means one stolen identity key decrypts every message that key ever wrapped. No ratchet yet.
- **One key per account, and the server keeps only the latest.** The desktop's key is random per (host, username) and the overlay's is derived from the password, so the same account signed in from both clients has two different keys; whichever logged in last owns `users.public_key`, and the other client cannot read messages sent to it after that, or send (the member list shows the other key). There is no per-device fan-out yet — use one client per account.
- **New members cannot read history.** They are not in old envelopes, and there is no re-wrap or history-key mechanism.
- **Old DMs stay plaintext.** Only DMs created after this slice are sealed, and the flag cannot be changed in place.
- **The browser client cannot open an encrypted DM.** `/app` lists it and says to use the desktop app; E2EE v1 needs a client that holds the key.
- **Metadata.** Space membership, timing, sizes and the number of recipients are visible to the server.
- **Key freshness.** Member keys are cached per session; a member who publishes a key after you loaded the list is only seen on the next `Ready`/space refresh.
- **Roblox identity strength.** The password is the key. A stolen password is a stolen identity, and the overlay's randomness (`Crypto.streamRandom`) is an HMAC stream keyed by the identity secret over platform entropy — fine without the secret, weaker than a CSPRNG if the secret leaks.
