"""A ticket panel, private channels under a category, and closing them.

A ticket is a normal channel: Yap has no ticket model, so the bot stores which
channel belongs to whom and uses overwrites to hide it from `@everyone`. Closing
moves it to the closed category and denies the opener `SEND_MESSAGES` while staff
keep both reading and sending.
"""

from __future__ import annotations

import time
from typing import Any

from yapbot import YapError

from . import logs
from .help import command
from .permissions import MANAGE_CHANNELS, SEND_MESSAGES, VIEW_CHANNEL, allowed

PANEL = "🎟️"
OPENING: dict[tuple[int, int], float] = {}
OPEN_COOLDOWN = 30.0


def setup(app: Any) -> None:
    bot, store, live = app.bot, app.store, app.live

    async def is_staff(space_id: int, user_id: int) -> bool:
        """A configured staff role, or `MANAGE_CHANNELS`; the owner always passes."""
        if await live.perms(space_id, user_id) & MANAGE_CHANNELS:
            return True
        name = store.settings(space_id)["staff_role"]
        if not name:
            return False
        role = await live.role(space_id, name)
        member = await live.member(space_id, user_id)
        return bool(
            role
            and member
            and any(int(other) == int(role["id"]) for other in member.get("role_ids", []))
        )

    async def overwrite(
        space_id: int,
        channel_id: int,
        kind: str,
        target: int | str,
        *,
        allow: int = 0,
        deny: int = 0,
    ) -> None:
        try:
            await bot.rest.put_overwrite(
                space_id,
                scope="channel",
                scope_id=channel_id,
                target_kind=kind,
                target_id=target,
                allow=allow,
                deny=deny,
            )
        except YapError as exc:
            bot.log.warning("could not set an overwrite: %s", exc.message)

    async def category(space_id: int, name: str) -> str:
        """The category label, added when it is missing so `!settickets` just works."""
        if not name:
            return ""
        space = await live.space(space_id)
        if space and name in space.get("categories", []):
            return name
        try:
            await bot.rest.create_category(space_id, name)
        except YapError as exc:
            bot.log.warning("could not add category %r: %s", name, exc.message)
            return ""
        live.forget_spaces()
        return name

    async def unique(space_id: int, base: str) -> str:
        taken = {channel["name"].lower() for channel in await live.channels(space_id)}
        if base not in taken:
            return base
        for number in range(2, 10):
            name = f"{base}-{number}"
            if name not in taken:
                return name
        return f"{base}-{int(time.time())}"

    async def open_ticket(
        space_id: int, member: dict[str, Any]
    ) -> tuple[dict[str, Any] | None, bool]:
        """The open ticket and whether it was just created."""
        existing = store.ticket_of_user(space_id, int(member["id"]))
        if existing is not None:
            return existing, False
        settings = store.settings(space_id)
        group = await category(space_id, settings["ticket_category"])
        base = f"ticket-{member['username'].lower()}"[:32]
        name = await unique(space_id, base)
        try:
            channel = await bot.rest.create_channel(space_id, name, category=group)
        except YapError as exc:
            bot.log.warning("could not open a ticket: %s", exc.message)
            return None, False
        channel_id = int(channel["id"])
        live.forget_channel(channel_id)
        # `@everyone` loses the channel; the opener and the bot then get it back, and
        # the staff role too when one is configured. The bot's install role starts at
        # 0 bits, so it needs its own member overwrite to be able to answer.
        await overwrite(space_id, channel_id, "role", space_id, deny=VIEW_CHANNEL)
        await overwrite(
            space_id,
            channel_id,
            "member",
            int(member["id"]),
            allow=VIEW_CHANNEL | SEND_MESSAGES,
        )
        await overwrite(
            space_id,
            channel_id,
            "member",
            bot.user_id,
            allow=VIEW_CHANNEL | SEND_MESSAGES,
        )
        if settings["staff_role"]:
            staff_role = await live.role(space_id, settings["staff_role"])
            if staff_role is not None:
                await overwrite(
                    space_id,
                    channel_id,
                    "role",
                    staff_role["id"],
                    allow=VIEW_CHANNEL | SEND_MESSAGES,
                )
        store.open_ticket(channel_id, space_id, member["id"], member["username"])
        who = member.get("display_name") or member["username"]
        try:
            await bot.rest.send_message(
                channel_id,
                f"**Ticket** for **{who}**\n"
                f"Thanks for opening one. Staff will be with you shortly; "
                f"`{bot.prefix}ticket close` when it is done.",
            )
        except YapError as exc:
            bot.log.warning("could not greet the ticket: %s", exc.message)
        await logs.audit(
            app, space_id, f"**Ticket opened** by **{member['username']}** — #{name}"
        )
        return store.ticket(channel_id), True

    async def close_ticket(space_id: int, ticket: dict[str, Any]) -> str:
        settings = store.settings(space_id)
        channel_id = int(ticket["channel_id"])
        channel = await live.channel(space_id, channel_id)
        if channel is None:
            return "I cannot see that ticket channel."
        name = channel["name"]
        if not name.startswith("closed-"):
            name = ("closed-" + name)[:32]
        group = await category(space_id, settings["closed_category"])
        change: dict[str, Any] = {"name": name}
        if group:  # an empty closed category means "leave it where it is"
            change["category"] = group
        try:
            await bot.rest.update_channel(channel_id, **change)
        except YapError as exc:
            bot.log.warning("could not move the ticket: %s", exc.message)
        await overwrite(space_id, channel_id, "member", ticket["user_id"], deny=SEND_MESSAGES)
        if settings["staff_role"]:
            staff_role = await live.role(space_id, settings["staff_role"])
            if staff_role is not None:
                await overwrite(
                    space_id,
                    channel_id,
                    "role",
                    staff_role["id"],
                    allow=VIEW_CHANNEL | SEND_MESSAGES,
                )
        store.close_ticket(channel_id)
        live.forget_channel(channel_id)
        await logs.audit(
            app,
            space_id,
            f"**Ticket closed** — {logs.channel_label(channel_id)} (`{ticket['username']}`)",
        )
        return f"Closed {logs.channel_label(channel_id)}."

    @bot.event("reaction_update")
    async def panel(event: Any) -> None:
        if not event.added or event.emoji != PANEL:
            return
        space_id = await bot.space_of(event.channel_id)
        if not space_id:
            return
        if store.settings(space_id)["ticket_panel"] != str(int(event.message_id)):
            return
        member = await live.member(space_id, event.user_id)
        if member is None:
            return
        key = (space_id, int(event.user_id))
        now = time.monotonic()
        if now - OPENING.get(key, 0.0) < OPEN_COOLDOWN:
            return
        OPENING[key] = now
        ticket, _created = await open_ticket(space_id, member)
        if ticket is None:
            return
        if _created:
            return
        try:
            await bot.rest.send_message(
                ticket["channel_id"],
                f"You already have an open ticket: {logs.channel_label(ticket['channel_id'])}.",
            )
        except YapError:
            pass

    @bot.event("channel_delete")
    async def forget(event: Any) -> None:
        store.forget_ticket(event.channel_id)

    @command(
        app,
        "Tickets",
        "ticket [panel|close|delete]",
        "Open a ticket; staff run the panel, close or delete one.",
        slash="Open a support ticket",
    )
    async def ticket_command(ctx: Any, action: str = "", *rest: str) -> None:
        del rest
        action = action.lower()
        if not action:
            member = await live.member(ctx.space_id, ctx.author_id)
            if member is None:
                return await ctx.reply("I cannot see your membership here.")
            ticket, created = await open_ticket(ctx.space_id, member)
            if ticket is None:
                return await ctx.reply("Could not open a ticket.")
            if created:
                return  # the greeting in the new channel is the answer
            return await ctx.reply(
                f"You already have a ticket: {logs.channel_label(ticket['channel_id'])}."
            )

        if action == "panel":
            if not await allowed(live, ctx, MANAGE_CHANNELS):
                return
            try:
                message = await bot.rest.send_message(
                    ctx.channel_id,
                    f"**Support tickets**\nReact with {PANEL} to open a private ticket. "
                    f"Staff close it with `{bot.prefix}ticket close`.",
                )
                await bot.rest.add_reaction(message["id"], PANEL)
            except YapError as exc:
                return await ctx.reply(f"Could not post the panel: {exc.message}")
            store.update(ctx.space_id, ticket_panel=str(int(message["id"])))
            return await logs.audit(
                app,
                ctx.space_id,
                f"**Ticket panel** posted in {logs.channel_label(ctx.channel_id)} by **{ctx.author}**",
            )

        ticket = store.ticket(ctx.channel_id)
        if ticket is None:
            return await ctx.reply("This is not a ticket channel.")

        if action == "close":
            if int(ticket["user_id"]) != int(ctx.author_id) and not await is_staff(
                ctx.space_id, ctx.author_id
            ):
                return await ctx.reply("Only the opener or staff can close this ticket.")
            if ticket["state"] != "open":
                return await ctx.reply("This ticket is already closed.")
            await ctx.reply(await close_ticket(ctx.space_id, ticket))
            return

        if action == "delete":
            if not await is_staff(ctx.space_id, ctx.author_id):
                return await ctx.reply("Only staff can delete a ticket.")
            store.forget_ticket(ctx.channel_id)
            await logs.audit(
                app,
                ctx.space_id,
                f"**Ticket deleted** {logs.channel_label(ctx.channel_id)} "
                f"(`{ticket['username']}`) by **{ctx.author}**",
            )
            try:
                await bot.rest.delete_channel(ctx.channel_id)
            except YapError as exc:
                return await ctx.reply(f"Could not delete the ticket: {exc.message}")
            return

        await ctx.reply(f"Usage: `{bot.prefix}ticket [panel|close|delete]`.")
