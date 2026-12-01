# Yap server

Small, fast, self-hosted group chat: spaces, channels, DMs, voice, roles, bots and profiles. No
phone number, no face scan, no trackers.

This repository is the server, and only the server. The desktop client, the Roblox overlay, the
developer portal, the Cloudflare Worker deployment and the hosted service at `yap.foreskin.dev` are
not part of it and are not open source.

Status: **alpha** — accounts with profiles, spaces, text and voice channels, DMs, invites, roles with
channel and category permission overwrites, bot accounts with install links, and API keys with usage
metering. Voice is a WebRTC mesh capped at 8 per channel: clients carry the audio, the server relays
setup, and calls outside a LAN need a TURN relay. Encrypted spaces and DMs (E2EE v1) are relayed byte
for byte and the server never holds their keys; [docs/E2EE.md](docs/E2EE.md) says exactly what that
does and does not protect.

## Run it locally

```
cargo run --release -p yap-server      # listens on 127.0.0.1:8080, creates yap.db
```

Point a Yap client at `http://localhost:8080`, or drive the REST API yourself — the contract is
[docs/protocol.md](docs/protocol.md).

## Self-host

```
cd deploy
YAP_DOMAIN=chat.example.com docker compose up -d
```

Caddy gets a TLS certificate and keeps no request logs. Data lives in the `yap-data` volume as one
SQLite file. [deploy/README.md](deploy/README.md) walks a fresh VPS through it from nothing.

## Layout

- `server/yap-server` — REST under `/api/v1`, the WebSocket gateway at `/gateway`, SQLite with
  append-only migrations, and the integration suite in `tests/slice.rs`
- `server/proto` — `yap-proto`, the protobuf gateway schema; op numbers are append-only
- `docs/` — [protocol](docs/protocol.md), [architecture](docs/ARCHITECTURE.md),
  [E2EE](docs/E2EE.md), and [what a client has to wire up](docs/DESKTOP-WIRING.md)
- `deploy/` — Dockerfile, docker-compose, Caddyfile and the VPS scripts

## Tests

```
cargo test -p yap-server --test slice   # REST and gateway over the real HTTP/WS API
cargo test --workspace
```

The suite creates throwaway databases; nothing touches a `yap.db` you already have.

## License

The server and the protocol crate are **AGPL-3.0-only** — see [LICENSE](LICENSE). If you run a
modified version as a network service, that licence requires you to offer its source to the people
using it.
