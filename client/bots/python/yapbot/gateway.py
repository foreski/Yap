"""Gateway half: one WebSocket, one protobuf Frame per binary message.

Mirrors docs/protocol.md: connect, send Hello within 10 s, then Ping at least every
`heartbeat_ms`; the server drops the socket after 2.5x that in silence. Text frames are a
protocol error, so everything here is bytes.

A bot token is its own credential and needs no proof. A session token is refused unless
`Hello.proof` signs it with the key that sign-in kept.
"""

from __future__ import annotations

import asyncio
import time
from collections.abc import Awaitable, Callable
from typing import Any

import aiohttp

from ._proto import gateway_pb2 as pb

PROTOCOL_VERSION = 1
MAX_FRAME_BYTES = 64 * 1024
MAX_MESSAGE_CHARS = 4000

FrameHandler = Callable[[str, Any], Awaitable[None] | None]


def encode(op: str, **fields: Any) -> bytes:
    """Build a client frame (seq 0, ignored by the server) for one op."""
    frame = pb.Frame(seq=0)
    target = getattr(frame, op)
    # Touching a submessage does not select the oneof: `voice_leave` and friends have no
    # fields, so without this they serialize with no operation at all.
    target.SetInParent()
    for key, value in fields.items():
        setattr(target, key, value)
    return frame.SerializeToString()


def op_name(frame: pb.Frame) -> str:
    return frame.WhichOneof("op") or ""


class GatewayClosed(Exception):
    """The socket went away; the bot reconnects with a fresh token."""


class Gateway:
    """A single connection. Construct per attempt; `run` returns when the socket closes."""

    def __init__(
        self,
        url: str,
        access_token: str,
        handler: FrameHandler,
        *,
        proof: str = "",
        logger: Any = None,
    ):
        self.url = url
        self.access_token = access_token
        self.handler = handler
        # Empty for a bot token; base64url HMAC over the access token for a session token.
        self.proof = proof
        self.log = logger
        self.ready: asyncio.Future | None = None
        self.heartbeat_ms = 30_000
        self._ws: aiohttp.ClientWebSocketResponse | None = None
        self._nonce = 0

    def _next_nonce(self) -> str:
        self._nonce += 1
        return f"bot-{self._nonce}"

    async def send(self, op: str, **fields: Any) -> None:
        if self._ws is None:
            raise GatewayClosed("not connected")
        payload = encode(op, **fields)
        if len(payload) > MAX_FRAME_BYTES:
            raise ValueError(f"frame too large ({len(payload)} bytes)")
        await self._ws.send_bytes(payload)

    async def send_message(self, channel_id: int, content: str) -> str:
        if len(content) > MAX_MESSAGE_CHARS:
            raise ValueError(f"message too long ({len(content)} > {MAX_MESSAGE_CHARS})")
        nonce = self._next_nonce()
        await self.send("send_message", channel_id=channel_id, nonce=nonce, content=content)
        return nonce

    async def run(self) -> None:
        loop = asyncio.get_running_loop()
        self.ready = loop.create_future()
        async with aiohttp.ClientSession() as session:
            async with session.ws_connect(self.url, max_msg_size=MAX_FRAME_BYTES) as ws:
                self._ws = ws
                await self.send(
                    "hello",
                    access_token=self.access_token,
                    protocol_version=PROTOCOL_VERSION,
                    proof=self.proof,
                )
                heartbeat = asyncio.create_task(self._heartbeat())
                try:
                    async for message in ws:
                        if message.type == aiohttp.WSMsgType.BINARY:
                            await self._dispatch(message.data)
                        elif message.type in (
                            aiohttp.WSMsgType.CLOSE,
                            aiohttp.WSMsgType.CLOSED,
                            aiohttp.WSMsgType.ERROR,
                        ):
                            break
                        elif message.type == aiohttp.WSMsgType.TEXT:
                            raise GatewayClosed("server sent a text frame")
                finally:
                    heartbeat.cancel()
                    self._ws = None
        # aiohttp's loop ends on close; treat it as a disconnect so the bot reconnects.
        raise GatewayClosed("socket closed")

    async def _heartbeat(self) -> None:
        while True:
            await asyncio.sleep(max(1.0, self.heartbeat_ms / 1000 / 2))
            try:
                await self.send("ping", client_time_ms=int(time.time() * 1000))
            except (GatewayClosed, ConnectionError):
                return

    async def _dispatch(self, data: bytes) -> None:
        if len(data) > MAX_FRAME_BYTES:
            raise GatewayClosed("oversize frame")
        frame = pb.Frame.FromString(data)
        name = op_name(frame)
        if not name:
            return
        if name == "ready":
            self.heartbeat_ms = frame.ready.heartbeat_ms or self.heartbeat_ms
            if self.ready and not self.ready.done():
                self.ready.set_result(frame.ready)
        elif name == "error":
            error = frame.error
            if self.log:
                self.log.warning("gateway error %s: %s", error.code, error.message)
            if error.code == pb.ERROR_CODE_UNAUTHORIZED:
                raise GatewayClosed("unauthorized")
        result = self.handler(name, getattr(frame, name))
        if asyncio.iscoroutine(result):
            await result
