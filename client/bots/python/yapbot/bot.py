"""A Yap bot: one bot account, one token, one gateway connection.

Bots are created from the developer portal (`getyap.dev/developer`), which mints a token. The account
has no password, so the token is the whole credential — losing it means rotating it in the panel.

What a bot can and cannot do is the server's rule, not this library's (docs/protocol.md, "Bots"):
inside a space it is an ordinary member, and account-level actions belong to people. Encrypted
spaces stay sealed to it, exactly as they do to any client without the keys.
"""

from __future__ import annotations

import asyncio
import inspect
import logging
import time
from dataclasses import dataclass
from typing import Any, Awaitable, Callable
from urllib.parse import urlparse

import aiohttp

from .gateway import Gateway, GatewayClosed
from .rest import Rest, YapError

SEALED_PREFIX = "yap1:"
log = logging.getLogger("yapbot")


class BotStopped(Exception):
    """The token was rejected or revoked; reconnecting cannot help."""


@dataclass
class Context:
    """One command invocation."""

    bot: "Bot"
    channel_id: int
    space_id: int
    message_id: int
    author_id: int
    author: str
    content: str
    args: list[str]

    async def reply(self, text: str) -> None:
        await self.bot.send(self.channel_id, text)

    async def history(self, limit: int = 50) -> list[dict[str, Any]]:
        return await self.bot.rest.history(self.channel_id, limit)


Command = Callable[..., Awaitable[None] | None]


