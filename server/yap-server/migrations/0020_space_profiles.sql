-- A space's shared profile: a description, an icon (square) and a banner (wide).
-- Image bytes live in space_images; the spaces row only carries the description.
ALTER TABLE spaces ADD COLUMN description TEXT NOT NULL DEFAULT '';

CREATE TABLE space_images (
    space_id   INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    kind       TEXT    NOT NULL,
    hash       TEXT    NOT NULL,
    data       BLOB    NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (space_id, kind)
) WITHOUT ROWID;
