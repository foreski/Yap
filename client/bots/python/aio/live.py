"""Live space data with a short cache.

The gateway's `Ready` snapshot is frozen at connect: a channel, role or member
added later is only in REST, and a cache without expiry would keep the bot blind to
renames. Each family is cached for `ttl` seconds, and the events that change one
drop it immediately.
"""

from __future__ import annotations

import time
from typing import Any

from yapbot import Bot

from .permissions import ALL


class Live:
    def __init__(self, bot: Bot, *, ttl: float = 30.0):
        self.bot = bot
        self.ttl = ttl
        self._spaces: list[dict[str, Any]] | None = None
        self._spaces_at = 0.0
        self._members: dict[int, tuple[float, list[dict[str, Any]]]] = {}
        self._roles: dict[int, tuple[float, list[dict[str, Any]]]] = {}

    def _rest(self):
        rest = self.bot.rest
        if rest is None:
            raise RuntimeError("the bot is not running yet")
        return rest

    # ---------- spaces and channels ----------

    async def spaces(self, *, refresh: bool = False) -> list[dict[str, Any]]:
        if (
            not refresh
            and self._spaces is not None
            and time.monotonic() - self._spaces_at < self.ttl
        ):
            return self._spaces
        self._spaces = await self._rest().spaces()
        self._spaces_at = time.monotonic()
        return self._spaces

    async def space(self, space_id: int | str) -> dict[str, Any] | None:
        for space in await self.spaces():
            if int(space["id"]) == int(space_id):
                return space
        return None

    async def channels(self, space_id: int | str) -> list[dict[str, Any]]:
        space = await self.space(space_id)
        return list(space.get("channels", [])) if space else []

    async def text_channels(self, space_id: int | str) -> list[dict[str, Any]]:
        return [
            channel
            for channel in await self.channels(space_id)
            if channel.get("kind", "text") == "text"
        ]

    async def channel(
        self, space_id: int | str, channel_id: int | str
    ) -> dict[str, Any] | None:
        for channel in await self.channels(space_id):
            if int(channel["id"]) == int(channel_id):
                return channel
        return None

    async def named_channel(
        self, space_id: int | str, name: str
    ) -> dict[str, Any] | None:
        """A channel by name, with or without `#`; a category label is not a channel."""
        wanted = str(name).strip().lstrip("#").lower()
        for channel in await self.channels(space_id):
            if channel["name"].lower() == wanted:
                return channel
        return None

    # ---------- members ----------

    async def members(
        self, space_id: int | str, *, refresh: bool = False
    ) -> list[dict[str, Any]]:
        key = int(space_id)
        hit = self._members.get(key)
        if not refresh and hit and time.monotonic() - hit[0] < self.ttl:
            return hit[1]
        members = await self._rest().members(key)
        self._members[key] = (time.monotonic(), members)
        return members

    async def member(self, space_id: int | str, who: Any) -> dict[str, Any] | None:
        """A member by id or username; a display name is not unique, so it is not matched."""
        token = str(who).strip()
        if token.startswith("<@"):
            token = token[2:].rstrip(">")
        if token.startswith("@"):
            token = token[1:]
        for member in await self.members(space_id):
            if str(member["id"]) == token:
                return member
            if member["username"].lower() == token.lower():
                return member
        return None

    # ---------- roles ----------

    async def roles(
        self, space_id: int | str, *, refresh: bool = False
    ) -> list[dict[str, Any]]:
        key = int(space_id)
        hit = self._roles.get(key)
        if not refresh and hit and time.monotonic() - hit[0] < self.ttl:
            return hit[1]
        roles = await self._rest().roles(key)
        self._roles[key] = (time.monotonic(), roles)
        return roles

    async def role(self, space_id: int | str, who: Any) -> dict[str, Any] | None:
        """A role by name or id, with or without `@`."""
        token = str(who).strip().lstrip("@").lower()
        for role in await self.roles(space_id):
            if str(role["id"]) == token or role["name"].lower() == token:
                return role
        return None

    async def perms(self, space_id: int | str, user_id: Any) -> int:
        """A member's space-level bits, computed the way the server applies them.

        The owner bypasses every check, a member is `@everyone` plus their roles.
        Channel overwrites are not part of a space-level answer; the server applies
        those itself when the call is made.
        """
        space = await self.space(space_id)
        if space is None:
            return 0
        user_id = int(user_id)
        if int(space.get("owner_id", 0)) == user_id:
            return ALL
        roles = await self.roles(space_id)
        bits = 0
        by_id: dict[int, int] = {}
        for role in roles:
            if role.get("everyone"):
                bits |= int(role["permissions"])
            by_id[int(role["id"])] = int(role["permissions"])
        member = await self.member(space_id, user_id)
        if member is not None:
            for role_id in member.get("role_ids", []):
                bits |= by_id.get(int(role_id), 0)
        return bits

    # ---------- forgetting ----------

    def forget_spaces(self) -> None:
        self._spaces = None
        self._spaces_at = 0.0

    def forget_space(self, space_id: int | str) -> None:
        self.forget_spaces()
        self._members.pop(int(space_id), None)
        self._roles.pop(int(space_id), None)

    def forget_members(self, space_id: int | str) -> None:
        self._members.pop(int(space_id), None)

    def forget_roles(self, space_id: int | str) -> None:
        self._roles.pop(int(space_id), None)

    def forget_channel(self, channel_id: int | str) -> None:
        # A channel lives in the space list, so its name and category come from there.
        del channel_id
        self.forget_spaces()
