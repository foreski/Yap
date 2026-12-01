# Desktop follow-up wiring guide

This is the handoff for the desktop client (`client/desktop`). It covers the follow-up set
around profiles, message actions, unread state, scrollback, roles, invites, search and the
gateway. Read `docs/protocol.md` for exact limits and `server/proto/proto/yap/v1/gateway.proto`
for the wire schema; this guide is about how to wire them into the core thread and Slint UI.

Status labels:

- **Server-ready** - REST/gateway support is in both backends and covered by the slice suite.
- **Client-local** - no server field is needed; keep it in the desktop config/model.
- **Existing API** - the endpoint already existed; build the UI on top.
- **Not applicable** - a Roblox-only idea (for example the DataModel Explorer).

The desktop still owns its usual rules: only the active channel is in the UI model, per-channel
buffers cap at 200 messages, scrollback pages are 50, the core thread owns network I/O, and
tokens stay in memory. Do not move those invariants into the UI thread for these features.

## Shared response changes

`Message`, `Member`, `Friend` and `Ready.user` grew optional profile fields. Treat them as
additive; old cached JSON may omit them.

```
Message:
  author_display_name: String  // empty -> author_name
  author_color: Int            // 0 -> derive a stable color from username
  edited_at_ms: Int            // 0 -> never edited
  reactions: [{emoji, count, me}]  // oldest reaction first; me = this user reacted
Member:
  display_name, status, color, role_ids
Friend:
  display_name, status, color, online
```

`GET /me` and `PATCH /me` are the only profile writes. Display name and status are trimmed and
may be empty; color is `0xRRGGBB`, 0 meaning default.

## 1. Unread state and mention badges - client-local

Keep a `last_read_id` per channel (and a `last_read_at_ms`) in the desktop config. On entering a
channel, set it to the newest rendered message id and clear that channel's badge. On gateway
`MessageCreate` (or a poll) for a channel that is not active, increment the unread count and mark
a mention when the content contains `@username` (case-insensitive, word boundary) or `@everyone`
only if the member has permission to mention everyone (not a protocol bit; keep it simple and
match on `@everyone` for the current user only if you add a setting). Add badges to the channel
row, the space rail and the DM list.

Suggested model: `Unread { channel_id, count, mentions, last_id }`; persist only ids/counts,
never message bodies. Do not clear unread from a background page fetch; clear it when the
channel becomes active and has been rendered. On login, fetch the newest page per channel only
for channels that have unread state, not for every channel in every space.

Acceptance: a message arriving in an inactive channel raises the rail and channel badges; opening
the channel clears them; restarting the desktop keeps them; mention badges are visually distinct;
opening a channel does not mark messages read before the first page is painted.

## 2. Scrollback and bounded buffers - client-local

