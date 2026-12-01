-- Address a user registered from, for the two-accounts-per-IP cap. Rows from before this
-- migration stay NULL: they predate the cap and are not counted against anyone.
ALTER TABLE users ADD COLUMN signup_ip TEXT;
CREATE INDEX users_signup_ip ON users(signup_ip);
