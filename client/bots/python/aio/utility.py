"""Help, ping, space and member info, avatars, reaction polls and invites."""

from __future__ import annotations

import time
from typing import Any

from yapbot import YapError

from .help import command, render
from .permissions import MANAGE_MESSAGES, allowed, describe
from .util import chunk, human

POLL_EMOJI = ("1️⃣", "2️⃣", "3️⃣", "4️⃣", "5️⃣", "6️⃣", "7️⃣", "8️⃣", "9️⃣", "🔟")


def setup(app: Any) -> None:
    bot, store, live = app.bot, app.store, app.live

    def board(poll: dict[str, Any]) -> str:
        lines = [f"**{poll['question']}**", ""]
        for emoji, option, count in zip(POLL_EMOJI, poll["options"], poll["counts"]):
            lines.append(f"{emoji} {option} — **{count}**")
        lines.append("")
        if poll["closed"]:
            lines.append("Poll closed.")
        else:
            lines.append(f"`{bot.prefix}poll close {poll['message_id']}` closes it.")
        return "\n".join(lines)

    async def close(ctx: Any, message_id: str) -> None:
        poll = store.poll(message_id)
        if poll is None:
            return await ctx.reply("That message is not a poll I posted.")
        if int(poll["author_id"]) != int(ctx.author_id):
            if not await allowed(live, ctx, MANAGE_MESSAGES):
                return
        store.close_poll(message_id)
        closed = store.poll(message_id)
        if closed is None:
            return
        try:
            await bot.rest.edit_message(message_id, board(closed))
        except YapError as exc:
            return await ctx.reply(f"Could not close the poll: {exc.message}")
        await ctx.reply("Poll closed.")

    @command(
        app,
        "Utility",
        "help [command]",
        "List every command, or explain one.",
        aliases=("commands",),
        slash="List every command",
    )
    async def help_command(ctx: Any, name: str = "") -> None:
        for part in chunk(render(bot.prefix, name)):
            await ctx.reply(part)

    @command(
        app,
        "Utility",
        "ping",
        "Check that the bot is awake, with its gateway round trip.",
        slash="Check that the bot is awake",
    )
    async def ping_command(ctx: Any) -> None:
        up = human(max(0, int(time.time() - app.started)))
        await ctx.reply(f"pong — {bot.latency_ms} ms, up {up}")

    @command(
        app,
        "Utility",
        "spaceinfo",
        "Show this space's size and your permissions.",
        aliases=("serverinfo",),
        slash="Show this space's details",
    )
    async def spaceinfo_command(ctx: Any) -> None:
        space = await live.space(ctx.space_id)
        if space is None:
            return await ctx.reply("I cannot see this space.")
        members = await live.members(ctx.space_id)
        bits = await live.perms(ctx.space_id, ctx.author_id)
        lines = [
            f"**{space['name']}**",
            f"id `{space['id']}`, owner `{space.get('owner_id', '')}`",
            f"{len(space.get('channels', []))} channels, "
            f"{len(space.get('categories', []))} categories, {len(members)} members"
            + (", end-to-end encrypted" if space.get("encrypted") else ""),
            f"your permissions: {describe(bits)}",
        ]
        for part in lines:
            await ctx.reply(part)

    @command(
        app,
        "Utility",
        "userinfo [user]",
        "Show a member's profile, roles and presence.",
        slash="Show a member's details",
    )
    async def userinfo_command(ctx: Any, who: str = "") -> None:
        member = await live.member(ctx.space_id, who or ctx.author_id)
        if member is None:
            return await ctx.reply(f"`{who}` is not in this space.")
        roles = await live.roles(ctx.space_id)
        names = {str(role["id"]): role["name"] for role in roles}
        carried = [
            names.get(str(role_id), str(role_id))
            for role_id in member.get("role_ids", [])
        ]
        shown = member.get("display_name") or member["username"]
        lines = [
            f"**{shown}** (`{member['username']}`)"
            + (" — BOT" if member.get("bot") else ""),
            f"id `{member['id']}`",
            f"status: {member.get('status') or 'none'}",
            ("online" if member.get("online") else "offline")
            + (f", {member['activity']}" if member.get("activity") else ""),
            f"roles: {', '.join(carried) if carried else 'none'}",
        ]
        for part in lines:
            await ctx.reply(part)

    @command(
        app,
        "Utility",
        "avatar [user]",
        "Link a member's profile picture.",
        slash="Link a member's avatar",
    )
    async def avatar_command(ctx: Any, who: str = "") -> None:
        member = await live.member(ctx.space_id, who or ctx.author_id)
        if member is None:
            return await ctx.reply(f"`{who}` is not in this space.")
        shown = member.get("display_name") or member["username"]
        await ctx.reply(
            f"**{shown}**'s avatar: {bot.base}/api/v1/users/{member['id']}/avatar"
        )

    @command(
        app,
        "Utility",
        'poll "<question>" | <option> | <option>',
        "Post a reaction poll; `poll close <id>` closes it.",
        slash="Post a reaction poll",
    )
    async def poll_command(ctx: Any, *args: str) -> None:
        if args and args[0].lower() == "close":
            if len(args) < 2 or not args[1].isdigit():
                return await ctx.reply(f"Use `{bot.prefix}poll close <message_id>`.")
            return await close(ctx, args[1])
        raw = ctx.content.split(None, 1)
        if len(raw) < 2 or not raw[1].strip():
            return await ctx.reply(
                f'Use `{bot.prefix}poll Pizza or tacos? | Pizza | Tacos`.'
            )
        parts = [part.strip() for part in raw[1].split("|")]
        question, options = parts[0], [part for part in parts[1:] if part]
        if not 2 <= len(options) <= 10:
            return await ctx.reply("Give a question and 2-10 options, separated by `|`.")
        if len(question) > 250:
            return await ctx.reply("Keep the question under 250 characters.")
        if any(len(option) > 80 for option in options):
            return await ctx.reply("Keep each option under 80 characters.")
        poll = {"question": question, "options": options, "counts": [0] * len(options)}
        try:
            message = await bot.rest.send_message(ctx.channel_id, board(poll))
        except YapError as exc:
            return await ctx.reply(f"Could not post the poll: {exc.message}")
        store.add_poll(
            message["id"], ctx.space_id, ctx.channel_id, ctx.author_id, question, options
        )
        for emoji in POLL_EMOJI[: len(options)]:
            try:
                await bot.rest.add_reaction(message["id"], emoji)
            except YapError:
                pass
        await ctx.reply(
            f"Poll posted. `{bot.prefix}poll close {message['id']}` closes it."
        )

    @command(
        app,
        "Utility",
        "invite",
        "Create a fresh invite to this space, valid for 7 days.",
        slash="Create an invite to this space",
    )
    async def invite_command(ctx: Any) -> None:
        try:
            invite = await bot.rest.create_invite(ctx.space_id)
        except YapError as exc:
            return await ctx.reply(f"Could not create an invite: {exc.message}")
        await ctx.reply(f"{bot.base}/invite/{invite['code']}")

    @bot.event("reaction_update")
    async def tally(event: Any) -> None:
        if int(event.user_id) == bot.user_id:
            return  # the bot's own seed reactions are not votes
        poll = store.poll(event.message_id)
        if poll is None or poll["closed"]:
            return
        try:
            index = POLL_EMOJI.index(event.emoji)
        except ValueError:
            return
        if index >= len(poll["options"]):
            return
        updated = store.vote(event.message_id, index, 1 if event.added else -1)
        if updated is None:
            return
        try:
            await bot.rest.edit_message(event.message_id, board(updated))
        except YapError as exc:
            bot.log.warning("could not update the poll: %s", exc.message)