`GET /channels/{channel_id}/messages?before={oldest_id}&limit=50` already returns the previous
page, oldest first. Add a top-of-list trigger when the scroll offset is near zero, guard it with
an `in_flight` flag, and prepend while preserving the scroll anchor (save distance from the top
or use Slint's scroll position after prepending). Stop when a page is shorter than 50. Add a
"Jump to present" affordance when the user is more than one viewport from the bottom; scrolling
to the bottom re-arms auto-scroll.

Keep the per-channel cap at 200. When a page pushes the buffer over the cap, drop from the older
end and compensate the scroll position so the visible rows do not jump. Never drop rows that are
still selected by a reaction/edit action.

Acceptance: a channel with more than 50 messages can be read backwards without duplicates or
reordering; the 200-message cap holds; switching channels keeps each buffer independent;
`after` polling still appends only messages newer than the newest id, not older pages.

## 3. Preferences, drafts and layout - client-local

Persist a versioned config file (not the session/refresh token): display name/status/color are
server-backed now, but DND, compact mode, notification choice, window geometry, last space and
channel, and per-channel drafts are local. Drafts are keyed by channel id and cleared only after
the send succeeds; keep at most a few KB per channel.

Server-backed profile writes should be debounced (for example 400-600 ms after typing stops) and
rolled back in the UI if `PATCH /me` fails. Do not write profile fields into the local config as
the source of truth after login; `/me` wins.

Acceptance: restarting restores window geometry, last channel, toggles and drafts; sending clears
the draft only on success; logging out does not delete the config; corrupted config falls back to
defaults instead of blocking startup.

## 4. Member list, user profiles and mentions - mostly client-local

The member pane itself is wired: servers show a 232 px right-hand column grouped BOTS, ONLINE,
OFFLINE (presence refreshed with the 20 s poll), bots carry a `BOT` / `BOT ✓` tag there and on
their message rows, and Home shows an "Active Now" column of online friends. Still open from the
plan below: grouping by highest role, click-through profile cards, and `@` autocomplete.

`GET /spaces/{id}/members` now includes `display_name`, `status`, `color` and `role_ids`.
`GET /spaces/{id}/roles` supplies role colors and positions. Build a member pane that groups by
the highest-position role (or shows role chips), uses the profile color only when no role color
is set, and allows clicking a member to open a profile card. The profile card can show display
name, `@username`, status, roles and an "Open DM" action; `POST /dms {username}` already exists.

For `@` autocomplete, build the candidate list from the active space's members plus friends and
filter on `display_name` and `username`. Insert `@username`, not a display name, because the
server does not resolve mentions. Escape/normalize the inserted token so a name with punctuation
still matches the mention highlighter.

Acceptance: member list loads once per space and refreshes after role changes; profile cards work
for members and friends; DMs open without creating duplicates; `@` completion filters by both
names and inserts a valid token.

## 5. Role management - existing API

The full role/permission surface already exists; it only needs desktop UI. Use:

- `GET/POST /spaces/{id}/roles`, `PATCH/DELETE /roles/{id}`.
- `PUT /spaces/{id}/members/{user}/roles` with `{role_ids}`.
- `GET/PUT/DELETE /spaces/{id}/overwrites`.

Gate edits on the space `permissions` bits returned by `GET /spaces`: `MANAGE_ROLES` for roles,
assignments and overwrites, `MANAGE_CHANNELS` for channel admin. The server re-checks; the UI
should still hide actions the user cannot use. Keep `@everyone` name/color fixed and only allow
permission edits, matching the server. After a save, refetch roles/members rather than patching
local state, because permission unions and category overwrites are computed server-side.

For composer gating, the space-level bits are not enough: a channel overwrite can deny
`SEND_MESSAGES`. Compute the effective channel permission like `server/yap-server/src/perms.rs`
does (base union, category overwrite, channel overwrite; @everyone, then roles, then member) or
ask the server to include it in a future response. Today the safest desktop behavior is to keep
the composer enabled only when the space bit allows it and let a `403` produce the inline error;
do not silently drop a typed draft.

Acceptance: creating/renaming/deleting a role refreshes every member chip; assignments survive a
reload; overwrites with allow=deny=0 delete the row; @everyone cannot be deleted.

## 6. Invite creation and renaming - existing API

`POST /spaces/{id}/invites` returns `{code}` and is gated by `CREATE_INVITE`; the code is valid
for 7 days. Build "Create invite" with copy-to-clipboard. Joining an invite is
`POST /invites/{code}` (accept a pasted full link by taking its last path segment).

The invite dialog also exposes the space's custom name (`GET`/`PUT`/`DELETE
/spaces/{id}/vanity`): `MANAGE_SPACE` holders get a claim/change field and a remove button, and
the dialog shows the resulting link. Only the official deployment has the website's `/invite`
page, so other servers show the `yap://invite/<name>?server=...` form instead.

Renaming uses `PATCH /spaces/{id} {name}` (`MANAGE_SPACE`) and
`PATCH /channels/{id} {name}` (`MANAGE_CHANNELS`); both push gateway `SpaceUpdate`/`ChannelUpdate`.
Channel names are normalized to lowercase with spaces replaced by `-`, 1-32 of `a-z0-9_-`.

Acceptance: invite copy works and joining is idempotent for an existing member; a non-admin sees
no rename action and gets a clear error if the endpoint is called anyway; a rename updates the
header without a refetch.

## 7. Realtime gateway - existing transport plus new events

The desktop already speaks `/gateway`; the new events are additive:

```
MessageUpdate   { message }                 // replace by message.id
MessageDelete   { message_id, channel_id }  // remove, including optimistic copies
ReactionUpdate  { message_id, channel_id, emoji, count, user_id, added }
Typing          { channel_id }              // client -> server
Typing          { channel_id, space_id, user_id, username } // server -> clients
```

Send `Typing` only from the active composer, at most every ~3 s, and stop when the composer is
empty. Render "X is typing" for a few seconds and prune by timeout. Reactions are broadcast only
for plaintext spaces; encrypted spaces return `400` and should hide the picker.

`Ready.user` carries the profile fields, but there is no live `ProfileUpdate` event yet. Refresh
the member list when a space is opened or a profile dialog is shown; do not assume another
member's display name is immutable for the whole session.

Acceptance: an edit updates the bubble and shows an "edited" marker; a delete removes it and any
optimistic row; reaction counts converge without a refetch; typing arrives only in the same
space and expires; a reconnect refetches history and members.

## 8. Quick switcher and shortcuts - client-local

Add Ctrl+K (Cmd+K on macOS) fuzzy switching over spaces, channels and DMs, Enter to navigate,
Esc to dismiss. Layer Esc: quick switcher, then settings/dialog, then the overlay/window. Add
Alt+Up/Down for previous/next channel and a focus-composer shortcut. Do not intercept keys while
a text field has focus except for Esc and the explicit switcher accelerator.

Acceptance: opening the switcher does not lose the current draft; navigation works for DMs and
voice channels; shortcuts do not fire while typing ordinary text.

## 9. Connection health and limits - client-local

Wrap REST and gateway calls in one retry policy: retry idempotent GETs twice with jittered
backoff; do not retry sends automatically without deduplication. Surface a compact
"Reconnecting..." state when the gateway closes or a poll fails, and a cooldown on `429` using
the server's rate-limit response (the API does not return `Retry-After`, so use a short local
backoff and re-enable after the next successful call). Keep optimistic messages distinct from
sent messages and offer Retry on failure; never silently drop a failed send.

