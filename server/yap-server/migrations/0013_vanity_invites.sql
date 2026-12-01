-- Custom invite names (yap.foreskin.dev/invite/<name>): an ordinary invite row that never
-- expires, marked vanity = 1. At most one per space; the code itself is the primary key,
-- so a name can only belong to one space at a time.
ALTER TABLE invites ADD COLUMN vanity INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX invites_one_vanity ON invites(space_id) WHERE vanity = 1;
