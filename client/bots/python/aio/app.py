"""Build the AIO bot: one token, every module, one process.

Modules register into the same `Bot`, so they share its gateway socket, REST session
and command dispatch. The order matters once: `logs` caches a message before
`automod` can delete it, so a delete log still names the author.
"""

from __future__ import annotations

import logging
import os
import time
from collections import deque
from pathlib import Path
from typing import Any

from yapbot import Bot

from . import (
    automod,
    fun,
    greetings,
    levels,
    logs,
    moderation,
    reaction_roles,
    settings,
    tags,
    tickets,
    utility,
)
from .live import Live
from .store import Store

log = logging.getLogger("aio")

ENV_PATH = Path(__file__).resolve().parent.parent / ".env"
DB_PATH = Path(os.environ.get("YAP_AIO_DB", Path(__file__).with_name("aio.db")))


class App:
    """The bot plus the state the modules share: settings, warnings, live lists."""

    def __init__(self, bot: Bot, store: Store, live: Live):
        self.bot = bot
        self.store = store
        self.live = live
        self.started = time.time()
        # Messages automod removed; later handlers must not answer them again.
        self._blocked: deque[int] = deque(maxlen=500)

    def block(self, message_id: int | str) -> None:
        self._blocked.append(int(message_id))

    def blocked(self, message_id: int | str) -> bool:
        return int(message_id) in self._blocked


def load_env(path: Path) -> None:
    """Tiny `.env` reader, like `bots/yapper.py`, so the token stays out of git."""
    if not path.exists():
        return
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, _, value = line.partition("=")
        os.environ.setdefault(key.strip(), value.strip().strip('"').strip("'"))


def build() -> App:
    load_env(ENV_PATH)
    token = os.environ.get("YAP_BOT_TOKEN", "")
    if not token:
        raise SystemExit(f"No bot token: set YAP_BOT_TOKEN or put it in {ENV_PATH}.")
    bot = Bot(
        os.environ.get("YAP_SERVER", "https://api.foreskin.dev"),
        token,
        prefix=os.environ.get("YAP_PREFIX", "!"),
    )
    app = App(bot, Store(DB_PATH), Live(bot))
    for module in (
        logs,
        moderation,
        automod,
        greetings,
        levels,
        reaction_roles,
        tickets,
        settings,
        tags,
        utility,
        fun,
    ):
        module.setup(app)
    if len(bot.slash_commands) > 25:
        log.warning(
            "the server lists at most 25 slash commands; %d are registered",
            len(bot.slash_commands),
        )
    return app
