"""Tags and autoresponders: text the bot remembers for one space.

Yap has no custom-command model, so tags live in `aio.db`. A tag is asked for; an
autoresponder answers on its own. Neither fires in a sealed space, because the
library drops `yap1:` bodies before handlers run.
"""

from __future__ import annotations

from typing import Any

from yapbot import YapError

from .help import command
from .permissions import MANAGE_MESSAGES, allowed
from .util import chunk

TAG_NAME = 32
TAG_TEXT = 2000
MAX_TAGS = 100


def setup(app: Any) -> None:
    bot, store = app.bot, app.store

    @bot.event("message")
    async def answer(message: Any) -> None:
        if app.blocked(message.id):
            return
        content = message.content
        if not content or content.startswith(bot.prefix) or content.startswith("/"):
            return
        space_id = await bot.space_of(message.channel_id)
        if not space_id:
            return
        lowered = content.lower()
        for entry in store.autoresponders(space_id):
            if entry["trigger"] in lowered:
                try:
                    await bot.rest.send_message(message.channel_id, entry["response"])
                except YapError as exc:
                    bot.log.warning("autoresponder failed: %s", exc.message)
                return

    @command(
        app,
        "Tags",
        "tag [name]",
        "Show a saved tag, or `add` / `remove` / `list`.",
        slash="Show a saved tag",
    )
    async def tag_command(ctx: Any, action: str = "", *rest: str) -> None:
        action = action.lower()
        if not action or action in ("list", "all"):
            found = store.tags(ctx.space_id)
            if not found:
                return await ctx.reply(f"No tags yet. `{bot.prefix}tag add <name> <text>`.")
            lines = [f"**Tags** ({len(found)})"]
            for tag in found:
                lines.append(f"`{tag['name']}` — {tag['uses']} use(s)")
            for part in chunk("\n".join(lines)):
                await ctx.reply(part)
            return

        if action == "add":
            if not await allowed(app.live, ctx, MANAGE_MESSAGES):
                return
            if len(rest) < 2:
                return await ctx.reply(f"Usage: `{bot.prefix}tag add <name> <text>`.")
            name = rest[0].lower()
            response = " ".join(rest[1:]).strip()
            if len(name) > TAG_NAME:
                return await ctx.reply(f"A tag name is at most {TAG_NAME} characters.")
            if len(response) > TAG_TEXT:
                return await ctx.reply(f"A tag is at most {TAG_TEXT} characters.")
            if len(store.tags(ctx.space_id)) >= MAX_TAGS:
                return await ctx.reply(f"{MAX_TAGS} tags is the limit.")
            store.set_tag(ctx.space_id, name, response, ctx.author_id)
            return await ctx.reply(f"Saved `{name}`.")

        if action in ("remove", "delete", "del"):
            if not await allowed(app.live, ctx, MANAGE_MESSAGES):
                return
            if not rest:
                return await ctx.reply(f"Which tag? `{bot.prefix}tag remove <name>`.")
            if store.delete_tag(ctx.space_id, rest[0]):
                return await ctx.reply(f"Removed `{rest[0].lower()}`.")
            return await ctx.reply(f"There is no tag named `{rest[0].lower()}`.")

        tag = store.tag(ctx.space_id, action)
        if tag is None:
            return await ctx.reply(f"There is no tag named `{action}`.")
        store.use_tag(ctx.space_id, action)
        await ctx.reply(tag["response"])

    @command(
        app,
        "Tags",
        "autoresponder [add|remove|list]",
        "Answer messages that contain a trigger; triggers are whole substrings.",
    )
    async def autoresponder_command(ctx: Any, action: str = "", *rest: str) -> None:
        if not await allowed(app.live, ctx, MANAGE_MESSAGES):
            return
        action = action.lower()
        if not action or action in ("list", "all"):
            found = store.autoresponders(ctx.space_id)
            if not found:
                return await ctx.reply(
                    f"None yet. `{bot.prefix}autoresponder add <trigger> <answer>`."
                )
            lines = [f"**Autoresponders** ({len(found)})"]
            for entry in found:
                lines.append(f"`{entry['trigger']}` → {entry['response'][:80]}")
            for part in chunk("\n".join(lines)):
                await ctx.reply(part)
            return

        if action == "add":
            if len(rest) < 2:
                return await ctx.reply(
                    f"Usage: `{bot.prefix}autoresponder add <trigger> <answer>`."
                )
            trigger = " ".join(rest[:1]).strip().lower()
            response = " ".join(rest[1:]).strip()
            if len(trigger) > 32:
                return await ctx.reply("A trigger is at most 32 characters.")
            if len(response) > TAG_TEXT:
                return await ctx.reply(f"An answer is at most {TAG_TEXT} characters.")
            if len(store.autoresponders(ctx.space_id)) >= MAX_TAGS:
                return await ctx.reply(f"{MAX_TAGS} autoresponders is the limit.")
            store.set_autoresponder(ctx.space_id, trigger, response)
            return await ctx.reply(f"When a message contains `{trigger}`, I answer.")

        if action in ("remove", "delete", "del"):
            if not rest:
                return await ctx.reply(
                    f"Which trigger? `{bot.prefix}autoresponder remove <trigger>`."
                )
            trigger = rest[0].lower()
            if store.delete_autoresponder(ctx.space_id, trigger):
                return await ctx.reply(f"Removed `{trigger}`.")
            return await ctx.reply(f"There is no trigger `{trigger}`.")

        await ctx.reply(
            f"Usage: `{bot.prefix}autoresponder [add|remove|list] <trigger> [answer]`."
        )
