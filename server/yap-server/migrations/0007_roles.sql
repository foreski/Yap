-- Roles, per-member role assignments, and permission overwrites for channels and categories.
-- Every space gets one @everyone role; its id equals the space id so the backfill is stable.

CREATE TABLE roles (
    id          INTEGER PRIMARY KEY,
    space_id    INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    color       INTEGER NOT NULL DEFAULT 0,
    position    INTEGER NOT NULL DEFAULT 0,
    permissions INTEGER NOT NULL DEFAULT 0,
    everyone    INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
);
CREATE INDEX roles_space ON roles(space_id, position);
CREATE UNIQUE INDEX roles_one_everyone ON roles(space_id) WHERE everyone = 1;

INSERT INTO roles (id, space_id, name, color, position, permissions, everyone, created_at)
SELECT s.id, s.id, '@everyone', 0, 0, 199, 1, s.created_at
FROM spaces s
WHERE NOT EXISTS (SELECT 1 FROM roles r WHERE r.space_id = s.id AND r.everyone = 1);

CREATE TABLE member_roles (
    space_id INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    user_id  INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role_id  INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
    PRIMARY KEY (space_id, user_id, role_id)
) WITHOUT ROWID;

-- scope is 'channel' (scope_id is the channel id as text) or 'category' (scope_id is the
-- category label as shown in the sidebar). Categories are labels, not rows, so their
-- overwrites follow the label.
CREATE TABLE overwrites (
    space_id    INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    scope       TEXT    NOT NULL,
    scope_id    TEXT    NOT NULL,
    target_kind TEXT    NOT NULL,
    target_id   INTEGER NOT NULL,
    allow       INTEGER NOT NULL DEFAULT 0,
    deny        INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (space_id, scope, scope_id, target_kind, target_id)
) WITHOUT ROWID;
