"""XP and ranks: a small leveling system, off by default.

Yap has no levels, so the bot counts them in `aio.db`. A message earns 15-25 XP at
most once a minute per member, so a lively conversation is not a grind, and commands
earn nothing. `!levels on` opts a space in.
"""

from __future__ import annotations

import math
import random
import time
from typing import Any

from yapbot import YapError

from .help import command
from .permissions import MANAGE_SPACE, allowed
from .util import chunk

GAIN_EVERY = 60
GAIN = (15, 25)


def level_for(xp: int) -> int:
    """100 XP is level 1, 400 is level 2, 900 is level 3."""
    return int(math.sqrt(max(0, int(xp)) / 100))


def xp_for(level: int) -> int:
    return 100 * level * level


def setup(app: Any) -> None:
    bot, store, live = app.bot, app.store, app.live

    @bot.event("message")
    async def award(message: Any) -> None:
        if app.blocked(message.id):
            return
        content = message.content
        if not content or content.startswith(bot.prefix) or content.startswith("/"):
            return
        space_id = await bot.space_of(message.channel_id)
        if not space_id:
            return
        if not store.settings(space_id)["levels"]:
            return
        now = int(time.time())
        before = store.level_row(space_id, message.author_id)
        if before is not None and now - int(before["last_at"]) < GAIN_EVERY:
            return
        old_level = level_for(int(before["xp"])) if before else 0
        updated = store.add_level_xp(
            space_id, message.author_id, random.randint(*GAIN), now
        )
        new_level = level_for(int(updated["xp"]))
        if new_level <= old_level:
            return
        who = message.author_display_name or message.author_name
        try:
            await bot.rest.send_message(
                message.channel_id, f"**{who}** reached level {new_level}!"
            )
        except YapError as exc:
            bot.log.warning("could not announce a level: %s", exc.message)

    @command(
        app,
        "Levels",
        "rank [user]",
        "Show someone's level, XP and place in the space.",
        slash="Show a member's level",
    )
    async def rank_command(ctx: Any, who: str = "") -> None:
        member = await live.member(ctx.space_id, who or ctx.author_id)
        if member is None:
            return await ctx.reply(f"`{who}` is not in this space.")
        row = store.level_row(ctx.space_id, member["id"])
        if row is None:
            return await ctx.reply(
                f"**{member.get('display_name') or member['username']}** has no XP yet."
            )
        xp = int(row["xp"])
        level = level_for(xp)
        place = store.level_rank(ctx.space_id, member["id"])
        need = xp_for(level + 1) - xp
        await ctx.reply(
            f"**{member.get('display_name') or member['username']}** — level {level}, "
            f"{xp} XP, #{place} in the space, {need} XP to level {level + 1}."
        )

    @command(app, "Levels", "top", "The space's ten busiest members by XP.")
    async def top_command(ctx: Any) -> None:
        rows = store.level_rows(ctx.space_id, 10)
        if not rows:
            return await ctx.reply("Nobody has XP yet.")
        names = {
            str(member["id"]): member.get("display_name") or member["username"]
            for member in await live.members(ctx.space_id)
        }
        lines = ["**Top members**"]
        for place, row in enumerate(rows, start=1):
            who = names.get(str(row["user_id"]), str(row["user_id"]))
            lines.append(f"{place}. **{who}** — level {level_for(int(row['xp']))}, {row['xp']} XP")
        for part in chunk("\n".join(lines)):
            await ctx.reply(part)

    @command(
        app,
        "Levels",
        "levels [on|off]",
        "Turn XP counting on or off; off by default.",
    )
    async def levels_command(ctx: Any, value: str = "") -> None:
        if not await allowed(live, ctx, MANAGE_SPACE):
            return
        value = value.lower()
        settings = store.settings(ctx.space_id)
        if value not in ("on", "off"):
            state = "on" if settings["levels"] else "off"
            return await ctx.reply(
                f"Levels are {state}. `{bot.prefix}levels on` or "
                f"`{bot.prefix}levels off`."
            )
        store.update(ctx.space_id, levels=value == "on")
        await ctx.reply(f"Levels are {value}.")
