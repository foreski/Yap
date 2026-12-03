"""The `yap` bot: welcomes new members and answers common questions.

The token is the whole credential (docs/protocol.md, "Bots"), so it stays in `.env` and out of
git. The bot is invisible until someone who can `MANAGE_SPACE` adds it:

    POST /api/v1/spaces/{space}/members  {"username": "yap"}

Text lives in `yapper.json` beside this file, so answers can change without touching code.

The welcome fires on `MemberJoin`, which the gateway pushes when somebody accepts an invite or a
bot is installed (docs/protocol.md, "Gateway session"). Installing this bot sends the event for
the bot itself, which it ignores.
"""

from __future__ import annotations

import asyncio
import json
import logging
import os
import re
from pathlib import Path
from typing import Any

from yapbot import Bot, Context

ENV_PATH = Path(__file__).resolve().parent.parent / ".env"
CONFIG_PATH = Path(__file__).with_name("yapper.json")
MAX_MESSAGE_CHARS = 4000
# ChannelKind.CHANNEL_KIND_TEXT; a welcome goes in the space's first text channel it can see.
TEXT_CHANNEL = 0


def load_env(path: Path) -> None:
    """Tiny `.env` reader: keeps the token out of the source tree without another dependency."""

    if not path.exists():
        return
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, _, value = line.partition("=")
        # An explicitly exported variable wins over the file.
        os.environ.setdefault(key.strip(), value.strip().strip('"').strip("'"))


def load_config(path: Path) -> dict[str, Any]:
    """Read and check `yapper.json`; a bad answer fails at startup, not on first use."""

    data = json.loads(path.read_text(encoding="utf-8"))
    welcome = str(data.get("welcome", "")).strip()
    if "{user}" not in welcome:
        raise ValueError(f'{path.name}: "welcome" needs a {{user}} placeholder')

    entries: list[dict[str, Any]] = []
    for raw in data.get("faq", []):
        topic = str(raw.get("topic", "")).strip().lower()
        answer = str(raw.get("answer", "")).strip()
        if not topic or not answer:
            raise ValueError(f"{path.name}: every faq entry needs a topic and an answer")
        if len(answer) > MAX_MESSAGE_CHARS:
            raise ValueError(f"{path.name}: the answer for {topic!r} is over {MAX_MESSAGE_CHARS} characters")
        entries.append(
            {
                "topic": topic,
                "summary": str(raw.get("summary", "")).strip(),
                "keywords": [str(k).lower() for k in raw.get("keywords", [])] or [topic],
                "answer": answer,
            }
        )
    if not entries:
        raise ValueError(f"{path.name}: no faq entries")
    return {"welcome": welcome, "faq": entries}


load_env(ENV_PATH)

TOKEN = os.environ.get("YAP_BOT_TOKEN", "")
CONFIG = load_config(CONFIG_PATH)
FAQ: list[dict[str, Any]] = CONFIG["faq"]

bot = Bot(
    os.environ.get("YAP_SERVER", "https://api.foreskin.dev"),
    TOKEN,
    prefix=os.environ.get("YAP_PREFIX", "!"),
)


@bot.command("ping", help="check that I am awake")
async def ping(ctx: Context) -> None:
    await ctx.reply("pong")


@bot.command("id", help="show this channel's id and its space's id")
async def where(ctx: Context) -> None:
    await ctx.reply(f"channel `{ctx.channel_id}` in space `{ctx.space_id}`")


@bot.command("say", help="repeat text: !say hello there")
async def say(ctx: Context, *words: str) -> None:
    text = " ".join(words).strip()
    if not text:
        return await ctx.reply("Give me something to say: `!say hello`.")
    await ctx.reply(text)


@bot.command("faq", help="list questions, or answer one: !faq e2ee")
async def faq(ctx: Context, *query: str) -> None:
    asked = " ".join(query).strip().lower()
    if not asked:
        lines = [
            f"`{bot.prefix}faq {entry['topic']}` — {entry['summary']}"
            if entry["summary"]
            else f"`{bot.prefix}faq {entry['topic']}`"
            for entry in FAQ
        ]
        return await ctx.reply("Ask me one of these:\n" + "\n".join(lines))
    entry = find_faq(asked)
    if entry is None:
        topics = ", ".join(f"`{e['topic']}`" for e in FAQ)
        return await ctx.reply(f"I do not have that one. Topics: {topics}.")
    await ctx.reply(entry["answer"])


def find_faq(query: str) -> dict[str, Any] | None:
    """Exact topic, then a keyword, then a topic named inside the question.

    Matching is on whole words: "pineapple" must not find the "app" keyword.
    """

    def mentions(word: str) -> bool:
        return re.search(rf"\b{re.escape(word)}\b", query) is not None

    for entry in FAQ:
        if entry["topic"] == query:
            return entry
    for entry in FAQ:
        if any(mentions(keyword) for keyword in entry["keywords"]):
            return entry
    for entry in FAQ:
        if mentions(entry["topic"]):
            return entry
    return None


@bot.command("help", help="list what I can do")
async def help_command(ctx: Context) -> None:
    lines = [f"`{bot.prefix}{name}` — {text}" for name, text in bot.commands.items()]
    await ctx.reply("Commands:\n" + "\n".join(lines))


@bot.event("member_join")
async def welcome(join) -> None:
    member = join.member
    if int(member.id) == bot.user_id:
        return  # this bot was just installed; it has nobody to greet
    space = next((s for s in bot.spaces if int(s.id) == int(join.space_id)), None)
    if space is None:
        return
    channel = next((c for c in space.channels if c.kind == TEXT_CHANNEL), None)
    if channel is None:
        return
    who = member.display_name or member.username
    text = CONFIG["welcome"].replace("{space}", space.name).replace("{user}", who)
    try:
        await bot.send(int(channel.id), text)
    except Exception:
        bot.log.exception("could not greet %s", member.username)


@bot.event("ready")
async def on_ready(ready) -> None:
    bot.log.info("online as %s in %d spaces", ready.user.username, len(ready.spaces))


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    if not TOKEN:
        raise SystemExit(f"No bot token: set YAP_BOT_TOKEN or put it in {ENV_PATH}.")
    try:
        asyncio.run(bot.run())
    except KeyboardInterrupt:
        pass
