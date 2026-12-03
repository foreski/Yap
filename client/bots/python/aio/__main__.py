"""Run it: `python -m aio` from `client/bots/python`."""

from __future__ import annotations

import asyncio
import logging

from .app import build


def main() -> None:
    logging.basicConfig(
        level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s"
    )
    app = build()
    try:
        asyncio.run(app.bot.run())
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
