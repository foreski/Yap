-- Profile pictures and banners. One row per user per kind ('avatar' | 'banner').
-- `data` is a PNG the server has already stripped down to pixel chunks (no metadata);
-- `hash` is a short content hash clients use to tell versions apart.
CREATE TABLE user_images (
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind       TEXT    NOT NULL,
    hash       TEXT    NOT NULL,
    data       BLOB    NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, kind)
) WITHOUT ROWID;
