-- A bot the Yap operator has checked and vouches for. Only the operator sets it (the admin
-- route guarded by YAP_ADMIN_TOKEN / ADMIN_TOKEN); it never applies to people.
ALTER TABLE users ADD COLUMN bot_verified INTEGER NOT NULL DEFAULT 0;
