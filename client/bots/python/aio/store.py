"""The AIO bot's own state: settings, warnings, tags, tickets and poll counts.

Yap models accounts, spaces, channels and messages; what a moderation bot remembers
between restarts (a warning, a tag, a ticket, a reaction-role binding) has no home on
the server, so it lives in `aio.db` beside this package. Git ignores `*.db`, and a bot
deployed elsewhere keeps its own copy. Message content is never written here: `logs.py`
keeps a bounded copy in memory only.
"""

from __future__ import annotations

import json
import sqlite3
import time
from pathlib import Path
from typing import Any

DEFAULTS: dict[str, Any] = {
    "log_channel": "",
    "welcome_channel": "",
    "welcome_text": "Welcome {user} to {space}!",
    "autorole": "",
    "staff_role": "",
    "mute_role": "Muted",
    "ticket_category": "Tickets",
    "closed_category": "Closed Tickets",
    "ticket_panel": "",
    "warn_limit": 3,
    "levels": False,
    "automod": False,
    "automod_invites": True,
    "automod_mentions": True,
    "automod_spam": True,
}

SCHEMA = """
CREATE TABLE IF NOT EXISTS settings (
  space_id INTEGER PRIMARY KEY,
  data TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS warnings (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  space_id INTEGER NOT NULL,
  user_id INTEGER NOT NULL,
  moderator_id INTEGER NOT NULL,
  moderator TEXT NOT NULL,
  reason TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS warnings_of ON warnings (space_id, user_id);
CREATE TABLE IF NOT EXISTS tags (
  space_id INTEGER NOT NULL,
  name TEXT NOT NULL,
  response TEXT NOT NULL,
  author_id INTEGER NOT NULL,
  uses INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (space_id, name)
);
CREATE TABLE IF NOT EXISTS autoresponders (
  space_id INTEGER NOT NULL,
  trigger TEXT NOT NULL,
  response TEXT NOT NULL,
  PRIMARY KEY (space_id, trigger)
);
CREATE TABLE IF NOT EXISTS filters (
  space_id INTEGER NOT NULL,
  word TEXT NOT NULL,
  PRIMARY KEY (space_id, word)
);
CREATE TABLE IF NOT EXISTS reaction_roles (
  space_id INTEGER NOT NULL,
  message_id INTEGER NOT NULL,
  emoji TEXT NOT NULL,
  role_id INTEGER NOT NULL,
  PRIMARY KEY (space_id, message_id, emoji)
);
CREATE TABLE IF NOT EXISTS tickets (
  channel_id INTEGER PRIMARY KEY,
  space_id INTEGER NOT NULL,
  user_id INTEGER NOT NULL,
  username TEXT NOT NULL,
  state TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS tickets_of ON tickets (space_id, user_id);
CREATE TABLE IF NOT EXISTS mutes (
  space_id INTEGER NOT NULL,
  user_id INTEGER NOT NULL,
  until INTEGER NOT NULL,
  PRIMARY KEY (space_id, user_id)
);
CREATE TABLE IF NOT EXISTS levels (
  space_id INTEGER NOT NULL,
  user_id INTEGER NOT NULL,
  xp INTEGER NOT NULL,
  messages INTEGER NOT NULL,
  last_at INTEGER NOT NULL,
  PRIMARY KEY (space_id, user_id)
);
CREATE TABLE IF NOT EXISTS polls (
  message_id INTEGER PRIMARY KEY,
  space_id INTEGER NOT NULL,
  channel_id INTEGER NOT NULL,
  author_id INTEGER NOT NULL,
  question TEXT NOT NULL,
  options TEXT NOT NULL,
  counts TEXT NOT NULL,
  closed INTEGER NOT NULL DEFAULT 0
);
"""


def _now() -> int:
    return int(time.time() * 1000)