Acceptance: closing the network shows one non-blocking banner, not a stream of dialogs; a 429
does not spam requests; a reconnect refetches history and clears stale typing indicators.

## 10. Message actions - wired for edit/delete/reactions/pictures

The message row's hover strip offers Add reaction, Run in Roblox, Edit (own author only) and
Delete (author or `MANAGE_MESSAGES`); right-click lists the same actions. Reactions are chips
under the body: click one to toggle your own, or open the picker for 👍 ❤️ 😂 🔥 🎉 👀. They work
in unencrypted channels and plaintext DMs (such as a bot DM); a DM between people is E2EE, so
reactions and pictures are hidden there.

- `PATCH /messages/{id}` returns the updated message; merge it and set `edited_at_ms`.
- `DELETE /messages/{id}` returns 204; remove the row and its optimistic copy.
- `PUT/DELETE /messages/{id}/reactions/{emoji}` returns `{emoji, count, me}`; update that emoji
  only, then let the gateway event converge other clients. `me` says whether to PUT or DELETE
  when the same emoji is clicked again.
- The composer's paperclip picks a picture. The client re-encodes a still image to a ≤384 KB
  PNG (or passes a validated animated GIF up to 3 MB / 480 px), uploads it with
  `POST /channels/{id}/attachments`, then sends a normal message naming the id with the
  composer text as the caption. The gateway `MessageCreate` carries `attachment`, so the row can
  reserve its size and fetch the bytes from `GET /attachments/{id}`.

Pictures are refused in encrypted spaces, like reactions and search. That includes every DM
between people; bot DMs and unencrypted space channels can share them.

For encrypted spaces, hide reactions and search; show the edited marker but never display
plaintext (the content stays the `yap1:` envelope). Keep the composer draft if an edit fails.

Acceptance: author-only edit is enforced in UI and by 403; MANAGE_MESSAGES can delete someone
else's message; reaction toggling is idempotent; deleted messages disappear from search results
after the next query.

## 11. Message search - server-ready, plaintext only

`GET /channels/{id}/messages/search?q=&limit=` returns newest first. Debounce input, require
1-100 characters, and show an inline empty state. Search is per-channel; a global search would
need a new endpoint or many requests, so do not fan out from the UI. Results should jump to the
message (load around it with `before`/`after` if it is outside the buffer) and highlight the
query. In an encrypted space, hide search and explain that the server cannot read ciphertext.

Acceptance: a query finds edited content, excludes deleted messages, never searches another
channel, and cannot be triggered with an empty/oversized query.

## 12. Shared profiles - server-ready

Load `GET /me` after login; use it for the local user panel and profile editor. Save with
`PATCH /me` and update the cached `Ready.user` fields. Display names fall back to usernames;
profile colors fall back to a deterministic per-name color. Messages/members/friends already
carry the fields, so a profile render must not fetch per row.

