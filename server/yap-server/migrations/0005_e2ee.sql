-- End-to-end encryption (docs/E2EE.md).
-- public_key: this device's X25519 key, base64url. Relayed to space members only.
-- encrypted:  spaces created as encrypted only ever carry sealed envelopes.
ALTER TABLE users ADD COLUMN public_key TEXT;
ALTER TABLE spaces ADD COLUMN encrypted INTEGER NOT NULL DEFAULT 0;
