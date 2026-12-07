BEGIN IMMEDIATE;
PRAGMA foreign_keys=OFF;

ALTER TABLE shared_memories RENAME TO shared_memories_v12;
CREATE TABLE shared_memories (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,id TEXT NOT NULL,category TEXT NOT NULL,
 value_json TEXT NOT NULL,create_time TEXT NOT NULL DEFAULT '',revision INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,home_id,category,id)
);
INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms)
 SELECT owner_id,home_id,id,category,value_json,
        CASE WHEN updated_at_ms > 0 THEN strftime('%Y/%m/%d', updated_at_ms / 1000, 'unixepoch', 'localtime') ELSE '' END,
        revision,updated_at_ms
 FROM shared_memories_v12;
DROP TABLE shared_memories_v12;

ALTER TABLE private_memories RENAME TO private_memories_v12;
CREATE TABLE private_memories (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,id TEXT NOT NULL,
 text TEXT NOT NULL,kind TEXT NOT NULL CHECK(kind='memory'),
 created_at_ms INTEGER NOT NULL,create_time TEXT NOT NULL DEFAULT '',validity_date TEXT NOT NULL DEFAULT '',
 updated_at_ms INTEGER NOT NULL,last_accessed_at_ms INTEGER NOT NULL,
 source_thread_id TEXT NOT NULL,source_turn_id TEXT NOT NULL,
 user_asserted INTEGER NOT NULL DEFAULT 0,evidence TEXT NOT NULL DEFAULT '',recall_triggers_json TEXT NOT NULL DEFAULT '[]',usage_json TEXT NOT NULL DEFAULT '{}',
 PRIMARY KEY(owner_id,home_id,agent_id,id)
);
INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json)
 SELECT owner_id,home_id,agent_id,id,text,kind,created_at_ms,
        CASE WHEN created_at_ms > 0 THEN strftime('%Y/%m/%d', created_at_ms / 1000, 'unixepoch', 'localtime') ELSE '' END,
        '',updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json
 FROM private_memories_v12;
DROP TABLE private_memories_v12;

PRAGMA foreign_keys=ON;
PRAGMA user_version=13;
COMMIT;