Presence uses the gateway automatically. A desktop that is playing a game publishes
`SetActivity{activity}` (op 38) on change and about once a minute; it is ephemeral, so a
reconnect resends the last line. Friends and space members receive it as `activity` on
`GET /friends` and `GET /spaces/{id}/members` and show it in place of "Online". `POST /presence`
stays the Roblox overlay's path: its freshness is what a script hand-off needs, so the desktop
must not heartbeat it. Render an empty activity as "Online".

Acceptance: profile edits survive reload and appear in sent messages; clearing display/status
falls back correctly; color 0 uses the default; profile updates do not require a gateway op.

## 13. Chat parity: edits, deletes, reactions, typing, pictures, read receipts

Edits/deletes/reactions/typing/pictures are wired as described above. Read receipts are **not**
stored server-side in this pass; treat unread state as client-local (section 1) and do not show
other users "seen" markers. If cross-device receipts become a requirement, the next protocol
step is a per-channel `last_read_id` write plus a read-state response; do not fake it from
history timestamps.

Acceptance: all four implemented behaviors survive a reconnect; an edit arrives without
reordering the list; a delete removes reactions; typing never persists after its timeout.

## 14. E2EE trust - existing key directory plus UI

`GET /spaces/{id}/keys` returns every member's published X25519 key (empty when unpublished).
Use it before composing in an encrypted space: list members with empty keys, warn that a message
cannot be wrapped for them, and refuse to send rather than falling back to plaintext. Keep key
fingerprints stable and show a changed-key warning when a cached key differs. Search and
reactions are server-rejected in encrypted spaces; hide both UI paths.

Acceptance: a member without a key produces a warning before send; no plaintext ever reaches an
encrypted space; a changed key is visible, not silently replaced.

## 15. Window snap/maximize - desktop-local

This is native window/UI behavior; there is no protocol work. Add double-click-to-maximize,
edge snap, a Reset Layout action, and persist geometry with section 3. Preserve the 300 MB RSS
gate and use the existing Slint theme tokens for the new controls.

## 16. DataModel Explorer - not applicable

The Explorer is a Roblox overlay feature; the desktop client has no DataModel. Do not port it.

## 17. Profile pictures and banners - wired

The picker in `main.rs` (`on_pick_avatar` / `on_pick_banner`) now uploads: the file is
re-encoded by `pictures::prepare_upload`, sent with `put_image`, and the server's
`ProfileUpdate` echo is what updates the UI. Removing a picture goes through `delete_image`.
The server side, the API calls and the image helpers are in place
(`docs/protocol.md#profile-pictures-and-banners`):

- `api.rs`: `put_image(kind, png)`, `delete_image(kind)`, `get_image(user_id, kind, hash)`
  (`Ok(None)` = no picture / not visible).
- `pictures.rs`: `prepare_upload(path, Pic)` (crop, resize, fresh RGB PNG under the server cap;
  strips EXIF by construction; GIFs pass through), `prepare_attachment`, and `decode(bytes,
  max_side) -> PictureData` (Send): `Pixels(SharedPixelBuffer)` for stills,
  `Animated(Vec<u8>)` for GIFs. The UI calls `PictureData::into_slint` so Slint plays the GIF.
  KLIPY message GIFs use `Klipy::fetch` (https `*.klipy.com`, 12 MB display cap) and are kept in
  a small in-memory map only; they are never uploaded or written to disk.
- Gateway: `Op::ProfileUpdate(ProfileUpdate{user})`; `v1::User` has `avatar`/`banner` hashes in
  `Ready.user`, `MemberJoin.member` and `ProfileUpdate.user`.

The wiring below is what is in the tree (core thread owns I/O and decoding; the UI only
holds `slint::Image`s):

1. `Cmd::SetPicture { kind: Pic, path }`: in a task, `spawn_blocking(prepare_upload)`, then
   `put_image`. Toast on error. Do not update the UI here: the server echoes a `ProfileUpdate`
   to our own connections and that drives the UI.
2. `Cmd::RemovePicture(Pic)`: `delete_image`.
3. `Cmd::NeedAvatar(user_id)`: the UI sends it the first time it renders someone it has no cache
   entry for. `Cmd::NeedBanner(user_id)` does the same when a profile card opens; banners are
   tracked separately so they can never replace the avatar cache. Dedupe in-flight fetches by
   `(user, kind)`.
4. Core keeps `known: HashMap<(user, Pic), hash>`, `wanted: HashSet<user>` for avatars and
   `banner_wanted: HashSet<user>`. On `Ready`, record our own hashes and fetch both (or emit
   "none"). On `ProfileUpdate`, if a hash changed: for us, a wanted avatar, or a wanted banner,
   refetch (or emit "none" when the hash is empty).
