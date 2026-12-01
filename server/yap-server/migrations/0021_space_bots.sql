-- Installing a bot into a space creates a role for it, named after the bot, holding the
-- permissions the installer accepted. The role belongs to the bot: the API refuses to assign it to
-- a person, take it off the bot, or delete it while the bot is a member, and it goes away with the
-- bot (POST /spaces/{id}/leave).
--
-- `commands` is the install scope for the "/" menu: a bot installed without it publishes no slash
-- commands in that space, which is this API's `applications.commands`.

CREATE TABLE space_bots (
    space_id   INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    bot_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role_id    INTEGER NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
    commands   INTEGER NOT NULL DEFAULT 1,
    -- The person who ran the install. No FK: deleting that account must not hand the role back.
    created_by INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (space_id, bot_id)
) WITHOUT ROWID;
-- One role per bot, so a role id can be looked up from either side.
CREATE UNIQUE INDEX space_bots_role ON space_bots(role_id);
