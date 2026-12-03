"""Dice, a magic 8-ball, choices and a coin."""

from __future__ import annotations

import random
from typing import Any

from .help import command

EIGHT_BALL = (
    "Yes.",
    "No.",
    "Ask again later.",
    "Definitely.",
    "Absolutely not.",
    "Signs point to yes.",
    "I would not count on it.",
    "Without a doubt.",
    "Very doubtful.",
    "The parrot is undecided.",
)


def setup(app: Any) -> None:
    @command(
        app,
        "Fun",
        "8ball <question>",
        "Ask a yes/no question.",
        aliases=("8",),
        slash="Ask the magic 8-ball",
    )
    async def eight_ball(ctx: Any, *question: str) -> None:
        if not question:
            return await ctx.reply(f"Ask something: `{app.bot.prefix}8ball should I ship it?`")
        await ctx.reply(random.choice(EIGHT_BALL))

    @command(
        app,
        "Fun",
        "roll [2d6]",
        "Roll dice, up to 20 dice with up to 1000 sides.",
        aliases=("dice",),
        slash="Roll dice, e.g. 2d6",
    )
    async def roll(ctx: Any, spec: str = "1d6") -> None:
        count, _, sides = spec.lower().partition("d")
        try:
            number = int(count or "1")
            faces = int(sides or "6")
        except ValueError:
            return await ctx.reply(f"Try `{app.bot.prefix}roll 2d6`.")
        if not (1 <= number <= 20 and 1 <= faces <= 1000):
            return await ctx.reply("Between 1 and 20 dice, up to 1000 sides.")
        rolls = [random.randint(1, faces) for _ in range(number)]
        detail = f" ({', '.join(map(str, rolls))})" if number > 1 else ""
        await ctx.reply(f"🎲 {sum(rolls)}{detail}")

    @command(
        app,
        "Fun",
        "choose <a> | <b>",
        "Pick one option; separate them with spaces or `|`.",
        slash="Pick one of a few options",
    )
    async def choose(ctx: Any, *options: str) -> None:
        joined = " ".join(options).strip()
        if not joined:
            return await ctx.reply(f"Give me options: `{app.bot.prefix}choose tea | coffee`.")
        choices = [part.strip() for part in joined.split("|") if part.strip()]
        if len(choices) < 2:
            choices = list(options)
        if len(choices) < 2:
            return await ctx.reply("Give me at least two options.")
        await ctx.reply(f"🎯 {random.choice(choices)}")

    @command(
        app,
        "Fun",
        "coinflip",
        "Heads or tails.",
        aliases=("flip", "coin"),
    )
    async def coinflip(ctx: Any) -> None:
        await ctx.reply(random.choice(("Heads.", "Tails.")))
