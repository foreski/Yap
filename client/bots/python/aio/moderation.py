"""Bans, kicks, warnings, mutes, purge and snipe.

Yap bans and kicks by REST; it has no timeout, so a mute is a `Muted` role with
`SEND_MESSAGES` denied on every text channel, plus a local expiry. The role is
created on first use when the bot has `MANAGE_ROLES`.
"""

from __future__ import annotations

import asyncio
import time
from typing import Any

from yapbot import YapError

from . import logs
from .help import command
from .permissions import BAN, KICK, MANAGE_MESSAGES, SEND_MESSAGES, allowed
from .util import ago, chunk, duration, human, short

MUTE_TASKS: dict[tuple[int, int], asyncio.Task] = {}
WARNING_MUTE_SECONDS = 3600


async def deny_send(
    app: Any, space_id: int, channel: dict[str, Any], role: dict[str, Any]
) -> None:
    """Deny sending for the mute role; it still reads what it could read."""
    try:
        await app.bot.rest.put_overwrite(
            space_id,
            scope="channel",
            scope_id=channel["id"],
            target_kind="role",
            target_id=role["id"],
            deny=SEND_MESSAGES,
        )
    except YapError as exc:
        app.bot.log.warning(
            "could not deny send in #%s: %s", channel["name"], exc.message
        )


async def muted_role(app: Any, space_id: int) -> dict[str, Any] | None:
    name = app.store.settings(space_id)["mute_role"]
    role = await app.live.role(space_id, name)
    if role is not None:
        return role
    try:
        role = await app.bot.rest.create_role(space_id, name, permissions=0)
    except YapError as exc:
        app.bot.log.warning("could not create %r: %s", name, exc.message)
        return None
    app.live.forget_roles(space_id)
    for channel in await app.live.text_channels(space_id):
        await deny_send(app, space_id, channel, role)
    return role


async def mute_member(
    app: Any, space_id: int, user_id: int, seconds: int, reason: str
) -> int | None:
    """Give the mute role and remember until when; None when the role is out of reach."""
    role = await muted_role(app, space_id)
    if role is None:
        return None
    member = await app.live.member(space_id, user_id)
    if member is None:
        return None
    roles = {int(role_id) for role_id in member.get("role_ids", [])}
    roles.add(int(role["id"]))
    try:
        await app.bot.rest.set_member_roles(space_id, user_id, sorted(roles))
    except YapError as exc:
        app.bot.log.warning("could not mute %s: %s", user_id, exc.message)
        return None
    until = int(time.time()) + max(1, int(seconds))
    app.store.mute(space_id, user_id, until)
    app.live.forget_members(space_id)
    schedule(app, space_id, user_id, until)
    await logs.audit(
        app,
        space_id,
        f"**Mute** `{member['username']}` for {human(seconds)} — {short(reason, 100)}",
    )
    return until


async def unmute_member(app: Any, space_id: int, user_id: int) -> None:
    key = (int(space_id), int(user_id))
    task = MUTE_TASKS.pop(key, None)
    if task is not None:
        task.cancel()
    name = app.store.settings(space_id)["mute_role"]
    role = await app.live.role(space_id, name)
    member = await app.live.member(space_id, user_id)
    if role is not None and member is not None:
        roles = [
            role_id
            for role_id in member.get("role_ids", [])
            if int(role_id) != int(role["id"])
        ]
        try:
            await app.bot.rest.set_member_roles(space_id, user_id, roles)
        except YapError as exc:
            app.bot.log.warning("could not unmute %s: %s", user_id, exc.message)
    app.store.unmute(space_id, user_id)
    app.live.forget_members(space_id)


def schedule(app: Any, space_id: int, user_id: int, until: int) -> None:
    key = (int(space_id), int(user_id))
    old = MUTE_TASKS.pop(key, None)
    if old is not None:
        old.cancel()

    async def later() -> None:
        await asyncio.sleep(max(0, int(until) - int(time.time())))
        MUTE_TASKS.pop(key, None)
        await unmute_member(app, int(space_id), int(user_id))

    MUTE_TASKS[key] = asyncio.ensure_future(later())


