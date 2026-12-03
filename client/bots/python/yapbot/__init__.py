"""Yap bot library: a real bot account, its token, and the gateway."""

from .bot import Bot, BotStopped, Context
from .rest import Rest, YapError

__version__ = "0.1.1"

__all__ = ["Bot", "BotStopped", "Context", "Rest", "YapError"]
