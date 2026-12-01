-- Direct messages are spaces with kind = 'dm' and exactly two members, so channels and
-- messages are reused unchanged. Categories group a space's channels; empty means ungrouped.
ALTER TABLE spaces ADD COLUMN kind TEXT NOT NULL DEFAULT 'space';
ALTER TABLE channels ADD COLUMN category TEXT NOT NULL DEFAULT '';
CREATE INDEX IF NOT EXISTS spaces_kind ON spaces(kind);