5. Fetch = `get_image(user, kind, hash)` then `spawn_blocking(decode)`: 128 px for our avatar,
   96 px for others, 960 px for banners (GIF bytes are kept whole and Slint decodes a frame at a
   time). Emit `Ev::Picture { user, kind, image: Option<PictureData> }`.
6. UI: `avatars` and `banners` are separate `HashMap<i64, Option<slint::Image>>` caches (`None`
   = known to have none; they clear and re-ask when bounded). On `Ev::Picture`: if it's us, set
   `avatar`/`has-avatar` or `banner`/`has-banner`; for avatars, store it and patch visible rows
   (message rows by `author_id`, then re-render DMs, friends, members and voice users). For a
   banner, store it and refresh the open `UserProfileCard` if it belongs to that user.
7. Slint: add `author-avatar: image, has-author-avatar: bool` to `MessageRow` and
   `avatar: image, has-avatar: bool` to `VoiceUser`, `DmItem`, `FriendItem`, `MemberRoleItem`
   (plus `dm-peer-avatar`); draw `Image { image-fit: cover; }` in the existing round tiles,
   falling back to the initial. Slint structs implement `Default`, so `..Default::default()`
   keeps the other constructors compiling.

Keep the memory gate in mind: a 96 px RGBA tile is ~36 KB, so 256 cached tiles is ~9 MB.

Known limits: a DM's peer has no id on the wire, so its sidebar row and header use a picture
only when a friend entry with that username exists. Message rows, friends, voice users and the
role-member list are keyed by user id.

## 18. Sidebar menu, categories and the emoji library - wired

- Right-clicking the channel panel itself (empty space below the rows, not a channel or a
  category header) opens Create channel, Create category, Create voice channel and Invite
  people. Create voice channel is the same dialog with the Voice tab preselected. A category
  header's menu also offers Create channel (pre-filled with that category) and Create category.
- Hold the left mouse button on a channel row and drag it onto a category header to file it
  there. Dropping it on the empty panel area below the rows removes it from its category. The
  move writes `PATCH /channels/{id} {category}`; `ChannelUpdate.category` carries the change to
  other connected clients.
- Empty categories have their own row in `categories` (new migration 0016, both backends), so
  they survive with no channels in them. `POST /spaces/{id}/categories` needs
  `MANAGE_CHANNELS`; `GET /spaces` returns the ordered labels.
- The GIF button opens the KLIPY picker; the smile button opens the offline gemoji library.
  One popup, two tabs and one search field. Emoji search matches names, tags and `:shortcodes:`
  instantly with no network; recent picks are pinned under "Frequently used" and saved in
  `voice.json`. KLIPY search is debounced and uses the app-wide key compiled into release builds from
  `KLIPY_DEFAULT_KEY` (never committed); a key saved in Settings → GIFs & Emoji or `KLIPY_API_KEY`
  can override it. The field says "Search KLIPY" and the
  footer credits KLIPY, as its terms
  require. The API gets a stable per-account `customer_id`, results keep KLIPY's order, and a
  picked GIF sends KLIPY's own HTTPS media URL with the composer text rather than re-uploading
  or caching its bytes. That is what KLIPY's integration requirements ask for, and sealing a URL
  in the message means GIFs also work in end-to-end encrypted DMs. The desktop fetches the URL
  only to draw it, never stores it, and any client on the same account shows the inline GIF.
- Rounded corners: Windows 11 DWM rounds the frameless window (`round_corners`, reapplied after
  the window is shown), and Slint uses a 12/18/26 px radius scale (`Theme.r1/r2/r3`) on cards,
  menus, pickers, tiles and the composer.
- Right-clicking a message opens Edit (own only) and Delete (author or `MANAGE_MESSAGES`);
  hovering also shows the same two actions as buttons. A message that is a whole Lua script (the
  same convention the Roblox overlay uses) also gets a **Run in Roblox** hover button: it
  confirms locally, queues the run with `POST /spaces/{id}/scripts`, and the overlay executes it
  on its next poll. Edit
  reuses the composer in place with a cancel button and seals the new text like a send;
  Delete removes the row. Both write through the REST routes from §10, and the
  `MessageUpdate`/`MessageDelete` gateway frames keep other clients in step. Reactions,
  search and the context-menu extras (copy id/link, profile) are still open.
- Still open: stickers (there is no provider wired) and file attachments other than images.

