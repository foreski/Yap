-- 0 = text, 1 = voice
ALTER TABLE channels ADD COLUMN kind INTEGER NOT NULL DEFAULT 0;
