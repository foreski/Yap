-- Slash commands a bot publishes: what a client shows behind "/" in its chat bar. The bot's own
-- token writes them (PUT /bots/{id}/commands); members of a space read the ones whose bots are in
-- that space. Invoking one is an ordinary message, so nothing here needs a gateway op.
CREATE TABLE bot_commands (
  bot_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  position INTEGER NOT NULL,
  name TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (bot_id, name)
) WITHOUT ROWID;
