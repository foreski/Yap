-- Bot accounts. A bot is a `users` row so it can own messages, join spaces and appear in member
-- lists, but a person creates it, it never gets a password, and it authenticates with one
-- long-lived token instead of a session. Only the token's SHA-256 is stored; the token is shown
-- once, when it is created or rotated.

ALTER TABLE users ADD COLUMN is_bot INTEGER NOT NULL DEFAULT 0;
-- The account that created this bot, so a bot can never own or manage another account.
ALTER TABLE users ADD COLUMN owner_id INTEGER;

CREATE TABLE bots (
    user_id      INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    owner_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- First 12 characters of the token, so a bot can be told apart in a list without revealing it.
    prefix       TEXT    NOT NULL,
    hash         BLOB    NOT NULL UNIQUE,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER NOT NULL DEFAULT 0,
    revoked_at   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX bots_owner ON bots(owner_id);
