-- A client-held proof key, so a leaked access or refresh token is inert on its own.
-- Not hashed: the server recomputes the client's HMAC with it, and it is a second factor
-- rather than a credential — useless without a live token, and tokens are stored hashed.
ALTER TABLE sessions ADD COLUMN proof_key BLOB;

-- Sessions minted before proof keys existed are not bound to any client key, so they are the
-- one thing a leaked token could still ride. End them; every client signs in again and gets a
-- bound session.
UPDATE sessions SET revoked = 1 WHERE proof_key IS NULL;