class Store:
    def __init__(self, path: str | Path):
        self.path = Path(path)
        self.db = sqlite3.connect(self.path)
        self.db.row_factory = sqlite3.Row
        self.db.executescript(SCHEMA)
        self.db.commit()

    def close(self) -> None:
        self.db.close()

    def _rows(self, sql: str, args: tuple[Any, ...] = ()) -> list[dict[str, Any]]:
        return [dict(row) for row in self.db.execute(sql, args).fetchall()]

    # ---------- per-space settings ----------

    def settings(self, space_id: int | str) -> dict[str, Any]:
        """Defaults for a space that never changed one, so an upgrade adds keys for free."""
        row = self.db.execute(
            "SELECT data FROM settings WHERE space_id = ?", (int(space_id),)
        ).fetchone()
        data = dict(DEFAULTS)
        if row is not None:
            try:
                stored = json.loads(row["data"])
            except ValueError:
                stored = {}
            if isinstance(stored, dict):
                data.update(stored)
        return data

    def update(self, space_id: int | str, **changes: Any) -> dict[str, Any]:
        data = self.settings(space_id)
        data.update(changes)
        self.db.execute(
            "INSERT INTO settings (space_id, data) VALUES (?, ?) "
            "ON CONFLICT(space_id) DO UPDATE SET data = excluded.data",
            (int(space_id), json.dumps(data)),
        )
        self.db.commit()
        return data

    # ---------- warnings ----------

    def add_warning(
        self,
        space_id: int | str,
        user_id: int | str,
        moderator_id: int | str,
        moderator: str,
        reason: str,
    ) -> int:
        cursor = self.db.execute(
            "INSERT INTO warnings (space_id, user_id, moderator_id, moderator, reason, created_at) "
            "VALUES (?, ?, ?, ?, ?, ?)",
            (
                int(space_id),
                int(user_id),
                int(moderator_id),
                moderator,
                reason,
                _now(),
            ),
        )
        self.db.commit()
        return int(cursor.lastrowid or 0)

    def warnings(self, space_id: int | str, user_id: int | str) -> list[dict[str, Any]]:
        return self._rows(
            "SELECT * FROM warnings WHERE space_id = ? AND user_id = ? ORDER BY id",
            (int(space_id), int(user_id)),
        )

    def warning(self, warning_id: int | str) -> dict[str, Any] | None:
        rows = self._rows("SELECT * FROM warnings WHERE id = ?", (int(warning_id),))
        return rows[0] if rows else None

    def delete_warning(self, warning_id: int | str) -> bool:
        cursor = self.db.execute(
            "DELETE FROM warnings WHERE id = ?", (int(warning_id),)
        )
        self.db.commit()
        return cursor.rowcount > 0

    def clear_warnings(self, space_id: int | str, user_id: int | str) -> int:
        cursor = self.db.execute(
            "DELETE FROM warnings WHERE space_id = ? AND user_id = ?",
            (int(space_id), int(user_id)),
        )
        self.db.commit()
        return cursor.rowcount

    # ---------- tags ----------

    def set_tag(
        self, space_id: int | str, name: str, response: str, author_id: int | str
    ) -> None:
        self.db.execute(
            "INSERT INTO tags (space_id, name, response, author_id) VALUES (?, ?, ?, ?) "
            "ON CONFLICT(space_id, name) DO UPDATE SET "
            "response = excluded.response, author_id = excluded.author_id",
            (int(space_id), name.lower(), response, int(author_id)),
        )
        self.db.commit()

    def tag(self, space_id: int | str, name: str) -> dict[str, Any] | None:
        rows = self._rows(
            "SELECT * FROM tags WHERE space_id = ? AND name = ?",
            (int(space_id), name.lower()),
        )
        return rows[0] if rows else None

    def tags(self, space_id: int | str) -> list[dict[str, Any]]:
        return self._rows(
            "SELECT * FROM tags WHERE space_id = ? ORDER BY name", (int(space_id),)
        )

    def delete_tag(self, space_id: int | str, name: str) -> bool:
        cursor = self.db.execute(
            "DELETE FROM tags WHERE space_id = ? AND name = ?",
            (int(space_id), name.lower()),
        )
        self.db.commit()
        return cursor.rowcount > 0

    def use_tag(self, space_id: int | str, name: str) -> None:
        self.db.execute(
            "UPDATE tags SET uses = uses + 1 WHERE space_id = ? AND name = ?",
            (int(space_id), name.lower()),
        )
        self.db.commit()

    # ---------- autoresponders ----------

    def set_autoresponder(
        self, space_id: int | str, trigger: str, response: str
    ) -> None:
        self.db.execute(
            "INSERT INTO autoresponders (space_id, trigger, response) VALUES (?, ?, ?) "
            "ON CONFLICT(space_id, trigger) DO UPDATE SET response = excluded.response",
            (int(space_id), trigger.lower(), response),
        )
        self.db.commit()

    def delete_autoresponder(self, space_id: int | str, trigger: str) -> bool:
        cursor = self.db.execute(
            "DELETE FROM autoresponders WHERE space_id = ? AND trigger = ?",
            (int(space_id), trigger.lower()),
        )
        self.db.commit()
        return cursor.rowcount > 0

    def autoresponders(self, space_id: int | str) -> list[dict[str, Any]]:
        """Longest trigger first, so `free nitro` wins over `nitro`."""
        return self._rows(
            "SELECT * FROM autoresponders WHERE space_id = ? "
            "ORDER BY length(trigger) DESC, trigger",
            (int(space_id),),
        )

    # ---------- automod words ----------

    def add_filter(self, space_id: int | str, word: str) -> None:
        self.db.execute(
            "INSERT OR IGNORE INTO filters (space_id, word) VALUES (?, ?)",
            (int(space_id), word.lower()),
        )
        self.db.commit()

    def delete_filter(self, space_id: int | str, word: str) -> bool:
        cursor = self.db.execute(
            "DELETE FROM filters WHERE space_id = ? AND word = ?",
            (int(space_id), word.lower()),
        )
        self.db.commit()
        return cursor.rowcount > 0

    def filters(self, space_id: int | str) -> list[str]:
        rows = self._rows(
            "SELECT word FROM filters WHERE space_id = ? ORDER BY word",
            (int(space_id),),
        )
        return [row["word"] for row in rows]

    # ---------- reaction roles ----------

    def bind_role(
        self,
        space_id: int | str,
        message_id: int | str,
        emoji: str,
        role_id: int | str,
    ) -> None:
        self.db.execute(
            "INSERT INTO reaction_roles (space_id, message_id, emoji, role_id) "
            "VALUES (?, ?, ?, ?) ON CONFLICT(space_id, message_id, emoji) "
            "DO UPDATE SET role_id = excluded.role_id",
            (int(space_id), int(message_id), emoji, int(role_id)),
        )
        self.db.commit()

    def binding(
        self, space_id: int | str, message_id: int | str, emoji: str
    ) -> dict[str, Any] | None:
        rows = self._rows(
            "SELECT * FROM reaction_roles "
            "WHERE space_id = ? AND message_id = ? AND emoji = ?",
            (int(space_id), int(message_id), emoji),
        )
        return rows[0] if rows else None

    def unbind_role(
        self, space_id: int | str, message_id: int | str, emoji: str
    ) -> bool:
        cursor = self.db.execute(
            "DELETE FROM reaction_roles "
            "WHERE space_id = ? AND message_id = ? AND emoji = ?",
            (int(space_id), int(message_id), emoji),
        )
        self.db.commit()
        return cursor.rowcount > 0

    def bindings(self, space_id: int | str) -> list[dict[str, Any]]:
        return self._rows(
            "SELECT * FROM reaction_roles WHERE space_id = ? ORDER BY message_id, emoji",
            (int(space_id),),
        )

    # ---------- tickets ----------

    def open_ticket(
        self,
        channel_id: int | str,
        space_id: int | str,
        user_id: int | str,
        username: str,
    ) -> None:
        self.db.execute(
            "INSERT OR REPLACE INTO tickets "
            "(channel_id, space_id, user_id, username, state, created_at) "
            "VALUES (?, ?, ?, ?, 'open', ?)",
            (int(channel_id), int(space_id), int(user_id), username, _now()),
        )
        self.db.commit()

    def ticket(self, channel_id: int | str) -> dict[str, Any] | None:
        rows = self._rows(
            "SELECT * FROM tickets WHERE channel_id = ?", (int(channel_id),)
        )
        return rows[0] if rows else None

    def ticket_of_user(
        self, space_id: int | str, user_id: int | str
    ) -> dict[str, Any] | None:
        rows = self._rows(
            "SELECT * FROM tickets WHERE space_id = ? AND user_id = ? AND state = 'open'",
            (int(space_id), int(user_id)),
        )
        return rows[0] if rows else None

    def close_ticket(self, channel_id: int | str) -> None:
        self.db.execute(
            "UPDATE tickets SET state = 'closed' WHERE channel_id = ?",
            (int(channel_id),),
        )
        self.db.commit()

    def forget_ticket(self, channel_id: int | str) -> None:
        self.db.execute("DELETE FROM tickets WHERE channel_id = ?", (int(channel_id),))
        self.db.commit()

    # ---------- mutes ----------

    def mute(self, space_id: int | str, user_id: int | str, until: int) -> None:
        self.db.execute(
            "INSERT INTO mutes (space_id, user_id, until) VALUES (?, ?, ?) "
            "ON CONFLICT(space_id, user_id) DO UPDATE SET until = excluded.until",
            (int(space_id), int(user_id), int(until)),
        )
        self.db.commit()

    def unmute(self, space_id: int | str, user_id: int | str) -> None:
        self.db.execute(
            "DELETE FROM mutes WHERE space_id = ? AND user_id = ?",
            (int(space_id), int(user_id)),
        )
        self.db.commit()

    def mutes(self) -> list[dict[str, Any]]:
        return self._rows("SELECT * FROM mutes ORDER BY until")

    # ---------- levels ----------

    def level_row(self, space_id: int | str, user_id: int | str) -> dict[str, Any] | None:
        rows = self._rows(
            "SELECT * FROM levels WHERE space_id = ? AND user_id = ?",
            (int(space_id), int(user_id)),
        )
        return rows[0] if rows else None

    def add_level_xp(
        self, space_id: int | str, user_id: int | str, gain: int, now: int
    ) -> dict[str, Any]:
        self.db.execute(
            "INSERT INTO levels (space_id, user_id, xp, messages, last_at) "
            "VALUES (?, ?, ?, 1, ?) ON CONFLICT(space_id, user_id) DO UPDATE SET "
            "xp = xp + excluded.xp, messages = messages + 1, "
            "last_at = excluded.last_at",
            (int(space_id), int(user_id), int(gain), int(now)),
        )
        self.db.commit()
        return self.level_row(space_id, user_id) or {}

    def level_rows(self, space_id: int | str, limit: int = 10) -> list[dict[str, Any]]:
        return self._rows(
            "SELECT * FROM levels WHERE space_id = ? "
            "ORDER BY xp DESC, user_id LIMIT ?",
            (int(space_id), int(limit)),
        )

    def level_rank(self, space_id: int | str, user_id: int | str) -> int:
        """1 is the highest XP in the space; 0 when the member has none."""
        row = self.level_row(space_id, user_id)
        if row is None:
            return 0
        cursor = self.db.execute(
            "SELECT COUNT(*) FROM levels WHERE space_id = ? AND xp > ?",
            (int(space_id), int(row["xp"])),
        )
        return int(cursor.fetchone()[0]) + 1

    # ---------- polls ----------

    def add_poll(
        self,
        message_id: int | str,
        space_id: int | str,
        channel_id: int | str,
        author_id: int | str,
        question: str,
        options: list[str],
    ) -> dict[str, Any]:
        self.db.execute(
            "INSERT INTO polls "
            "(message_id, space_id, channel_id, author_id, question, options, counts) "
            "VALUES (?, ?, ?, ?, ?, ?, ?)",
            (
                int(message_id),
                int(space_id),
                int(channel_id),
                int(author_id),
                question,
                json.dumps(options),
                json.dumps([0] * len(options)),
            ),
        )
        self.db.commit()
        return self.poll(message_id) or {}

    def poll(self, message_id: int | str) -> dict[str, Any] | None:
        rows = self._rows(
            "SELECT * FROM polls WHERE message_id = ?", (int(message_id),)
        )
        if not rows:
            return None
        poll = rows[0]
        poll["options"] = json.loads(poll["options"])
        poll["counts"] = json.loads(poll["counts"])
        return poll

    def vote(self, message_id: int | str, index: int, delta: int) -> dict[str, Any] | None:
        poll = self.poll(message_id)
        if poll is None or poll["closed"]:
            return None
        if not 0 <= index < len(poll["counts"]):
            return None
        poll["counts"][index] = max(0, int(poll["counts"][index]) + delta)
        self.db.execute(
            "UPDATE polls SET counts = ? WHERE message_id = ?",
            (json.dumps(poll["counts"]), int(message_id)),
        )
        self.db.commit()
        return poll

    def close_poll(self, message_id: int | str) -> None:
        self.db.execute(
            "UPDATE polls SET closed = 1 WHERE message_id = ?", (int(message_id),)
        )
        self.db.commit()
