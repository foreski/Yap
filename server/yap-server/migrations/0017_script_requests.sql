-- Script runs the desktop hands to this user's Roblox overlay. The overlay polls and drains
-- them; rows are short-lived and never read by another account (see docs/protocol.md).
CREATE TABLE script_requests (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    space_id    INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    channel_id  INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    message_id  INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    content     TEXT    NOT NULL,
    author_name TEXT    NOT NULL,
    created_at  INTEGER NOT NULL
);
CREATE INDEX script_requests_user ON script_requests(user_id, id);
