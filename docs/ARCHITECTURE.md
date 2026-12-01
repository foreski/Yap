# Yap architecture

Status: approved 2026-11-28; client UI changed to native Slint after Milestone 0 measurements (below).

## Shape

```
Client (single native process)                  Server (single Rust binary)
  UI: Slint, software renderer                    axum REST: history, uploads, export, delete
    virtualized ListView, models capped           WS gateway: Protobuf frames, resume by seq
  yap-core (Rust)                    TLS          auth: argon2id, opaque tokens, refresh rotation
    WS client, Protobuf, store       <------->    perms: u64 bitfield, roles + channel overrides
    OpenMLS, SQLCipher cache, FTS5                MLS delivery service (ciphertext only)
    image decode in Rust, LRU-capped              FTS5 search (public channels only)
    voice: str0m + Opus + cpal       <--UDP-->    link-preview proxy (SSRF-hardened)
                                                  SFU: str0m, one UDP port, Opus only
                                                  sqlx: SQLite default, Postgres feature
```

No webview, no JS runtime, no remote code. All decoding (images, markdown) is Rust.

## Milestone 0 measurements (Windows 11, WebView2 158, release builds, summed RSS of process tree)

| Client | Processes | Summed RSS | Private |
|---|---|---|---|
| Tauri 2 + Svelte, empty shell, defaults | 7 | 352 MB | 144 MB |
| same, GPU + network in browser process | 5 | 280 MB | 122 MB |
| same, software GPU in-process | 5 | 272 MB | 81 MB |
| same, `--single-process` (unsandboxed) | 3 | 210 MB | 58 MB |
| Slint, FemtoVG (OpenGL) | 1 | 86-121 MB | ~100 MB |
| **Slint, software renderer** | 1 | **25-32 MB** | 7-11 MB |

Verdict: sandboxed WebView2 idles at ~272 MB before any features, leaving no room for the
loaded scenario. `--single-process` fits but removes the renderer sandbox while decoding
other users' content, which is a security/privacy risk. Per the fallback rule, the client is
native Slint (GPLv3 option, AGPL-compatible). Reproduce with `spikes/tauri-shell`.

## Decisions

| Topic | Choice | Why |
|---|---|---|
| Client UI | Slint, software renderer | measured above; also drops the webview attack surface |
| Wire format | Protobuf (prost, compiled with protox, no protoc) | typed, versionable, shared crate |
| Tokens | opaque 256-bit, stored as SHA-256; access 10 min, refresh rotating with reuse detection | revocable |
| E2EE | OpenMLS for DMs, group DMs, private channels | standard, group-native |
| E2EE key backup | none | no server-held key material, even encrypted |
| Link previews | server proxy for public channels; off in E2EE channels | URL would leak plaintext |
| Voice | str0m WebRTC in the client, embedded str0m SFU | single binary |
| Updates | no auto-updater; minisign-signed releases | zero outbound requests besides your server |
| Font | Inter variable, bundled TTF | |
| CI memory gate | summed RSS of whole process tree <= 300 MB (`client/tools/rss-probe`) | strict on purpose |
| Passkeys | post-MVP, native platform APIs | |

## Memory budget (native client, MB, summed RSS)

| Component | Idle | 5 ch + 1,000 msgs |
|---|---|---|
| UI + software framebuffer (1100x720, HiDPI x2 ~12 MB) | 25 | 40 |
| Rust core (tokio, WS, store, 200 msgs/ch) | 15 | 30 |
| SQLCipher page cache | 8 | 16 |
| MLS state | 3 | 6 |
| Decoded image LRU | 0 | 32 |
| Voice (lazy) | 0 | 0 (~25 in call) |
| **Total** | **~51** | **~124** |

## Milestone 1 measurements (Windows 11, release, summed RSS)

| Scenario | Summed RSS | Private |
|---|---|---|
| Idle at login screen | 25.3 MB | 6.8 MB |
| Logged in, 5 channels x 200 messages in memory, each channel shown | 30.1 MB | 10.0 MB |

Reproduce: `client/tools/bench.ps1` (seeds a throwaway DB, runs the server, drives the client via the `bench` feature, and refuses to report unless 1,000 messages actually loaded).

## Client internals

- `core` thread: single-threaded tokio runtime. Owns REST, the gateway socket (reconnect with backoff, heartbeat, token refresh) and per-channel buffers capped at 200 messages. Scrolling up pages 50 older messages from the server and drops the newest past the cap ("Latest" button refetches).
- UI thread: Slint. Holds only the active channel's rows in a `VecModel`; `ListView` instantiates visible rows only.
- Tokens are in memory only for now (log in each launch); OS keychain + encrypted local cache arrive with E2EE.
- Icons are individual SVGs compiled into the binary (Slint has no SVG sprite support); same effect: no runtime loading.

## Milestones

0. Done: native shell, RSS probe, CI gate.
1. Done: login -> create/join space -> send/receive in a channel; loaded-scenario gate in CI.
2. DMs + E2EE, roles, uploads + previews, voice. Tests for protocol, permissions, crypto throughout.

## Layout

```
/server        yap-server, yap-proto, yap-sfu (Milestone 1)
/client        desktop (yap-desktop, Slint), tools/rss-probe
/docs          ARCHITECTURE.md, protocol.md
/deploy        Dockerfile, docker-compose.yml
/spikes        tauri-shell (measurement reference, not built by default)
```
