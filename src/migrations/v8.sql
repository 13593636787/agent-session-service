BEGIN IMMEDIATE;
ALTER TABLE private_state ADD COLUMN dream_cursor INTEGER NOT NULL DEFAULT 0;
ALTER TABLE jobs ADD COLUMN extraction_done INTEGER NOT NULL DEFAULT 0;
ALTER TABLE jobs ADD COLUMN dream_through_seq INTEGER;
CREATE INDEX IF NOT EXISTS public_dream ON public_messages(owner_id,home_id,seq);
PRAGMA user_version=8;
COMMIT;
