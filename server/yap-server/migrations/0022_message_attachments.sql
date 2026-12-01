-- Pictures sent in a channel. The PNG is already re-encoded by the client and cleaned by the
-- server (metadata chunks dropped). It is served only to people who can view the channel.
CREATE TABLE attachments (
    id INTEGER PRIMARY KEY,
    channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    uploader_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    data BLOB NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX attachments_channel ON attachments(channel_id, created_at);

-- NULL for text-only messages. Deleting the attachment leaves the message's text intact.
ALTER TABLE messages ADD COLUMN attachment_id INTEGER REFERENCES attachments(id) ON DELETE SET NULL;
CREATE INDEX messages_attachment ON messages(attachment_id);
