# Yap AIO

One bot account for a Yap space: moderation, automod, audit logging, tickets,
reaction roles, welcome and auto-role, tags and autoresponders, polls, optional XP and
ranks, and the usual utility commands. It is built on `yapbot` and speaks the same gateway and REST
protocol as every Yap client — no Discord library, no separate dashboard.

## Run

```sh
cd client/bots/python
python -m venv .venv && . .venv/bin/activate     # Windows: .venv\Scripts\activate
pip install -r requirements.txt

export YAP_SERVER=https://api.foreskin.dev        # or your own server
export YAP_BOT_TOKEN=yapbot_...                   # developer portal, shown once
python -m aio
```

`client/bots/python/.env` is read too, so the token need not be exported.
`YAP_PREFIX` (default `!`) and `YAP_AIO_DB` (default `aio.db` beside the package)
are optional. Create the account at `yap.foreskin.dev/developer` → **New Application**;
a bot has no password, so that token is the whole credential.

## Permissions

Invite the bot like a person, granting the bits its commands need:

| Permission | Bit | Used by |
|---|---|---|
| View Channel, Send Messages | 3 | every reply |
| Manage Messages | 256 | warnings, mutes, purge, automod, warn limit |
| Kick Members | 512 | `kick` |
| Ban Members | 1024 | `ban`, `unban`, `banlist` |
| Manage Channels | 8 | tickets, categories, panel |
| Manage Roles | 16 | mute role, reaction roles |
| Create Invite | 4 | `invite` (already in `@everyone`) |

Inside a space a bot is an ordinary member: the server re-checks every REST call and
answers `403`. The bot's own check only explains which bit is missing before trying,
so a stale cache costs a refusal, not access. Anyone with `Manage Space`/`Manage
Channels`/`Manage Roles` as appropriate can change that part of the configuration.

## First setup

```
!settings                         # what is configured
!setlogs #mod-log                  # audit lines
!setwelcome #general Welcome {user} to {space}! ({count} members)
!setstaff Staff                    # tickets trust this role
!settickets Tickets                # created if missing
!setclosed Closed Tickets          # created if missing
!ticket panel                      # post the 🎟️ panel in this channel
!levels on                          # XP and ranks (off by default)
```

`{user}`, `{space}` and `{count}` are the only welcome placeholders. A welcome is
off until `!setwelcome` names a channel, and automod is off until `!automod on`.

## Commands

Prefix is `!`; the same handlers are listed behind `/` (the server accepts at most 25
slash commands, so the less common ones are prefix-only).

**Moderation** — `ban <user> [reason]`, `unban <user>`, `banlist`, `kick <user>
[reason]`, `warn <user> [reason]`, `warnings [user]`, `delwarn <id>`, `clearwarns
<user>`, `mute <user> [duration] [reason]`, `unmute <user>`, `purge <1-100>`, `snipe`.

**Automod** — `automod [on|off]`, `automod invites|mentions|spam on|off`, `filter
add|remove|list [word]`. Filtered words match whole words; invite links, mention
floods (6+) and spam (8 messages in 5 s) are checked when automod is on. Spam mutes
for 10 minutes. Automod is plaintext-only, like every server-side feature.

**Tickets** — `ticket` opens a private channel under the ticket category; `ticket
panel` posts the 🎟️ message staff react to; `ticket close` (opener or staff) moves
it to the closed category and stops the opener sending; `ticket delete` (staff)
deletes it. One open ticket per person per space.

**Roles** — `reactionrole add <message_id> <emoji> <role>`, `reactionrole remove
<message_id> <emoji>`, `reactionrole list`. The bot adds the emoji to the message so
the picker is there; `reactionrole` is also spelled `/reactionrole`.

**Settings** — `settings`, `setlogs`, `setwelcome`, `setautorole`, `setstaff`,
`setmute`, `settickets`, `setclosed`, `setwarnlimit`.

**Utility** — `help [command]`, `ping`, `spaceinfo`, `userinfo [user]`, `avatar
[user]`, `poll "<question>" | <option> | ...` and `poll close <id>`, `invite`.

**Levels** — `rank [user]`, `top`, `levels [on|off]`. A message earns 15-25 XP at
most once a minute (commands earn nothing); 100 XP is level 1, 400 level 2. Off by
default.

**Tags** — `tag [name]`, `tag add|remove|list`, `autoresponder add|remove|list`.
An autoresponder answers any plaintext message containing its trigger, once; both hold
at most 100 entries per space.

**Fun** — `8ball <question>`, `roll [2d6]`, `choose <a> | <b>`, `coinflip`.

## How a mute works

Yap has no timeout, so a mute is a role (`Muted` by default) with `Send Messages`
denied on every text channel, plus a timer in `aio.db`. The role is created on first
use when the bot has `Manage Roles`, and newly created text channels get the same
deny. The muted person can still read. Reaching the warn limit (3 by default) mutes
for an hour.

## Storage

`aio.db` (SQLite, beside the package, gitignored): per-space settings, warnings,
tags, autoresponders, filter words, reaction-role bindings, tickets, mute expiries,
poll counts and XP. No message content is written there: `logs.py` keeps a bounded
recent-message cache in memory so a delete log can name its author, and it is gone
when the bot stops. Sealed spaces leave no copy at all, because the library drops
`yap1:` envelopes before commands and events run.

## What it does not do

- No voice, no music, no audio: Yap carries no audio through the server.
- No member-leave announcement: the gateway has no leave event, so a kick or ban is
  logged when the bot performs it and in the space's own audit log.
- No transcripts: deleting a ticket deletes its messages with it.
- No DM warnings: a bot cannot open a DM between people, and that DM would be
  end-to-end encrypted anyway.
- No dashboard: configuration is the `set*` commands above.
