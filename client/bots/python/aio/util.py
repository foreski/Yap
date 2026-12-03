"""Small shared helpers: message chunks, durations and relative times."""

from __future__ import annotations

import re
import time

# Leave room under the protocol's 4,000-character message cap.
LIMIT = 3900

_UNIT_SECONDS = {"s": 1, "m": 60, "h": 3600, "d": 86400, "w": 604800}
_DURATION = re.compile(r"(\d+)\s*([smhdw])", re.I)


def chunk(text: str, limit: int = LIMIT) -> list[str]:
    """Split on line and word boundaries, so a long help page still sends."""
    lines: list[str] = []
    rest = text
    while len(rest) > limit:
        cut = rest.rfind("\n", 0, limit)
        if cut < limit // 2:
            cut = rest.rfind(" ", 0, limit)
        if cut < limit // 2:
            cut = limit
        lines.append(rest[:cut].rstrip())
        rest = rest[cut:].lstrip("\n ")
    if rest.strip():
        lines.append(rest)
    return lines or [""]


def short(text: str, limit: int = 200) -> str:
    """One line, cut on a word boundary, for a log line."""
    text = " ".join(str(text).split())
    return text if len(text) <= limit else text[: limit - 1].rstrip() + "…"


def duration(text: str) -> int | None:
    """Seconds for `10m`, `2h`, `1d 6h`; None when nothing parses."""
    found = _DURATION.findall(text)
    if not found:
        return None
    total = sum(int(count) * _UNIT_SECONDS[unit.lower()] for count, unit in found)
    return total or None


def human(seconds: int) -> str:
    """The largest whole unit that fits: 3600 becomes `1h`."""
    for size, name in ((86400, "d"), (3600, "h"), (60, "m"), (1, "s")):
        if seconds >= size:
            return f"{seconds // size}{name}"
    return "0s"


def ago(at_ms: int) -> str:
    seconds = max(0, int(time.time() * 1000) - int(at_ms)) // 1000
    if seconds < 60:
        return "just now"
    if seconds < 3600:
        return f"{seconds // 60}m ago"
    if seconds < 86400:
        return f"{seconds // 3600}h ago"
    return f"{seconds // 86400}d ago"
