"""Per-space configuration: log and welcome channels, roles, ticket categories.

Every `set*` command takes a name, not an id, because Yap has no mentions: a channel
is `#logs` and a role is `Staff`, resolved against the live space. Changing a
setting needs `MANAGE_SPACE`; creating a ticket category needs `MANAGE_CHANNELS`.
"""

from __future__ import annotations

from typing import Any

from yapbot import YapError

from . import logs
from .help import command
from .permissions import MANAGE_CHANNELS, MANAGE_SPACE, allowed
from .store import DEFAULTS
from .util import chunk


def setup(app: Any) -> None:
    bot, store, live = app.bot, app.store, app.live

    def name_of(args: tuple[str, ...]) -> str:
        return " ".join(args).strip()

    @command(
        app,
        "Settings",
        "settings",
        "Show this space's configuration.",
        slash="Show this space's settings",
    )
    async def show(ctx: Any) -> None:
        if not await allowed(live, ctx, MANAGE_SPACE):
            return
        settings = store.settings(ctx.space_id)
        on = lambda value: "on" if value else "off"  # noqa: E731 - short and local
        lines = [
            "**AIO settings**",
            f"log channel: {settings['log_channel'] or 'not set'}",
            f"welcome: {settings['welcome_channel'] or 'not set'}"
            + (f" — {settings['welcome_text']}" if settings["welcome_channel"] else ""),
            f"autorole: {settings['autorole'] or 'not set'}",
            f"staff role: {settings['staff_role'] or 'not set'}",
            f"mute role: {settings['mute_role']}",
            f"tickets: {settings['ticket_category']} / {settings['closed_category']}"
            + (" (panel posted)" if settings["ticket_panel"] else ""),
            f"warn limit: {settings['warn_limit']}",
            f"levels: {on(settings['levels'])}",
            f"automod: {on(settings['automod'])}"
            f" (invites {on(settings['automod_invites'])},"
            f" mentions {on(settings['automod_mentions'])},"
            f" spam {on(settings['automod_spam'])})",
        ]
        for part in chunk("\n".join(lines)):
            await ctx.reply(part)

    @command(
        app,
        "Settings",
        "setlogs <#channel|off>",
        "Send audit lines to this channel.",
    )
    async def setlogs(ctx: Any, channel: str = "") -> None:
        if not await allowed(live, ctx, MANAGE_SPACE):
            return
        if channel.lower() == "off":
            store.update(ctx.space_id, log_channel="")
            return await ctx.reply("Logging is off.")
        found = await live.named_channel(ctx.space_id, channel)
        if found is None:
            return await ctx.reply(f"There is no channel named `{channel}`.")
        store.update(ctx.space_id, log_channel=found["name"])
        await ctx.reply(f"Audit lines go to #{found['name']}.")
        await logs.audit(
            app, ctx.space_id, f"**Log channel** set to #{found['name']} by **{ctx.author}**"
        )

    @command(
        app,
        "Settings",
        "setwelcome <#channel|off> [text]",
        "Welcome people here; `{user}`, `{space}` and `{count}` are filled in.",
    )
    async def setwelcome(ctx: Any, channel: str = "", *text: str) -> None:
        if not await allowed(live, ctx, MANAGE_SPACE):
            return
        if channel.lower() == "off":
            store.update(ctx.space_id, welcome_channel="")
            return await ctx.reply("Welcomes are off.")
        found = await live.named_channel(ctx.space_id, channel)
        if found is None:
            return await ctx.reply(f"There is no channel named `{channel}`.")
        message = name_of(text) or DEFAULTS["welcome_text"]
        if len(message) > 2000:
            return await ctx.reply("Keep the welcome under 2,000 characters.")
        store.update(ctx.space_id, welcome_channel=found["name"], welcome_text=message)
        await ctx.reply(f"Welcoming people in #{found['name']}: {message}")

    @command(
        app,
        "Settings",
        "setautorole <role|off>",
        "Give this role to everyone who joins.",
    )
    async def setautorole(ctx: Any, role: str = "", *rest: str) -> None:
        if not await allowed(live, ctx, MANAGE_SPACE):
            return
        name = name_of((role, *rest))
        if name.lower() == "off":
            store.update(ctx.space_id, autorole="")
            return await ctx.reply("Auto-role is off.")
        found = await live.role(ctx.space_id, name)
        if found is None:
            return await ctx.reply(f"There is no role named `{name}`.")
        store.update(ctx.space_id, autorole=found["name"])
        await ctx.reply(f"New members get **{found['name']}**.")

    @command(
        app,
        "Settings",
        "setstaff <role|off>",
        "The role tickets and staff commands trust.",
    )
    async def setstaff(ctx: Any, role: str = "", *rest: str) -> None:
        if not await allowed(live, ctx, MANAGE_SPACE):
            return
        name = name_of((role, *rest))
        if name.lower() == "off":
            store.update(ctx.space_id, staff_role="")
            return await ctx.reply("Staff role cleared; ticket staff now need Manage Channels.")
        found = await live.role(ctx.space_id, name)
        if found is None:
            return await ctx.reply(f"There is no role named `{name}`.")
        store.update(ctx.space_id, staff_role=found["name"])
        await ctx.reply(f"**{found['name']}** is the staff role for tickets.")

    @command(
        app,
        "Settings",
        "setmute <role|off>",
        "The role a mute hands out; `Muted` by default.",
    )
    async def setmute(ctx: Any, role: str = "", *rest: str) -> None:
        if not await allowed(live, ctx, MANAGE_SPACE):
            return
        name = name_of((role, *rest))
        if name.lower() == "off":
            store.update(ctx.space_id, mute_role="Muted")
            return await ctx.reply("The mute role is back to `Muted`.")
        if not name:
            return await ctx.reply(f"Which role? `{bot.prefix}setmute Muted`.")
        store.update(ctx.space_id, mute_role=name)
        await ctx.reply(f"A mute now hands out **{name}** (created when missing).")

    @command(
        app,
        "Settings",
        "settickets <category>",
        "Where opened tickets go; the category is created when missing.",
    )
    async def settickets(ctx: Any, *category: str) -> None:
        if not await allowed(live, ctx, MANAGE_CHANNELS):
            return
        name = name_of(category)
        if not name:
            return await ctx.reply(
                f"Which category? `{bot.prefix}settickets Tickets`, or `off`."
            )
        if name.lower() == "off":
            store.update(ctx.space_id, ticket_category="")
            return await ctx.reply("Tickets open at the top of the sidebar.")
        space = await live.space(ctx.space_id)
        if not (space and name in space.get("categories", [])):
            try:
                await bot.rest.create_category(ctx.space_id, name)
            except YapError as exc:
                return await ctx.reply(f"Could not add the category: {exc.message}")
            live.forget_spaces()
        store.update(ctx.space_id, ticket_category=name)
        await ctx.reply(f"Tickets open under **{name}**.")

    @command(
        app,
        "Settings",
        "setclosed <category>",
        "Where closed tickets go; the category is created when missing.",
    )
    async def setclosed(ctx: Any, *category: str) -> None:
        if not await allowed(live, ctx, MANAGE_CHANNELS):
            return
        name = name_of(category)
        if not name:
            return await ctx.reply(
                f"Which category? `{bot.prefix}setclosed Closed Tickets`, or `off`."
            )
        if name.lower() == "off":
            store.update(ctx.space_id, closed_category="")
            return await ctx.reply("Closed tickets stay where they are.")
        space = await live.space(ctx.space_id)
        if not (space and name in space.get("categories", [])):
            try:
                await bot.rest.create_category(ctx.space_id, name)
            except YapError as exc:
                return await ctx.reply(f"Could not add the category: {exc.message}")
            live.forget_spaces()
        store.update(ctx.space_id, closed_category=name)
        await ctx.reply(f"Closed tickets move to **{name}**.")

    @command(
        app,
        "Settings",
        "setwarnlimit <1-10>",
        "How many warnings mute automatically; 3 by default.",
    )
    async def setwarnlimit(ctx: Any, limit: str = "") -> None:
        if not await allowed(live, ctx, MANAGE_SPACE):
            return
        try:
            number = int(limit)
        except ValueError:
            return await ctx.reply(f"Give a number: `{bot.prefix}setwarnlimit 3`.")
        if not 1 <= number <= 10:
            return await ctx.reply("Between 1 and 10 warnings.")
        store.update(ctx.space_id, warn_limit=number)
        await ctx.reply(f"The warn limit is {number}; reaching it mutes for an hour.")