def setup(app: Any) -> None:
    bot, store, live = app.bot, app.store, app.live

    @command(
        app,
        "Moderation",
        "ban <user> [reason]",
        "Ban someone, even if they already left.",
        slash="Ban a member, keeping them out",
    )
    async def ban_command(ctx: Any, who: str = "", *reason: str) -> None:
        if not await allowed(live, ctx, BAN):
            return
        if not who:
            return await ctx.reply(f"Who? `{bot.prefix}ban <username> [reason]`.")
        note = " ".join(reason).strip()
        try:
            await bot.rest.ban(ctx.space_id, who, note)
        except YapError as exc:
            return await ctx.reply(f"Could not ban `{who}`: {exc.message}")
        await ctx.reply(
            f"Banned `{who}`." + (f" Reason: {note}" if note else "")
        )
        await logs.audit(
            app,
            ctx.space_id,
            f"**Ban** `{who}` by **{ctx.author}**"
            + (f" — {short(note, 100)}" if note else ""),
        )

    @command(
        app,
        "Moderation",
        "unban <user>",
        "Lift a ban; it does not re-add them.",
        slash="Lift a ban",
    )
    async def unban_command(ctx: Any, who: str = "") -> None:
        if not await allowed(live, ctx, BAN):
            return
        if not who:
            return await ctx.reply(f"Who? `{bot.prefix}unban <username>`.")
        try:
            await bot.rest.unban(ctx.space_id, who)
        except YapError as exc:
            return await ctx.reply(f"Could not unban `{who}`: {exc.message}")
        await ctx.reply(f"Unbanned `{who}`. They need a fresh invite to come back.")
        await logs.audit(app, ctx.space_id, f"**Unban** `{who}` by **{ctx.author}**")

    @command(
        app,
        "Moderation",
        "banlist",
        "List the space's bans, newest first.",
        aliases=("bans",),
    )
    async def banlist_command(ctx: Any) -> None:
        if not await allowed(live, ctx, BAN):
            return
        try:
            banned = await bot.rest.bans(ctx.space_id)
        except YapError as exc:
            return await ctx.reply(f"Could not read the bans: {exc.message}")
        if not banned:
            return await ctx.reply("Nobody is banned.")
        lines = [f"**Bans** ({len(banned)})"]
        for one in banned:
            reason = short(one["reason"], 100)
            who = one["by_name"] or "unknown"
            lines.append(
                f"**{one['username']}** — {reason or 'no reason'} "
                f"(by {who}, {ago(one['created_at_ms'])})"
            )
        for part in chunk("\n".join(lines)):
            await ctx.reply(part)

    @command(
        app,
        "Moderation",
        "kick <user> [reason]",
        "Remove a member; a fresh invite can bring them back.",
        slash="Kick a member",
    )
    async def kick_command(ctx: Any, who: str = "", *reason: str) -> None:
        if not await allowed(live, ctx, KICK):
            return
        if not who:
            return await ctx.reply(f"Who? `{bot.prefix}kick <username> [reason]`.")
        note = " ".join(reason).strip()
        try:
            await bot.rest.kick(ctx.space_id, who)
        except YapError as exc:
            return await ctx.reply(f"Could not kick `{who}`: {exc.message}")
        await ctx.reply(f"Kicked `{who}`." + (f" Reason: {note}" if note else ""))
        await logs.audit(
            app,
            ctx.space_id,
            f"**Kick** `{who}` by **{ctx.author}**"
            + (f" — {short(note, 100)}" if note else ""),
        )

    @command(
        app,
        "Moderation",
        "warn <user> [reason]",
        "Record a warning; the limit mutes automatically.",
        slash="Warn a member",
    )
    async def warn_command(ctx: Any, who: str = "", *reason: str) -> None:
        if not await allowed(live, ctx, MANAGE_MESSAGES):
            return
        if not who:
            return await ctx.reply(f"Who? `{bot.prefix}warn <username> [reason]`.")
        member = await live.member(ctx.space_id, who)
        if member is None:
            return await ctx.reply(f"`{who}` is not in this space.")
        note = " ".join(reason).strip() or "No reason given."
        warning_id = store.add_warning(
            ctx.space_id, member["id"], ctx.author_id, ctx.author, note
        )
        count = len(store.warnings(ctx.space_id, member["id"]))
        limit = int(store.settings(ctx.space_id)["warn_limit"])
        name = member.get("display_name") or member["username"]
        lines = [f"Warned **{name}** ({count}/{limit}), case #{warning_id}: {note}"]
        if count >= limit:
            until = await mute_member(
                app,
                ctx.space_id,
                int(member["id"]),
                WARNING_MUTE_SECONDS,
                f"{count} warnings",
            )
            if until is not None:
                lines.append(f"Automatically muted for {human(WARNING_MUTE_SECONDS)}.")
        await ctx.reply("\n".join(lines))
        await logs.audit(
            app,
            ctx.space_id,
            f"**Warn** `{member['username']}` by **{ctx.author}** — {short(note, 100)}",
        )

    @command(
        app,
        "Moderation",
        "warnings [user]",
        "Show someone's warnings and their case ids.",
        slash="Show a member's warnings",
    )
    async def warnings_command(ctx: Any, who: str = "") -> None:
        if not await allowed(live, ctx, MANAGE_MESSAGES):
            return
        member = await live.member(ctx.space_id, who or ctx.author_id)
        if member is None:
            return await ctx.reply(f"`{who}` is not in this space.")
        rows = store.warnings(ctx.space_id, member["id"])
        name = member.get("display_name") or member["username"]
        if not rows:
            return await ctx.reply(f"**{name}** has no warnings.")
        lines = [f"**{name}** has {len(rows)} warning(s):"]
        for row in rows:
            lines.append(
                f"`#{row['id']}` — {short(row['reason'], 120)} "
                f"(by {row['moderator']}, {ago(row['created_at'])})"
            )
        for part in chunk("\n".join(lines)):
            await ctx.reply(part)

    @command(
        app,
        "Moderation",
        "delwarn <id>",
        "Delete one warning by its case id.",
    )
    async def delwarn_command(ctx: Any, warning_id: str = "") -> None:
        if not await allowed(live, ctx, MANAGE_MESSAGES):
            return
        try:
            number = int(warning_id)
        except ValueError:
            return await ctx.reply(
                f"Give the case id from `{bot.prefix}warnings`: `{bot.prefix}delwarn 3`."
            )
        row = store.warning(number)
        if row is None or int(row["space_id"]) != int(ctx.space_id):
            return await ctx.reply(f"There is no warning `#{number}` here.")
        store.delete_warning(number)
        await ctx.reply(f"Deleted warning `#{number}`.")
        await logs.audit(
            app, ctx.space_id, f"**Warning deleted** `#{number}` by **{ctx.author}**"
        )

    @command(
        app,
        "Moderation",
        "clearwarns <user>",
        "Delete every warning someone has.",
    )
    async def clearwarns_command(ctx: Any, who: str = "") -> None:
        if not await allowed(live, ctx, MANAGE_MESSAGES):
            return
        if not who:
            return await ctx.reply(f"Who? `{bot.prefix}clearwarns <username>`.")
        member = await live.member(ctx.space_id, who)
        if member is None:
            return await ctx.reply(f"`{who}` is not in this space.")
        gone = store.clear_warnings(ctx.space_id, member["id"])
        name = member.get("display_name") or member["username"]
        await ctx.reply(f"Cleared {gone} warning(s) for **{name}**.")
        await logs.audit(
            app,
            ctx.space_id,
            f"**Warnings cleared** for `{member['username']}` by **{ctx.author}**",
        )

    @command(
        app,
        "Moderation",
        "mute <user> [duration] [reason]",
        "Give the mute role; 10m by default, e.g. `1h`.",
        slash="Mute a member with the mute role",
    )
    async def mute_command(ctx: Any, who: str = "", *rest: str) -> None:
        if not await allowed(live, ctx, MANAGE_MESSAGES):
            return
        if not who:
            return await ctx.reply(
                f"Who? `{bot.prefix}mute <username> [10m] [reason]`."
            )
        words = list(rest)
        seconds = 600
        if words:
            parsed = duration(words[0])
            if parsed is not None:
                seconds = parsed
                words = words[1:]
        reason = " ".join(words).strip() or "No reason given."
        member = await live.member(ctx.space_id, who)
        if member is None:
            return await ctx.reply(f"`{who}` is not in this space.")
        until = await mute_member(
            app, ctx.space_id, int(member["id"]), seconds, reason
        )
        if until is None:
            role = store.settings(ctx.space_id)["mute_role"]
            return await ctx.reply(
                f"Could not mute **{member['username']}**: I need **Manage Roles** "
                f"and the `{role}` role has to be assignable."
            )
        name = member.get("display_name") or member["username"]
        await ctx.reply(f"Muted **{name}** for {human(seconds)}. Reason: {reason}")

    @command(
        app,
        "Moderation",
        "unmute <user>",
        "Take the mute role off before it expires.",
        slash="Unmute a member",
    )
    async def unmute_command(ctx: Any, who: str = "") -> None:
        if not await allowed(live, ctx, MANAGE_MESSAGES):
            return
        if not who:
            return await ctx.reply(f"Who? `{bot.prefix}unmute <username>`.")
        member = await live.member(ctx.space_id, who)
        if member is None:
            return await ctx.reply(f"`{who}` is not in this space.")
        await unmute_member(app, ctx.space_id, int(member["id"]))
        name = member.get("display_name") or member["username"]
        await ctx.reply(f"Unmuted **{name}**.")
        await logs.audit(
            app,
            ctx.space_id,
            f"**Unmute** `{member['username']}` by **{ctx.author}**",
        )

    @command(
        app,
        "Moderation",
        "purge <count>",
        "Delete the last 1-100 messages in this channel.",
        slash="Delete recent messages",
    )
    async def purge_command(ctx: Any, count: str = "10") -> None:
        if not await allowed(live, ctx, MANAGE_MESSAGES):
            return
        try:
            number = int(count)
        except ValueError:
            return await ctx.reply("Give me a count, 1-100.")
        if not 1 <= number <= 100:
            return await ctx.reply("Between 1 and 100 messages.")
        history = await bot.rest.history(ctx.channel_id, number, before=ctx.message_id)
        gone = 0
        for message in history:
            try:
                await bot.rest.delete_message(message["id"])
                gone += 1
            except YapError as exc:
                if exc.status != 404:  # already deleted by someone else
                    bot.log.warning(
                        "could not delete %s: %s", message["id"], exc.message
                    )
        await ctx.reply(f"Deleted {gone} message(s).")
        await logs.audit(
            app,
            ctx.space_id,
            f"**Purge** {gone} in {logs.channel_label(ctx.channel_id)} by **{ctx.author}**",
        )

    @command(
        app,
        "Moderation",
        "snipe",
        "Show the last message deleted in this channel.",
    )
    async def snipe_command(ctx: Any) -> None:
        if not await allowed(live, ctx, MANAGE_MESSAGES):
            return
        row = logs.last_deleted(ctx.channel_id)
        if row is None:
            return await ctx.reply("I have not seen a message deleted here.")
        await ctx.reply(
            f"**{row['author']}** ({ago(row['at'])}):\n"
            f"{short(row['content'], 1500) or '(no text)'}"
        )

    @bot.event("ready")
    async def resume_mutes(_ready: Any) -> None:
        now = int(time.time())
        for row in store.mutes():
            space_id, user_id = int(row["space_id"]), int(row["user_id"])
            until = int(row["until"])
            if until <= now:
                await unmute_member(app, space_id, user_id)
            else:
                schedule(app, space_id, user_id, until)

    @bot.event("channel_create")
    async def mute_new_channel(event: Any) -> None:
        channel = event.channel
        if int(channel.kind) != 0:
            return  # voice channels have nothing to send
        space_id = int(channel.space_id)
        role = await live.role(space_id, store.settings(space_id)["mute_role"])
        if role is None:
            return
        await deny_send(
            app, space_id, {"id": channel.id, "name": channel.name}, role
        )