## 19. Settings > Roblox and the local Execute hand-off - wired

- A **Roblox** tab in account settings (`src/roblox.rs`) hosts a loopback HTTP endpoint on the
  first free port in 42819-42828 with a random per-run token. The tab shows the one-line
  executor loader (read-only `TextInput`; copy with Ctrl+A/Ctrl+C) and a status dot that turns
  green while the loader polled in the last four seconds.
- **Execute** fetches the obfuscated client with `GET /roblox/client` on every press and queues
  it for the loader's next poll, which takes it once and runs it with `loadstring`. The API is
  the source of truth, so a deployed overlay update lands on the next Execute without a
  restart or a sign-out. Pressing Execute again replaces the queue. The API endpoint needs a signed-in
  person and sends `Cache-Control: no-store`; the loopback bridge is token-gated.
- `client/roblox/pack.mjs` packs `YapOverlay.lua` into `server/yap-server/assets/roblox_client.lua`,
  `server/yap-server/assets/roblox_build.txt` and `server/worker/src/roblox_client.ts`. Run it
  after every overlay change; `--check` fails if the generated files are stale. Obfuscation
  deters casual copying only (see `SECURITY.md`).
- The overlay auto-updates itself: every 60 s it polls the public `/roblox/build`; when the id
  differs from its own, it fetches `/roblox/client` and runs it with the executor's
  `loadstring`. This needs a signed-in session with Remember me on (the new copy restores it)
  and never fires while the composer has focus. The Studio bridge cannot `loadstring`, so there
  Execute remains the update path.
- The overlay now starts in a live game through an executor as well as in a Studio playtest.
  There is no `RunService:IsStudio()` gate: the client guard only refuses Studio edit mode
  (no LocalPlayer, not running), and the server-side bridge starts wherever `HttpService` can
  be enabled, warning plainly when it cannot.
- Not verified live: the loader against a real executor, and the overlay in a live game. The
  executor must provide `syn.request`/`http.request`/`http_request`/`request` and `loadstring`.

## 20. Games & Apps and the built-in slash menu - wired

- Settings gained a **Games & Apps** section with **Registered Games** and **Activity Privacy**.
  `src/games.rs` takes a Toolhelp32 process snapshot every 15 s and matches executable names
  against a built-in catalogue plus games the user added; only games running at that moment are
  listed, so a closed game leaves no row and no "last played" history is invented. Each row's
  switch mutes that game's activity, and the master switch publishes nothing at all.
  Choices live in `%APPDATA%/Yap/games.json`, separate from `voice.json`.
- The activity card above the user panel shows the running game and "Now playing!", or the
  Roblox loader's status when no game runs; with neither it is hidden. Its gear opens
  Registered Games or the Roblox tab, matching what it shows. Running games also ask
  `src/games.rs` for a 128 px page image from Wikipedia (logo/cover/app-icon first, cached by
  name); only the game name is sent and a miss keeps the letter tile.
- Detection is Windows-only (Toolhelp32). Other builds say so on the page and keep the list
  empty; there is no fake fallback and no game-library scan.
- The composer's `/` menu starts with Yap's built-ins — `/shrug`, `/tableflip`, `/unflip` and
  `/roll [NdM]` — then the open space's bot commands. It never opens in a DM. Picking a row
  inserts the command; sending expands a built-in locally before the message leaves the
  machine. An unknown command is sent as typed.
- **Game Overlay** and **Connected Apps** from Discord's section are deliberately absent: Yap
  draws no in-game overlay and links no third-party accounts, and empty pages would claim
  otherwise.

## Verification checklist for the desktop builder

1. `cargo check -p yap-desktop` and `cargo build -p yap-desktop`; keep the RSS gate in mind.
2. Slice suite in-process and against `wrangler dev` for the endpoints above.
3. Sign in, set a profile, open two windows: edit/delete/react and verify the other updates.
4. Scroll a channel past 200 rows, load older pages, switch channels and return.
5. Restart: unread badges, drafts, geometry and last channel return; tokens do not persist.
6. Encrypted space: search/reactions hidden, missing-key warning shown, send remains envelope-only.

## Deliberate gaps in this pass

- No server-side read receipts or cross-device unread cursor.
- No live profile-update event; member/profile views refetch.
- Remaining Roblox overlay gaps: role permission/assignment editing and the full role
  editor. Channel/category creation, drag-to-category, name-only role create/delete,
  message edit/delete and reaction toggling are wired there now.
- No gateway resume; reconnect refetches, as before.