-- A short profile blurb. Bots have one today (their owner writes it from the developer portal);
-- it lives on users so people can have one later without another migration.
ALTER TABLE users ADD COLUMN bio TEXT NOT NULL DEFAULT '';
