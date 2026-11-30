-- Frozen schema 5 fixture for migration regressions; no user data.
PRAGMA foreign_keys = ON;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 1000;
CREATE TABLE IF NOT EXISTS owner_state (
 owner_id TEXT NOT NULL, home_id TEXT NOT NULL,
 generation INTEGER NOT NULL DEFAULT 0, shared_barrier INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(owner_id,home_id)
);
CREATE TABLE IF NOT EXISTS private_state (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,
 revision INTEGER NOT NULL DEFAULT 0, changes INTEGER NOT NULL DEFAULT 0,
 barrier INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(owner_id,home_id,agent_id)
);
CREATE TABLE IF NOT EXISTS turns (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,turn_id TEXT NOT NULL,
 created_at_ms INTEGER NOT NULL,completed_at_ms INTEGER,
 last_seq INTEGER NOT NULL DEFAULT 0,next_ordinal INTEGER NOT NULL DEFAULT 0,
 memory_done INTEGER NOT NULL DEFAULT 0,summary_done INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(owner_id,home_id,thread_id,agent_id,turn_id)
);
CREATE INDEX IF NOT EXISTS turns_recent ON turns(owner_id,home_id,thread_id,agent_id,completed_at_ms DESC,last_seq DESC);
CREATE TABLE IF NOT EXISTS private_messages (
 seq INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,
 turn_id TEXT NOT NULL,message_id TEXT NOT NULL,ordinal INTEGER NOT NULL,
 role TEXT NOT NULL CHECK(role IN ('user','assistant','tool')),
 content TEXT NOT NULL,content_folded TEXT NOT NULL,final_message INTEGER NOT NULL CHECK(final_message IN (0,1)),created_at_ms INTEGER NOT NULL,
 UNIQUE(owner_id,home_id,thread_id,agent_id,message_id),
 UNIQUE(owner_id,home_id,thread_id,agent_id,turn_id,ordinal),
 FOREIGN KEY(owner_id,home_id,thread_id,agent_id,turn_id) REFERENCES turns(owner_id,home_id,thread_id,agent_id,turn_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS private_search ON private_messages(owner_id,home_id,thread_id,agent_id,created_at_ms,seq);
CREATE TABLE IF NOT EXISTS public_messages (
 seq INTEGER PRIMARY KEY REFERENCES private_messages(seq) ON DELETE CASCADE,
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,
 turn_id TEXT NOT NULL,message_id TEXT NOT NULL,ordinal INTEGER NOT NULL,
 role TEXT NOT NULL,content TEXT NOT NULL,final_message INTEGER NOT NULL,created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS public_lookup ON public_messages(owner_id,home_id,thread_id,seq);
CREATE TABLE IF NOT EXISTS summaries (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,
 document_json TEXT NOT NULL DEFAULT '{}',
 text TEXT NOT NULL,through_seq INTEGER NOT NULL,revision INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 CHECK(length(CAST(text AS BLOB))<=4096),PRIMARY KEY(owner_id,home_id,thread_id)
);
CREATE TABLE IF NOT EXISTS shared_memories (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,category TEXT NOT NULL,
 value_json TEXT NOT NULL,revision INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,home_id,category)
);
CREATE TABLE IF NOT EXISTS shared_sources (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,category TEXT NOT NULL,thread_id TEXT NOT NULL,
 PRIMARY KEY(owner_id,home_id,category,thread_id),
 FOREIGN KEY(owner_id,home_id,category) REFERENCES shared_memories(owner_id,home_id,category) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS private_memories (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,id TEXT NOT NULL,
 text TEXT NOT NULL,tier TEXT NOT NULL CHECK(tier IN ('profile','active','outdated')),
 created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,last_accessed_at_ms INTEGER NOT NULL,
 source_thread_id TEXT NOT NULL,source_turn_id TEXT NOT NULL,
 user_asserted INTEGER NOT NULL DEFAULT 0,evidence TEXT NOT NULL DEFAULT '',usage_json TEXT NOT NULL DEFAULT '{}',
 superseded_by TEXT,
 PRIMARY KEY(owner_id,home_id,agent_id,id)
);
CREATE TABLE IF NOT EXISTS private_sources (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,thread_id TEXT NOT NULL,
 PRIMARY KEY(owner_id,home_id,agent_id,thread_id)
);
CREATE TABLE IF NOT EXISTS jobs (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,turn_id TEXT NOT NULL,
 kind TEXT NOT NULL CHECK(kind IN ('memory','summary')),
 generation INTEGER NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','running','done','dead','canceled')),
 lease_until_ms INTEGER NOT NULL DEFAULT 0,next_at_ms INTEGER NOT NULL DEFAULT 0,
 last_error TEXT,created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 UNIQUE(owner_id,home_id,thread_id,agent_id,turn_id,kind),
 FOREIGN KEY(owner_id,home_id,thread_id,agent_id,turn_id) REFERENCES turns(owner_id,home_id,thread_id,agent_id,turn_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS jobs_claim ON jobs(state,next_at_ms,id);
PRAGMA application_id = 1095978290;
PRAGMA user_version = 5;
