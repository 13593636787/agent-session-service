PRAGMA foreign_keys=OFF;
BEGIN IMMEDIATE;
CREATE TABLE private_memories_v10 (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,id TEXT NOT NULL,
 text TEXT NOT NULL,kind TEXT NOT NULL CHECK(kind='memory'),
 created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,last_accessed_at_ms INTEGER NOT NULL,
 source_thread_id TEXT NOT NULL,source_turn_id TEXT NOT NULL,
 user_asserted INTEGER NOT NULL DEFAULT 0,evidence TEXT NOT NULL DEFAULT '',usage_json TEXT NOT NULL DEFAULT '{}',
 PRIMARY KEY(owner_id,home_id,agent_id,id)
);
INSERT INTO private_memories_v10 SELECT owner_id,home_id,agent_id,id,text,'memory',created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,
 json_object('access_count',coalesce(json_extract(usage_json,'$.access_count'),1),
             'recall_count',coalesce(json_extract(usage_json,'$.recall_count'),0),
             'last_recalled_at_ms',json_extract(usage_json,'$.last_recalled_at_ms'))
 FROM private_memories WHERE superseded_by IS NULL;
DROP TABLE private_memories;
ALTER TABLE private_memories_v10 RENAME TO private_memories;
CREATE TABLE jobs_v10 (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,turn_id TEXT NOT NULL,
 message_seq INTEGER NOT NULL REFERENCES private_messages(seq) ON DELETE CASCADE,
 kind TEXT NOT NULL CHECK(kind IN ('memory','summary','dream')),
 generation INTEGER NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','running','done','dead','canceled')),
 lease_until_ms INTEGER NOT NULL DEFAULT 0,next_at_ms INTEGER NOT NULL DEFAULT 0,
 last_error TEXT,created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 dream_through_seq INTEGER,
 UNIQUE(owner_id,home_id,thread_id,agent_id,turn_id,kind,message_seq),
 FOREIGN KEY(owner_id,home_id,thread_id,agent_id,turn_id) REFERENCES turns(owner_id,home_id,thread_id,agent_id,turn_id) ON DELETE CASCADE
);
INSERT INTO jobs_v10 SELECT id,owner_id,home_id,thread_id,agent_id,turn_id,message_seq,kind,generation,attempts,state,lease_until_ms,next_at_ms,last_error,created_at_ms,updated_at_ms,dream_through_seq FROM jobs;
DROP TABLE jobs;
ALTER TABLE jobs_v10 RENAME TO jobs;
