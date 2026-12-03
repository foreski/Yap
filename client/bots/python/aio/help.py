"""Command registration and the `!help` catalogue, kept together so they cannot drift."""

from __future__ import annotations

from typing import Any, Callable

HELP: dict[str, list[tuple[str, str]]] = {}

# The order `!help` prints; a module that adds a group here appears in that place.
GROUPS = (
    "Moderation",
    "Automod",
    "Tickets",
    "Roles",
    "Settings",
    "Levels",
    "Utility",
    "Tags",
    "Fun",
)


def command(
    app: Any,
    group: str,
    usage: str,
    text: str,
    *,
    aliases: tuple[str, ...] = (),
    slash: str | None = None,
) -> Callable[[Callable[..., Any]], Callable[..., Any]]:
    """Register a prefix command and its help; `slash` also publishes it under `/`."""
    name = usage.split()[0].lower()
    HELP.setdefault(group, []).append((usage, text))

    def register(fn: Callable[..., Any]) -> Callable[..., Any]:
        app.bot.command(name, help=text, aliases=aliases)(fn)
        if slash is not None:
            app.bot.slash(name, description=slash)(fn)
        return fn

    return register


def render(prefix: str, query: str = "") -> str:
    """The whole catalogue, or one command; the caller chunks a long answer."""
    query = query.strip().lower().lstrip("/")
    if query:
        for entries in HELP.values():
            for usage, text in entries:
                if usage.split()[0].lower() == query:
                    return f"**{prefix}{usage}**\n{text}"
        return f"No command named `{query}`. Try `{prefix}help`."

    lines = ["**AIO** — prefix commands, or `/` for the same handlers.", ""]
    for group in GROUPS:
        entries = HELP.get(group)
        if not entries:
            continue
        lines.append(f"**{group}**")
        for usage, text in entries:
            lines.append(f"`{prefix}{usage}` — {text}")
        lines.append("")
    return "\n".join(lines).rstrip()
