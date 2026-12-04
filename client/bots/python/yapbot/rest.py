"""REST half of the Yap API, as a bot sees it.

A bot authenticates with its own token (`yapbot_…`), which is accepted on REST and on the gateway
alike. There is no login, no refresh and no password here: a bot account has none of those.
"""

from __future__ import annotations

import json
from typing import Any
from urllib.parse import quote

import aiohttp


class YapError(Exception):
    """An API error with the server's own status, code and user-facing message."""

    def __init__(self, status: int, code: str, message: str):
        super().__init__(f"{status} {code}: {message}")
        self.status = status
        self.code = code
        self.message = message


class Rest:
    def __init__(self, base: str, token: str, session: aiohttp.ClientSession):
        self.base = base.rstrip("/")
        self.token = token
        self.session = session

    async def _request(self, method: str, path: str, body: dict[str, Any] | None = None) -> Any:
        headers = {"authorization": f"Bearer {self.token}"}
        async with self.session.request(
            method, f"{self.base}/api/v1{path}", headers=headers, json=body
        ) as response:
            if response.status == 204:
                return None
            text = await response.text()
            if response.status >= 400:
                try:
                    parsed = json.loads(text)
                except ValueError:
                    parsed = {}
                if not isinstance(parsed, dict):
                    parsed = {}
                raise YapError(
                    response.status,
                    parsed.get("error", "http"),
                    parsed.get("message", text or response.reason or "request failed"),
                )
            return await response.json() if text else None

    async def set_commands(
        self, bot_id: int | str, commands: list[dict[str, str]]
    ) -> None:
        """Publish the slash commands this bot offers; replaces the previous list."""
        await self._request(
            "PUT", f"/bots/{bot_id}/commands", {"commands": commands}
        )

    async def commands(self, space_id: int | str) -> list[dict[str, Any]]:
        """What a space's `/` menu lists: every command of every bot that is a member there."""
        return await self._request("GET", f"/spaces/{space_id}/commands")

    async def spaces(self) -> list[dict[str, Any]]:
        return await self._request("GET", "/spaces")

    async def members(self, space_id: int | str) -> list[dict[str, Any]]:
        return await self._request("GET", f"/spaces/{space_id}/members")

    async def roles(self, space_id: int | str) -> list[dict[str, Any]]:
        """The space's roles, `@everyone` first: `{id, name, permissions, everyone, …}`."""
        return await self._request("GET", f"/spaces/{space_id}/roles")

    async def create_role(
        self, space_id: int | str, name: str, *, permissions: int = 0
    ) -> dict[str, Any]:
        """Add a role; needs `MANAGE_ROLES`. Every space already has its `@everyone`."""
        return await self._request(
            "POST", f"/spaces/{space_id}/roles", {"name": name, "permissions": int(permissions)}
        )

    async def put_overwrite(
        self,
        space_id: int | str,
        *,
        scope: str,
        scope_id: int | str,
        target_kind: str,
        target_id: int | str,
        allow: int = 0,
        deny: int = 0,
    ) -> None:
        """Allow and deny bits for one role or member, on a channel or a category label."""
        await self._request(
            "PUT",
            f"/spaces/{space_id}/overwrites",
            {
                "scope": scope,
                "scope_id": str(scope_id),
                "target_kind": target_kind,
                "target_id": str(target_id),
                "allow": int(allow),
                "deny": int(deny),
            },
        )

    async def delete_overwrite(
        self,
        space_id: int | str,
        *,
        scope: str,
        scope_id: int | str,
        target_kind: str,
        target_id: int | str,
    ) -> None:
        """Drop one overwrite; `put_overwrite` with `allow` and `deny` both 0 does the same."""
        await self._request(
            "DELETE",
            f"/spaces/{space_id}/overwrites",
            {
                "scope": scope,
                "scope_id": str(scope_id),
                "target_kind": target_kind,
                "target_id": str(target_id),
            },
        )

    async def create_category(self, space_id: int | str, name: str) -> dict[str, Any]:
        """Add a sidebar category label; needs `MANAGE_CHANNELS`."""
        return await self._request("POST", f"/spaces/{space_id}/categories", {"name": name})

    async def create_channel(
        self,
        space_id: int | str,
        name: str,
        *,
        kind: str = "text",
        category: str = "",
    ) -> dict[str, Any]:
        """Create a channel, optionally inside a category label; needs `MANAGE_CHANNELS`."""
        return await self._request(
            "POST",
            f"/spaces/{space_id}/channels",
            {"name": name, "kind": kind, "category": category},
        )

    async def delete_channel(self, channel_id: int | str) -> None:
        """Delete a channel and everything in it; needs `MANAGE_CHANNELS`."""
        await self._request("DELETE", f"/channels/{channel_id}")

    async def history(
        self, channel_id: int | str, limit: int = 50, before: int | str | None = None
    ) -> list[dict[str, Any]]:
        query = f"?limit={int(limit)}"
        if before is not None:
            query += f"&before={before}"
        return await self._request("GET", f"/channels/{channel_id}/messages{query}")

    async def send_message(self, channel_id: int | str, content: str) -> dict[str, Any]:
        return await self._request(
            "POST", f"/channels/{channel_id}/messages", {"content": content}
        )

    async def edit_message(self, message_id: int | str, content: str) -> dict[str, Any]:
        """Edit a message this bot wrote; the server refuses anyone else's."""
        return await self._request("PATCH", f"/messages/{message_id}", {"content": content})

    async def delete_message(self, message_id: int | str) -> None:
        """The author or a member with `MANAGE_MESSAGES` may delete."""
        await self._request("DELETE", f"/messages/{message_id}")

    async def add_reaction(self, message_id: int | str, emoji: str) -> dict[str, Any]:
        """Idempotent. The emoji is a path segment, so it is percent-encoded."""
        return await self._request(
            "PUT", f"/messages/{message_id}/reactions/{quote(emoji, safe='')}"
        )

    async def remove_reaction(self, message_id: int | str, emoji: str) -> dict[str, Any]:
        """Removes this bot's own reaction; it cannot clear someone else's."""
        return await self._request(
            "DELETE", f"/messages/{message_id}/reactions/{quote(emoji, safe='')}"
        )

    async def pins(self, channel_id: int | str) -> list[dict[str, Any]]:
        """Up to 50 pinned messages, newest pin first; needs `VIEW_CHANNEL`."""
        return await self._request("GET", f"/channels/{channel_id}/pins")

    async def pin(self, channel_id: int | str, message_id: int | str) -> None:
        await self._request("PUT", f"/channels/{channel_id}/pins/{message_id}")

    async def unpin(self, channel_id: int | str, message_id: int | str) -> None:
        await self._request("DELETE", f"/channels/{channel_id}/pins/{message_id}")

    async def update_channel(
        self, channel_id: int | str, *, name: str | None = None, category: str | None = None
    ) -> dict[str, Any]:
        """Rename and/or move a channel; needs `MANAGE_CHANNELS`."""
        body: dict[str, Any] = {}
        if name is not None:
            body["name"] = name
        if category is not None:
            body["category"] = category
        return await self._request("PATCH", f"/channels/{channel_id}", body)

    async def create_invite(self, space_id: int | str) -> dict[str, Any]:
        """A code valid for 7 days; needs `CREATE_INVITE`, which `@everyone` grants."""
        return await self._request("POST", f"/spaces/{space_id}/invites")

    async def bans(self, space_id: int | str) -> list[dict[str, Any]]:
        """Newest first; needs `BAN`."""
        return await self._request("GET", f"/spaces/{space_id}/bans")

    async def ban(self, space_id: int | str, user: int | str, reason: str = "") -> None:
        """`user` is an id or a username. Bans and removes the membership in one call."""
        await self._request(
            "PUT",
            f"/spaces/{space_id}/bans/{quote(str(user), safe='')}",
            {"reason": reason},
        )

    async def unban(self, space_id: int | str, user: int | str) -> None:
        """Lifts the ban; it does not re-add the member."""
        await self._request(
            "DELETE", f"/spaces/{space_id}/bans/{quote(str(user), safe='')}"
        )

    async def kick(self, space_id: int | str, user: int | str) -> None:
        """Removes the membership; a fresh invite can bring them back."""
        await self._request(
            "DELETE", f"/spaces/{space_id}/members/{quote(str(user), safe='')}"
        )

    async def update_role(
        self,
        role_id: int | str,
        *,
        name: str | None = None,
        color: int | None = None,
        permissions: int | None = None,
    ) -> dict[str, Any]:
        """Change the fields given; `@everyone` accepts only `permissions`."""
        body: dict[str, Any] = {}
        if name is not None:
            body["name"] = name
        if color is not None:
            body["color"] = int(color)
        if permissions is not None:
            body["permissions"] = int(permissions)
        return await self._request("PATCH", f"/roles/{role_id}", body)

    async def delete_role(self, role_id: int | str) -> None:
        """`@everyone` cannot be deleted."""
        await self._request("DELETE", f"/roles/{role_id}")

    async def set_member_roles(
        self, space_id: int | str, user: int | str, role_ids: list[int | str]
    ) -> None:
        """Replace the member's role set; needs `MANAGE_ROLES`."""
        await self._request(
            "PUT",
            f"/spaces/{space_id}/members/{quote(str(user), safe='')}/roles",
            {"role_ids": [str(role) for role in role_ids]},
        )
