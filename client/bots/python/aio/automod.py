"""Automatic moderation: filtered words, invite links, mention floods and spam.

Everything here deletes through REST and logs; the bot never stores the message it
removed. It can only act in plaintext spaces: `yap1:` bodies never reach handlers.
"""

from __future__ import annotations

import re
import time
from collections import defaultdict, deque
from typing import Any

from yapbot import YapError

from . import logs
from .help import command
from .moderation import mute_member
from .permissions import MANAGE_MESSAGES, allowed

INVITE = re.compile(r"(?:yap://invite/|/invite/)[A-Za-z0-9-]{3,32}", re.I)
MENTION = re.compile(r"(?:^|\s)@[^\s@]{1,32}")

SPAM_MESSAGES = 8
SPAM_WINDOW = 5.0
SPAM_MUTE_SECONDS = 600
MENTION_LIMIT = 6
NOTICE_COOLDOWN = 15.0

BUCKETS: dict[tuple[int, int], deque[float]] = defaultdict(deque)
NOTICES: dict[tuple[int, int], float] = {}

TOGGLES = {
    "invites": "automod_invites",
    "mentions": "automod_mentions",
    "spam": "automod_spam",
}


def setup(app: Any) -> None:
    bot, store = app.bot, app.store

    async def notice(channel_id: int, user_id: int, text: str) -> None:
        """One short public answer per pair, so a flood is not answered with a flood."""
        key = (int(channel_id), int(user_id))
        now = time.monotonic()
        if now - NOTICES.get(key, 0.0) < NOTICE_COOLDOWN:
            return
        NOTICES[key] = now
        try:
            await bot.rest.send_message(channel_id, text)
        except YapError:
            pass

    @bot.event("message")
    async def scan(message: Any) -> None:
        if app.blocked(message.id):
            return
        content = message.content
        if not content:
            return
        channel_id = int(message.channel_id)
        space_id = await bot.space_of(channel_id)
        if not space_id:
            return
        settings = store.settings(space_id)
        if not settings["automod"]:
            return

        lowered = content.lower()
        hit = ""
        for word in store.filters(space_id):
            if re.search(rf"\b{re.escape(word)}\b", lowered):
                hit = f"the filtered word `{word}`"
                break
        if not hit and settings["automod_invites"] and INVITE.search(content):
            hit = "an invite link"
        if (
            not hit
            and settings["automod_mentions"]
            and len(MENTION.findall(content)) >= MENTION_LIMIT
        ):
            hit = "too many mentions"
        if not hit and settings["automod_spam"]:
            key = (space_id, int(message.author_id))
            recent = BUCKETS[key]
            now = time.monotonic()
            recent.append(now)
            while recent and now - recent[0] > SPAM_WINDOW:
                recent.popleft()
            if len(recent) >= SPAM_MESSAGES:
                recent.clear()
                hit = "spamming"
        if not hit:
            return

        try:
            await bot.rest.delete_message(message.id)
        except YapError as exc:
            bot.log.warning("automod could not delete a message: %s", exc.message)
            return
        app.block(message.id)
        author = message.author_display_name or message.author_name
        where = logs.channel_label(channel_id)
        await logs.audit(
            app,
            space_id,
            f"**Automod** removed a message by **{author}** in {where} — {hit}",
        )
        if hit == "spamming":
            await mute_member(
                app, space_id, int(message.author_id), SPAM_MUTE_SECONDS, "Automod: spamming"
            )
        await notice(channel_id, message.author_id, f"{author}, {hit} is not allowed here.")

    @command(
        app,
        "Automod",
        "automod [feature] [on|off]",
        "Show or change automatic moderation, or one of its filters.",
        slash="Show or change automod",
    )
    async def automod_command(ctx: Any, feature: str = "", value: str = "") -> None:
        if not await allowed(app.live, ctx, MANAGE_MESSAGES):
            return
        feature, value = feature.lower(), value.lower()
        settings = store.settings(ctx.space_id)
        if not feature:
            state = "on" if settings["automod"] else "off"
            lines = [
                f"**Automod: {state}**",
                "invites: " + ("on" if settings["automod_invites"] else "off")
                + ", mentions: " + ("on" if settings["automod_mentions"] else "off")
                + ", spam: " + ("on" if settings["automod_spam"] else "off"),
                f"filtered words: {len(store.filters(ctx.space_id))} "
                f"(`{bot.prefix}filter list`)",
            ]
            return await ctx.reply("\n".join(lines))
        if feature in ("on", "off"):
            store.update(ctx.space_id, automod=feature == "on")
            return await ctx.reply(f"Automod is {feature}.")
        if feature in TOGGLES and value in ("on", "off"):
            store.update(ctx.space_id, **{TOGGLES[feature]: value == "on"})
            return await ctx.reply(f"Automod {feature}: {value}.")
        await ctx.reply(
            f"Usage: `{bot.prefix}automod [on|off]`, "
            f"`{bot.prefix}automod invites|mentions|spam on|off`."
        )

    @command(
        app,
        "Automod",
        "filter [add|remove|list] [word]",
        "Words automod deletes; whole words only, at most 100.",
    )
    async def filter_command(ctx: Any, action: str = "list", *words: str) -> None:
        if not await allowed(app.live, ctx, MANAGE_MESSAGES):
            return
        action = action.lower()
        if action in ("add", "remove", "del", "delete"):
            word = " ".join(words).strip().lower()
            if not word:
                return await ctx.reply(f"Which word? `{bot.prefix}filter add <word>`.")
            if len(word) > 32:
                return await ctx.reply("A filter word is at most 32 characters.")
            if action == "add":
                if len(store.filters(ctx.space_id)) >= 100:
                    return await ctx.reply("100 filtered words is the limit.")
                store.add_filter(ctx.space_id, word)
                return await ctx.reply(f"Filtered word `{word}` added.")
            if store.delete_filter(ctx.space_id, word):
                return await ctx.reply(f"Filtered word `{word}` removed.")
            return await ctx.reply(f"`{word}` was not filtered.")
        if action in ("list", "show"):
            found = store.filters(ctx.space_id)
            if not found:
                return await ctx.reply("No filtered words.")
            return await ctx.reply(
                f"**Filtered words** ({len(found)})\n" + ", ".join(f"`{w}`" for w in found)
            )
        await ctx.reply(f"Usage: `{bot.prefix}filter add|remove|list [word]`.")
