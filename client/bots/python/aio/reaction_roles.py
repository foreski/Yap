"""Reaction roles: one emoji on one message gives or takes one role.

`ReactionUpdate` carries the same `message_id` and `emoji` any client toggled, plus
`added`, so a binding can be resolved without reading the message back.
"""

from __future__ import annotations

from typing import Any

from yapbot import YapError

from . import logs
from .help import command
from .permissions import MANAGE_ROLES, allowed
from .util import chunk


def setup(app: Any) -> None:
    bot, store, live = app.bot, app.store, app.live

    @bot.event("reaction_update")
    async def toggle(event: Any) -> None:
        space_id = await bot.space_of(event.channel_id)
        if not space_id:
            return
        binding = store.binding(space_id, event.message_id, event.emoji)
        if binding is None:
            return
        member = await live.member(space_id, event.user_id)
        if member is None:
            return
        role_id = int(binding["role_id"])
        roles = {int(other) for other in member.get("role_ids", [])}
        if event.added:
            roles.add(role_id)
        else:
            roles.discard(role_id)
        try:
            await bot.rest.set_member_roles(space_id, event.user_id, sorted(roles))
        except YapError as exc:
            bot.log.warning("could not change a reaction role: %s", exc.message)
            return
        live.forget_members(space_id)
        role = await live.role(space_id, role_id)
        what = f"**{role['name']}**" if role else f"role `{role_id}`"
        await logs.audit(
            app,
            space_id,
            f"**Reaction role** {event.user_id} {'got' if event.added else 'lost'} {what}",
        )

    @command(
        app,
        "Roles",
        "reactionrole add <message_id> <emoji> <role>",
        "Bind an emoji on a message to a role.",
        aliases=("rr",),
        slash="Bind an emoji to a role",
    )
    async def add_command(ctx: Any, message_id: str = "", emoji: str = "", *role: str) -> None:
        if not await allowed(live, ctx, MANAGE_ROLES):
            return
        try:
            message = int(message_id)
        except ValueError:
            return await ctx.reply(
                f"Usage: `{bot.prefix}reactionrole add <message_id> <emoji> <role>`."
            )
        name = " ".join(role).strip()
        if not emoji or not name:
            return await ctx.reply(
                f"Usage: `{bot.prefix}reactionrole add <message_id> <emoji> <role>`."
            )
        found = await live.role(ctx.space_id, name)
        if found is None:
            return await ctx.reply(f"There is no role named `{name}`.")
        store.bind_role(ctx.space_id, message, emoji, found["id"])
        try:
            await bot.rest.add_reaction(message, emoji)  # seed the picker on that message
        except YapError as exc:
            bot.log.warning("could not add the reaction: %s", exc.message)
        await ctx.reply(
            f"Reacting with {emoji} on that message now gives **{found['name']}**."
        )
        await logs.audit(
            app,
            ctx.space_id,
            f"**Reaction role added** {emoji} → **{found['name']}** by **{ctx.author}**",
        )

    @command(
        app,
        "Roles",
        "reactionrole remove <message_id> <emoji>",
        "Remove one emoji binding.",
        slash="Remove an emoji binding",
    )
    async def remove_command(ctx: Any, message_id: str = "", emoji: str = "") -> None:
        if not await allowed(live, ctx, MANAGE_ROLES):
            return
        try:
            message = int(message_id)
        except ValueError:
            return await ctx.reply(
                f"Usage: `{bot.prefix}reactionrole remove <message_id> <emoji>`."
            )
        if store.unbind_role(ctx.space_id, message, emoji):
            return await ctx.reply(f"Removed {emoji} from that message.")
        await ctx.reply("That message has no binding for that emoji.")

    @command(
        app,
        "Roles",
        "reactionrole list",
        "List this space's emoji bindings.",
        slash="List reaction-role bindings",
    )
    async def list_command(ctx: Any) -> None:
        if not await allowed(live, ctx, MANAGE_ROLES):
            return
        found = store.bindings(ctx.space_id)
        if not found:
            return await ctx.reply("No reaction roles yet.")
        lines = [f"**Reaction roles** ({len(found)})"]
        for binding in found:
            role = await live.role(ctx.space_id, binding["role_id"])
            name = role["name"] if role else "deleted role"
            lines.append(f"{binding['emoji']} on `{binding['message_id']}` — **{name}**")
        for part in chunk("\n".join(lines)):
            await ctx.reply(part)
