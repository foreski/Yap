-- API keys for scripts and the web account panel, plus the daily counters the panel shows.
-- Only a SHA-256 of the key is stored: the key itself is shown once, at creation.

CREATE TABLE api_keys (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    -- First 12 characters, so a key can be told apart in a list without revealing it.
    prefix       TEXT    NOT NULL,
    hash         BLOB    NOT NULL UNIQUE,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER NOT NULL DEFAULT 0,
    revoked_at   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX api_keys_user ON api_keys(user_id);

CREATE TABLE api_key_usage (
    key_id   INTEGER NOT NULL REFERENCES api_keys(id) ON DELETE CASCADE,
    -- Days since the Unix epoch (UTC). Kept as an integer so no date parsing is needed;
    -- the API formats it as YYYY-MM-DD on the way out.
    day      INTEGER NOT NULL,
    requests INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (key_id, day)
) WITHOUT ROWID;