class Bot:
    """Register commands, then `await bot.run()`."""

    def __init__(
        self,
        server: str,
        token: str,
        *,
        prefix: str = "!",
        logger: logging.Logger | None = None,
    ):
        if "://" not in server:
            server = f"https://{server}"
        parsed = urlparse(server)
        self.host = parsed.hostname or ""
        self.base = f"{parsed.scheme}://{parsed.netloc}"
        scheme = "wss" if parsed.scheme == "https" else "ws"
        self.gateway_url = f"{scheme}://{parsed.netloc}/gateway"
        self.token = token
        self.prefix = prefix
        self.log = logger or log

        self.user_id = 0
        self.username = ""
        # Round trip of the last Ping/Pong, in milliseconds; 0 until the first answers.
        self.latency_ms = 0
        self.spaces: list[Any] = []
        # channel id -> space id, filled from Ready, so a command knows where it fired.
        self.channel_space: dict[int, int] = {}
        self.rest: Rest | None = None

        self._commands: dict[str, tuple[Command, str]] = {}
        # Slash commands: dispatched from `/name` and published so clients can list them.
        self._slash: dict[str, tuple[Command, str]] = {}
        self._events: dict[str, list[Command]] = {}
        self._gateway: Gateway | None = None
        self._tasks: set[asyncio.Task] = set()
        self._closed = False

    # ---------- registration ----------

    def command(
        self, name: str, *, help: str = "", aliases: tuple[str, ...] = ()
    ) -> Callable[[Command], Command]:
        """`@bot.command("roll", help="roll dice", aliases=("dice",))`."""

        def register(fn: Command) -> Command:
            for alias in (name, *aliases):
                self._commands[alias.lower()] = (fn, help)
            return fn

        return register

    def slash(
        self, name: str, *, description: str = ""
    ) -> Callable[[Command], Command]:
        """`@bot.slash("kiss", description="kiss someone")`.

        Two things happen: clients list it behind `/` in the space (the bot publishes the list
        when it connects), and a message beginning `/name` runs it. There is no interaction
        object — a slash command is an ordinary message, so it works in every client.
        """

        def register(fn: Command) -> Command:
            self._slash[name.strip().lower()] = (fn, description)
            return fn

        return register

    @property
    def slash_commands(self) -> list[dict[str, str]]:
        """The list as the server stores it, in registration order."""
        return [
            {"name": name, "description": description}
            for name, (_, description) in self._slash.items()
        ]

    def event(self, name: str) -> Callable[[Command], Command]:
        """Hook a gateway event: `ready`, `message`, `message_update`, `message_delete`, …"""

        def register(fn: Command) -> Command:
            self._events.setdefault(name, []).append(fn)
            return fn

        return register

    @property
    def commands(self) -> dict[str, str]:
        """Command name -> help text, aliases included."""
        return {name: help for name, (_, help) in sorted(self._commands.items())}

    # ---------- running ----------

    async def run(self) -> None:
        """Connect and stay connected. Returns when the token is rejected or `close()` is called."""
        async with aiohttp.ClientSession() as session:
            self.rest = Rest(self.base, self.token, session)
            backoff = 1.0
            while not self._closed:
                try:
                    await self._connect()
                    backoff = 1.0
                except BotStopped:
                    raise
                except GatewayClosed as exc:
                    # A rejected, revoked or rotated token closes the socket as unauthorized, and no
                    # amount of reconnecting fixes that: stop, so the operator rotates it instead.
                    if str(exc) == "unauthorized":
                        raise BotStopped(
                            "the token was rejected or revoked; rotate it in the developer portal"
                        ) from exc
                    self.log.info("gateway closed: %s", exc)
                except (OSError, aiohttp.ClientError) as exc:
                    self.log.warning("gateway connection failed: %s", exc)
                if self._closed:
                    break
                self.log.info("reconnecting in %.0fs", backoff)
                await asyncio.sleep(backoff)
                backoff = min(backoff * 2, 60.0)

    async def _connect(self) -> None:
        gateway = Gateway(self.gateway_url, self.token, self._handle_frame, logger=self.log)
        self._gateway = gateway
        self.log.info("connecting to %s", self.gateway_url)
        try:
            await gateway.run()
        finally:
            self._gateway = None

    async def close(self) -> None:
        self._closed = True
        for task in list(self._tasks):
            task.cancel()
        if self._gateway is not None:
            await self._gateway.close()

    async def send(self, channel_id: int, content: str) -> None:
        """Send through the gateway, so the reply is ordered with what the bot just read."""
        if self._gateway is None:
            raise RuntimeError("not connected")
        await self._gateway.send_message(int(channel_id), content)

    # ---------- frames ----------

    async def _handle_frame(self, name: str, op: Any) -> None:
        if name == "ready":
            self.user_id = int(op.user.id)
            self.username = op.user.username
            self.spaces = list(op.spaces)
            self.channel_space = {
                int(c.id): int(s.id) for s in op.spaces for c in s.channels
            }
            self.log.info("ready as %s (%d spaces)", self.username, len(self.spaces))
            await self._publish_slash_commands()
            await self._emit("ready", op)
        elif name == "message_create":
            self._on_message(op.message)
        elif name == "pong":
            # The client's clock is echoed, so the trip is measurable without a synced clock.
            self.latency_ms = max(0, int(time.time() * 1000) - int(op.client_time_ms))
        else:
            await self._emit(name, op)

    def _on_message(self, message: Any) -> None:
        # The gateway echoes the bot's own messages back with a nonce; never answer yourself.
        # Another bot is not a person either: two bots answering each other's commands would
        # trade them forever, so `author_bot` is skipped exactly like the bot itself.
        if int(message.author_id) == self.user_id or message.author_bot:
            return
        content = message.content
        if content.startswith(SEALED_PREFIX):
            return  # end-to-end encrypted: the bot has no key for this space
        if content.startswith(self.prefix):
            self._spawn(self._dispatch(self._commands, message, content[len(self.prefix):]))
        elif content.startswith("/"):
            self._spawn(self._dispatch(self._slash, message, content[1:]))
        self._spawn(self._emit("message", message))

    async def space_of(self, channel_id: int) -> int:
        """The space a channel belongs to; resolves it when the bot connected before it existed."""
        channel_id = int(channel_id)
        return self.channel_space.get(channel_id) or await self._resolve_space(channel_id)

    async def _resolve_space(self, channel_id: int) -> int:
        """The space a channel belongs to, from the live space list; 0 when it is not visible.

        Only Ready fills `channel_space`, so a bot installed after connecting would not know
        where its first messages came from. Asking once and remembering fixes that for good.
        """
        if self.rest is None:
            return 0
        try:
            for space in await self.rest.spaces():
                if any(int(c["id"]) == channel_id for c in space.get("channels", [])):
                    space_id = int(space["id"])
                    self.channel_space[channel_id] = space_id
                    return space_id
        except (YapError, OSError, aiohttp.ClientError) as exc:
            self.log.warning("could not resolve channel %s: %s", channel_id, exc)
        return 0

    async def _publish_slash_commands(self) -> None:
        """Tell the server what this bot offers, so clients can build their `/` menu.

        A failure is not fatal: the commands still run when typed, the menu just stays empty.
        """
        if self.rest is None:
            return
        # An empty list is still published: a bot that dropped its commands must replace the
        # ones an earlier run left in the space, not keep serving a menu it no longer answers.
        try:
            await self.rest.set_commands(self.user_id, self.slash_commands)
        except (YapError, OSError, aiohttp.ClientError) as exc:
            self.log.warning("could not publish slash commands: %s", exc)

    async def _dispatch(
        self, table: dict[str, tuple[Command, str]], message: Any, text: str
    ) -> None:
        parts = text.split()
        if not parts:
            return
        entry = table.get(parts[0].lower())
        if entry is None:
            return
        fn, _ = entry
        channel_id = int(message.channel_id)
        space_id = self.channel_space.get(channel_id, 0)
        if not space_id:
            space_id = await self._resolve_space(channel_id)
        ctx = Context(
            bot=self,
            channel_id=channel_id,
            space_id=space_id,
            message_id=int(message.id),
            author_id=int(message.author_id),
            author=message.author_name,
            content=message.content,
            args=parts[1:],
        )
        try:
            result = fn(ctx, *parts[1:])
            if inspect.isawaitable(result):
                await result
        except Exception:
            self.log.exception("command %r failed", parts[0])
            try:
                await ctx.reply("Something went wrong running that command.")
            except Exception:
                self.log.exception("could not report the failure")

    async def _emit(self, name: str, payload: Any) -> None:
        for fn in self._events.get(name, []):
            try:
                result = fn(payload)
                if inspect.isawaitable(result):
                    await result
            except Exception:
                self.log.exception("event %r handler failed", name)

    def _spawn(self, coro: Awaitable[None]) -> None:
        task = asyncio.ensure_future(coro)
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)
