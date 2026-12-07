BEGIN IMMEDIATE;
ALTER TABLE private_messages ADD COLUMN lang TEXT NOT NULL DEFAULT 'zh-Hans';
ALTER TABLE public_messages ADD COLUMN lang TEXT NOT NULL DEFAULT 'zh-Hans';
ALTER TABLE private_memories ADD COLUMN recall_triggers_json TEXT NOT NULL DEFAULT '[]';
PRAGMA user_version=11;
COMMIT;
