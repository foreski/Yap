-- Shared profiles, message edits and reactions. Profile fields live on users so every
-- message/member response can carry them without a second round trip.
ALTER TABLE users ADD COLUMN display_name TEXT NOT NULL DEFAULT '';
ALTER TABLE users ADD COLUMN status TEXT NOT NULL DEFAULT '';
ALTER TABLE users ADD COLUMN profile_color INTEGER NOT NULL DEFAULT 0;

-- One row per person per emoji. Messages delete their reactions through the foreign key.
CREATE TABLE message_reactions (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    emoji      TEXT    NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (message_id, user_id, emoji)
) WITHOUT ROWID;
CREATE INDEX message_reactions_message ON message_reactions(message_id, created_at);