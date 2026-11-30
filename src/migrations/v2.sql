PRAGMA foreign_keys=OFF;
BEGIN IMMEDIATE;
CREATE TABLE private_messages_v2 (
 seq INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,
 turn_id TEXT NOT NULL,message_id TEXT NOT NULL,ordinal INTEGER NOT NULL,
 role TEXT NOT NULL CHECK(role IN ('user','assistant','tool')),
 content TEXT NOT NULL,content_folded TEXT NOT NULL,final_message INTEGER NOT NULL CHECK(final_message IN (0,1)),created_at_ms INTEGER NOT NULL,
 UNIQUE(owner_id,home_id,thread_id,agent_id,message_id),
 UNIQUE(owner_id,home_id,thread_id,agent_id,turn_id,ordinal),
 FOREIGN KEY(owner_id,home_id,thread_id,agent_id,turn_id) REFERENCES turns(owner_id,home_id,thread_id,agent_id,turn_id) ON DELETE CASCADE
);
INSERT INTO private_messages_v2 SELECT * FROM private_messages;
DROP TABLE private_messages;
ALTER TABLE private_messages_v2 RENAME TO private_messages;
PRAGMA user_version=2;
COMMIT;
PRAGMA foreign_keys=ON;
