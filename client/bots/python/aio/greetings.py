"""Welcome messages and auto-roles on `MemberJoin`.

`MemberJoin` is the only join event Yap sends: it fires when someone accepts an
invite or a bot is installed, never for a DM and never for a re-join that changes
nothing. So a welcome is an event handler, not a poll.
"""

from __future__ import annotations

from typing import Any

from yapbot import YapError

from .store import DEFAULTS


def setup(app: Any) -> None:
    bot, store, live = app.bot, app.store, app.live

    @bot.event("member_join")
    async def greet(event: Any) -> None:
        space_id = int(event.space_id)
        member = event.member
        live.forget_members(space_id)
        settings = store.settings(space_id)

        if settings["autorole"] and not member.bot:
            role = await live.role(space_id, settings["autorole"])
            if role is not None:
                current = await live.member(space_id, member.id)
                roles = {int(role_id) for role_id in (current or {}).get("role_ids", [])}
                roles.add(int(role["id"]))
                try:
                    await bot.rest.set_member_roles(space_id, member.id, sorted(roles))
                except YapError as exc:
                    bot.log.warning("autorole failed: %s", exc.message)
                live.forget_members(space_id)

        name = settings["welcome_channel"]
        if not name:
            return
        channel = await live.named_channel(space_id, name)
        if channel is None:
            bot.log.warning("welcome channel %r is gone", name)
            return
        space = await live.space(space_id)
        members = await live.members(space_id, refresh=True)
        who = member.display_name or member.username
        text = settings["welcome_text"] or DEFAULTS["welcome_text"]
        text = (
            text.replace("{user}", who)
            .replace("{space}", space["name"] if space else name)
            .replace("{count}", str(len(members)))
        )
        try:
            await bot.rest.send_message(channel["id"], text)
        except YapError as exc:
            bot.log.warning("could not welcome %s: %s", member.username, exc.message)
