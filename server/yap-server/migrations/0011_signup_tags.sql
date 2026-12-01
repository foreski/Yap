-- Accounts-per-address cap without storing addresses (src/signup.rs). One row per keyed
-- hash of an address: no user id, no timestamp, and WITHOUT ROWID so insertion order is
-- not recorded either. The old users.signup_ip column is moved over and dropped at startup,
-- because the hash needs a key that SQL doesn't have.
CREATE TABLE signup_tags (
    tag TEXT PRIMARY KEY,
    n INTEGER NOT NULL
) WITHOUT ROWID;
