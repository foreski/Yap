"""Audit logging, and the recent-message cache a delete log and `!snipe` need.

`MessageDelete` carries no author and no content, so the only way to say who said
what is a copy kept while the message was live. That copy is bounded, in memory and
never written to disk; sealed spaces leave no copy at all because the library drops
`yap1:` envelopes before handlers run.
"""

from __future__ import annotations

from collections import defaultdict, deque
from typing import Any

from yapbot import YapError

from .util import chunk, short

RECENT: deque[dict[str, Any]] = deque(maxlen=500)
DELETED: dict[int, deque[dict[str, Any]]] = defaultdict(lambda: deque(maxlen=25))
CHANNELS: dict[int, str] = {}
SPACES: dict[int, str] = {}


def remember(message: Any) -> None:
    RECENT.append(
        {
            "id": int(message.id),
            "channel_id": int(message.channel_id),
            "author_id": int(message.author_id),
            "author": message.author_display_name or message.author_name,
            "content": message.content,
            "at": int(message.created_at_ms),
        }
    )


def recall(message_id: int) -> dict[str, Any] | None:
    for row in RECENT:
        if row["id"] == message_id:
            return row
    return None


def forget(message_id: int) -> None:
    for row in list(RECENT):
        if row["id"] == message_id:
            RECENT.remove(row)
            return


def last_deleted(channel_id: int) -> dict[str, Any] | None:
    found = DELETED.get(int(channel_id))
    return found[-1] if found else None


def channel_label(channel_id: int | str) -> str:
    return f"#{CHANNELS.get(int(channel_id), channel_id)}"


async def audit(app: Any, space_id: int | str, text: str) -> None:
    """Write one line to the space's log channel; no log channel means nothing to do."""
    settings = app.store.settings(space_id)
    name = settings["log_channel"]
    if not name:
        return
    channel = await app.live.named_channel(space_id, name)
    if channel is None:
        app.bot.log.warning("log channel %r is gone", name)
        return
    for part in chunk(text):
        try:
            await app.bot.rest.send_message(channel["id"], part)
        except YapError as exc:
            app.bot.log.warning("could not write the log: %s", exc.message)
            return


def setup(app: Any) -> None:
    bot = app.bot

    @bot.event("ready")
    async def learn(ready: Any) -> None:
        del ready
        CHANNELS.clear()
        SPACES.clear()
        for space in bot.spaces:
            SPACES[int(space.id)] = space.name
            for channel in space.channels:
                CHANNELS[int(channel.id)] = channel.name

    @bot.event("message")
    async def cache(message: Any) -> None:
        remember(message)

    @bot.event("message_update")
    async def edited(update: Any) -> None:
        message = update.message
        before = recall(int(message.id))
        forget(int(message.id))  # replace the old copy, so the cache keeps one per id
        remember(message)
        space_id = await bot.space_of(message.channel_id)
        if not space_id:
            return
        where = channel_label(message.channel_id)
        if before is None:
            text = f"**Message edited** in {where} — **{message.author_name}**: {short(message.content)}"
        else:
            text = (
                f"**Message edited** in {where} — **{before['author']}**: "
                f"{short(before['content'])} → {short(message.content)}"
            )
        await audit(app, space_id, text)

    @bot.event("message_delete")
    async def deleted(event: Any) -> None:
        message_id = int(event.message_id)
        channel_id = int(event.channel_id)
        old = recall(message_id)
        forget(message_id)
        if old is not None:
            DELETED[channel_id].append(old)
        space_id = await bot.space_of(channel_id)
        if not space_id:
            return
        where = channel_label(channel_id)
        if old is None:
            text = f"**Message deleted** in {where}"
        else:
            text = (
                f"**Message deleted** in {where} — "
                f"**{old['author']}**: {short(old['content'])}"
            )
        await audit(app, space_id, text)

    @bot.event("member_join")
    async def joined(event: Any) -> None:
        space_id = int(event.space_id)
        member = event.member
        app.live.forget_members(space_id)
        who = member.display_name or member.username
        await audit(app, space_id, f"**Member joined** — **{who}** (`{member.username}`)")

    @bot.event("channel_create")
    async def created(event: Any) -> None:
        channel = event.channel
        space_id = int(channel.space_id)
        CHANNELS[int(channel.id)] = channel.name
        app.live.forget_channel(channel.id)
        await audit(app, space_id, f"**Channel created** — #{channel.name}")

    @bot.event("channel_update")
    async def renamed(event: Any) -> None:
        channel_id = int(event.channel_id)
        space_id = int(event.space_id)
        before = CHANNELS.get(channel_id)
        CHANNELS[channel_id] = event.name
        app.live.forget_channel(channel_id)
        if before == event.name:
            return
        if before:
            text = f"**Channel renamed** — #{before} → #{event.name}"
        else:
            text = f"**Channel updated** — #{event.name}"
        await audit(app, space_id, text)

    @bot.event("channel_delete")
    async def dropped(event: Any) -> None:
        channel_id = int(event.channel_id)
        space_id = int(event.space_id)
        where = channel_label(channel_id)
        CHANNELS.pop(channel_id, None)
        DELETED.pop(channel_id, None)
        app.live.forget_channel(channel_id)
        await audit(app, space_id, f"**Channel deleted** — {where}")

    @bot.event("space_update")
    async def profile(event: Any) -> None:
        space_id = int(event.space_id)
        before = SPACES.get(space_id)
        SPACES[space_id] = event.name
        app.live.forget_space(space_id)
        if before and before != event.name:
            await audit(app, space_id, f"**Space renamed** — {before} → {event.name}")

    @bot.event("space_delete")
    async def gone(event: Any) -> None:
        space_id = int(event.space_id)
        name = SPACES.pop(space_id, str(space_id))
        app.live.forget_space(space_id)
        bot.log.info("removed from %r", name)
