"""Polly: a small example Yap bot.

Create the bot in the developer portal (yap.foreskin.dev/developer → New Application), copy its token once, then:

    cd client/bots/python
    export YAP_SERVER=https://api.foreskin.dev
    export YAP_BOT_TOKEN=yapbot_...
    python -m bots.polly

Invite the bot into a space like a person, then try `!help` in a channel.
"""

from __future__ import annotations

import asyncio
import logging
import os
import random

from yapbot import Bot, Context

EIGHT_BALL = [
    "Yes.",
    "No.",
    "Ask again later.",
    "Definitely.",
    "Absolutely not.",
    "Signs point to yes.",
    "I would not count on it.",
    "The parrot is undecided.",
]

bot = Bot(
    os.environ.get("YAP_SERVER", "https://api.foreskin.dev"),
    os.environ.get("YAP_BOT_TOKEN", "yapbot_JbmQkf7BHS9OYZ_x-KfLWt0_ZJyCpmV6gjiXOeOWxsY"),
    prefix=os.environ.get("YAP_PREFIX", "!"),
)


@bot.command("ping", help="check that the bot is awake")
@bot.slash("ping", description="check that the bot is awake")
async def ping(ctx: Context) -> None:
    await ctx.reply("pong 🦜")


# A slash command is the same function: one decorator publishes it for the "/" menu, the other
# keeps the `!roll` form working.
@bot.command("roll", help="roll dice, e.g. !roll 2d6 (max 20 dice, d1000)")
@bot.slash("roll", description="roll dice, e.g. /roll 2d6")
async def roll(ctx: Context, spec: str = "1d6") -> None:
    count, _, sides = spec.lower().partition("d")
    try:
        n = int(count or "1")
        m = int(sides or "6")
    except ValueError:
        return await ctx.reply("Try something like `!roll 2d6`.")
    if not (1 <= n <= 20 and 1 <= m <= 1000):
        return await ctx.reply("Between 1 and 20 dice, up to 1000 sides.")
    rolls = [random.randint(1, m) for _ in range(n)]
    total = sum(rolls)
    detail = f" ({', '.join(map(str, rolls))})" if n > 1 else ""
    await ctx.reply(f"🎲 {total}{detail}")


@bot.command("8ball", help="ask a yes/no question", aliases=("8",))
async def eight_ball(ctx: Context, *question: str) -> None:
    if not question:
        return await ctx.reply("Ask a question: `!8ball should I ship it?`")
    await ctx.reply(random.choice(EIGHT_BALL))


@bot.command("help", help="list what this bot can do", aliases=("commands",))
async def help_command(ctx: Context) -> None:
    lines = [
        f"`{bot.prefix}{name}` — {text}"
        for name, text in bot.commands.items()
        # Aliases share the same help text; show each command once.
        if text and name == name
    ]
    seen: set[str] = set()
    unique = []
    for line in lines:
        if line in seen:
            continue
        seen.add(line)
        unique.append(line)
    await ctx.reply("Commands:\n" + "\n".join(unique))


@bot.event("ready")
async def on_ready(ready) -> None:
    bot.log.info("polly is online as %s in %d spaces", ready.user.username, len(ready.spaces))


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    if not os.environ.get("YAP_BOT_TOKEN"):
        raise SystemExit("Set YAP_BOT_TOKEN to the token from yap.foreskin.dev/developer.")
    try:
        asyncio.run(bot.run())
    except KeyboardInterrupt:
        pass
