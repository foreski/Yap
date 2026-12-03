"""The permission bits, and the check every staff command shares.

Yap's server is the authority: each REST call re-checks these bits and answers
`403`. This check only turns that into a clear sentence before the call, so a stale
cache costs a refusal, never access.
"""

from __future__ import annotations

from typing import Any

VIEW_CHANNEL = 1
SEND_MESSAGES = 2
CREATE_INVITE = 4
MANAGE_CHANNELS = 8
MANAGE_ROLES = 16
MANAGE_SPACE = 32
CONNECT = 64
SPEAK = 128
MANAGE_MESSAGES = 256
KICK = 512
BAN = 1024
ALL = 2047

# Ordered by bit, which is also the order the protocol lists them in.
NAMES: dict[int, str] = {
    VIEW_CHANNEL: "View Channel",
    SEND_MESSAGES: "Send Messages",
    CREATE_INVITE: "Create Invite",
    MANAGE_CHANNELS: "Manage Channels",
    MANAGE_ROLES: "Manage Roles",
    MANAGE_SPACE: "Manage Space",
    CONNECT: "Connect",
    SPEAK: "Speak",
    MANAGE_MESSAGES: "Manage Messages",
    KICK: "Kick Members",
    BAN: "Ban Members",
}


def describe(bits: int) -> str:
    """`View Channel, Send Messages`; `none` when the set is empty."""
    names = [name for bit, name in NAMES.items() if bits & bit]
    return ", ".join(names) if names else "none"


async def allowed(live: Any, ctx: Any, bit: int) -> bool:
    """Answer the command's author, in the channel, when the bit is missing."""
    if not ctx.space_id:
        await ctx.reply("I cannot see which space this channel belongs to.")
        return False
    bits = await live.perms(ctx.space_id, ctx.author_id)
    if bits & bit:
        return True
    await ctx.reply(f"You need the **{NAMES[bit]}** permission to do that.")
    return False
