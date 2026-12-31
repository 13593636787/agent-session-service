PRAGMA foreign_keys = ON;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;
CREATE TABLE IF NOT EXISTS owner_state (
 owner_id TEXT NOT NULL, home_id TEXT NOT NULL,
 generation INTEGER NOT NULL DEFAULT 0, shared_barrier INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(owner_id,home_id)
);
CREATE TABLE IF NOT EXISTS private_state (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,
 revision INTEGER NOT NULL DEFAULT 0, changes INTEGER NOT NULL DEFAULT 0,
 barrier INTEGER NOT NULL DEFAULT 0,
 dream_cursor INTEGER NOT NULL DEFAULT 0,
 last_dream_at_ms INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(owner_id,home_id,agent_id)
);
CREATE TABLE IF NOT EXISTS turns (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,turn_id TEXT NOT NULL,
 created_at_ms INTEGER NOT NULL,completed_at_ms INTEGER,
 last_seq INTEGER NOT NULL DEFAULT 0,next_ordinal INTEGER NOT NULL DEFAULT 0,
 memory_done INTEGER NOT NULL DEFAULT 0,summary_done INTEGER NOT NULL DEFAULT 0,
 memory_done_seq INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(owner_id,home_id,thread_id,agent_id,turn_id)
);
CREATE INDEX IF NOT EXISTS turns_recent ON turns(owner_id,home_id,thread_id,agent_id,completed_at_ms DESC,last_seq DESC);
CREATE INDEX IF NOT EXISTS turns_recent_created ON turns(owner_id,home_id,thread_id,agent_id,created_at_ms DESC,last_seq DESC) WHERE completed_at_ms IS NOT NULL;
CREATE TABLE IF NOT EXISTS private_messages (
 seq INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,
 turn_id TEXT NOT NULL,message_id TEXT NOT NULL,ordinal INTEGER NOT NULL,
 role TEXT NOT NULL CHECK(role IN ('user','assistant','tool')),
 manage_memory INTEGER NOT NULL DEFAULT 1 CHECK(manage_memory IN (0,1)),
 memory_extracted INTEGER NOT NULL DEFAULT 0 CHECK(memory_extracted IN (0,1)),
 memory_extracted_at_ms INTEGER,
 content TEXT NOT NULL,content_folded TEXT NOT NULL,lang TEXT NOT NULL DEFAULT 'zh-Hans',created_at_ms INTEGER NOT NULL,
 UNIQUE(owner_id,home_id,thread_id,agent_id,message_id),
 UNIQUE(owner_id,home_id,thread_id,agent_id,turn_id,ordinal),
 FOREIGN KEY(owner_id,home_id,thread_id,agent_id,turn_id) REFERENCES turns(owner_id,home_id,thread_id,agent_id,turn_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS private_search ON private_messages(owner_id,home_id,thread_id,agent_id,created_at_ms,seq);
CREATE INDEX IF NOT EXISTS private_role_seq ON private_messages(owner_id,home_id,thread_id,agent_id,role,seq);
CREATE INDEX IF NOT EXISTS private_role_recent ON private_messages(owner_id,home_id,thread_id,agent_id,role,created_at_ms DESC,seq DESC);
CREATE INDEX IF NOT EXISTS private_dream ON private_messages(owner_id,home_id,agent_id,seq);
CREATE VIRTUAL TABLE IF NOT EXISTS private_messages_fts USING fts5(scope_key, bigrams, tokenize='unicode61 remove_diacritics 0');
CREATE TRIGGER IF NOT EXISTS private_messages_fts_ad AFTER DELETE ON private_messages BEGIN
 DELETE FROM private_messages_fts WHERE rowid = OLD.seq;
END;
CREATE TABLE IF NOT EXISTS public_messages (
 seq INTEGER PRIMARY KEY REFERENCES private_messages(seq) ON DELETE CASCADE,
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,
 turn_id TEXT NOT NULL,message_id TEXT NOT NULL,ordinal INTEGER NOT NULL,
 role TEXT NOT NULL,manage_memory INTEGER NOT NULL DEFAULT 1 CHECK(manage_memory IN (0,1)),content TEXT NOT NULL,lang TEXT NOT NULL DEFAULT 'zh-Hans',created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS public_lookup ON public_messages(owner_id,home_id,thread_id,seq);
CREATE INDEX IF NOT EXISTS public_dream ON public_messages(owner_id,home_id,seq);
CREATE INDEX IF NOT EXISTS public_turn_lookup ON public_messages(owner_id,home_id,thread_id,turn_id,ordinal,seq);
CREATE INDEX IF NOT EXISTS public_role_recent ON public_messages(owner_id,home_id,thread_id,role,created_at_ms DESC,seq DESC);
CREATE INDEX IF NOT EXISTS public_role_seq ON public_messages(owner_id,home_id,thread_id,role,seq);
CREATE TABLE IF NOT EXISTS summaries (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,
 document_json TEXT NOT NULL DEFAULT '{}',
 text TEXT NOT NULL,through_seq INTEGER NOT NULL,revision INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 CHECK(length(CAST(text AS BLOB))<=65857),PRIMARY KEY(owner_id,home_id,thread_id)
);
CREATE TABLE IF NOT EXISTS shared_memories (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,id TEXT NOT NULL,category TEXT NOT NULL,
 value_json TEXT NOT NULL,create_time TEXT NOT NULL,revision INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 scope_type TEXT NOT NULL DEFAULT 'user' CHECK(scope_type IN ('user','home')),
 memory_key TEXT NOT NULL DEFAULT '',
 memory_uid TEXT NOT NULL DEFAULT '',
 source_agent_id TEXT NOT NULL DEFAULT '',
 source_turn_id TEXT,
 deleted_at_ms INTEGER,
 PRIMARY KEY(owner_id,home_id,category,id)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_shared_memories_key ON shared_memories(owner_id,home_id,category,memory_key) WHERE memory_key != '' AND deleted_at_ms IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_shared_memories_uid ON shared_memories(memory_uid) WHERE memory_uid != '';
CREATE INDEX IF NOT EXISTS idx_shared_memories_home_scope ON shared_memories(home_id,scope_type,deleted_at_ms,updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_shared_memories_deleted ON shared_memories(deleted_at_ms) WHERE deleted_at_ms IS NOT NULL;
CREATE TABLE IF NOT EXISTS shared_category_state (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,category TEXT NOT NULL,
 revision INTEGER NOT NULL DEFAULT 0,updated_at_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,home_id,category)
);
CREATE TABLE IF NOT EXISTS shared_sources (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,category TEXT NOT NULL,thread_id TEXT NOT NULL,
 PRIMARY KEY(owner_id,home_id,category,thread_id),
 FOREIGN KEY(owner_id,home_id,category) REFERENCES shared_category_state(owner_id,home_id,category) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS private_memories (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,id TEXT NOT NULL,
 text TEXT NOT NULL,kind TEXT NOT NULL CHECK(kind='memory'),
 created_at_ms INTEGER NOT NULL,create_time TEXT NOT NULL DEFAULT '',validity_date TEXT NOT NULL DEFAULT '',updated_at_ms INTEGER NOT NULL,last_accessed_at_ms INTEGER NOT NULL,
 source_thread_id TEXT NOT NULL,source_turn_id TEXT NOT NULL,
 user_asserted INTEGER NOT NULL DEFAULT 0,evidence TEXT NOT NULL DEFAULT '',recall_triggers_json TEXT NOT NULL DEFAULT '[]',usage_json TEXT NOT NULL DEFAULT '{}',
 namespace TEXT NOT NULL DEFAULT '',memory_key TEXT NOT NULL DEFAULT '',row_revision INTEGER NOT NULL DEFAULT 1,
 event_start_ymd TEXT NOT NULL DEFAULT '',event_end_ymd TEXT NOT NULL DEFAULT '',temporal_kind TEXT NOT NULL DEFAULT '',
 PRIMARY KEY(owner_id,home_id,agent_id,id)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_private_memories_ns_key ON private_memories(owner_id,home_id,agent_id,namespace,memory_key) WHERE namespace != '' AND memory_key != '';
CREATE INDEX IF NOT EXISTS idx_private_memories_ns ON private_memories(owner_id,home_id,agent_id,namespace,updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_private_memories_recent ON private_memories(owner_id,home_id,agent_id,updated_at_ms DESC,id ASC);
CREATE INDEX IF NOT EXISTS idx_private_memories_accessed ON private_memories(owner_id,home_id,agent_id,last_accessed_at_ms DESC,id ASC);
CREATE INDEX IF NOT EXISTS idx_private_memories_validity ON private_memories(validity_date,owner_id,home_id,agent_id) WHERE validity_date != '';
CREATE INDEX IF NOT EXISTS idx_private_memories_event_time ON private_memories(owner_id,home_id,agent_id,event_start_ymd,event_end_ymd) WHERE event_start_ymd != '';
CREATE VIRTUAL TABLE IF NOT EXISTS private_memories_fts USING fts5(scope_key, text_tokens, key_tokens, date_tokens, trigger_tokens, tokenize='unicode61 remove_diacritics 0');
CREATE TRIGGER IF NOT EXISTS private_memories_fts_ad AFTER DELETE ON private_memories BEGIN
 DELETE FROM private_memories_fts WHERE rowid = OLD.rowid;
END;
CREATE TABLE IF NOT EXISTS private_sources (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,thread_id TEXT NOT NULL,
 PRIMARY KEY(owner_id,home_id,agent_id,thread_id)
);
CREATE TABLE IF NOT EXISTS public_threads (
 owner_id TEXT NOT NULL,
 home_id TEXT NOT NULL,
 thread_id TEXT NOT NULL,
 subject_kind TEXT NOT NULL CHECK(subject_kind IN ('user','device_public')),
 security_tier TEXT NOT NULL DEFAULT 'verified' CHECK(security_tier IN ('verified','unverified_voice','device_public')),
 thread_type TEXT NOT NULL DEFAULT 'default' CHECK(thread_type IN ('default','voice','agent','audio')),
 device_id TEXT NOT NULL DEFAULT '',
 title TEXT,
 pinned_expert_id TEXT,
 preferences_json TEXT NOT NULL DEFAULT '{}',
 content_revision INTEGER NOT NULL DEFAULT 1,
 mutation_revision INTEGER NOT NULL DEFAULT 0,
 last_run_id TEXT,
 last_run_status TEXT CHECK(last_run_status IS NULL OR last_run_status IN ('running','awaiting_input','completed','failed','canceled')),
 read_completed_run_id TEXT,
 created_at_ms INTEGER NOT NULL,
 updated_at_ms INTEGER NOT NULL,
 last_activated_at_ms INTEGER NOT NULL,
 CHECK((subject_kind='user' AND security_tier IN ('verified','unverified_voice')) OR (subject_kind='device_public' AND security_tier='device_public')),
 PRIMARY KEY(owner_id,home_id,thread_id)
);
CREATE INDEX IF NOT EXISTS idx_public_threads_owner_tier_active ON public_threads(owner_id,home_id,security_tier,last_activated_at_ms DESC,thread_id DESC);
CREATE INDEX IF NOT EXISTS idx_public_threads_device ON public_threads(owner_id,home_id,device_id,last_activated_at_ms DESC) WHERE device_id != '';
CREATE TABLE IF NOT EXISTS public_thread_messages (
 message_seq INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,
 home_id TEXT NOT NULL,
 thread_id TEXT NOT NULL,
 message_id TEXT NOT NULL,
 turn_id TEXT NOT NULL,
 role TEXT NOT NULL CHECK(role IN ('user','assistant')),
 message_kind TEXT NOT NULL DEFAULT 'turn' CHECK(message_kind IN ('turn','notice')),
 ordinal INTEGER NOT NULL DEFAULT 0,
 source_user_message_id TEXT,
 producer_agent_id TEXT NOT NULL,
 executed_agents_json TEXT NOT NULL DEFAULT '[]',
 content_text TEXT NOT NULL,
 blocks_json TEXT NOT NULL DEFAULT '[]',
 public_refs_json TEXT NOT NULL DEFAULT '[]',
 input_snapshot_json TEXT,
 idempotency_key TEXT NOT NULL,
 row_revision INTEGER NOT NULL DEFAULT 1,
 created_at_ms INTEGER NOT NULL,
 updated_at_ms INTEGER NOT NULL,
 UNIQUE(owner_id,home_id,thread_id,message_id),
 UNIQUE(owner_id,home_id,thread_id,idempotency_key),
 FOREIGN KEY(owner_id,home_id,thread_id) REFERENCES public_threads(owner_id,home_id,thread_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_public_thread_messages_order ON public_thread_messages(owner_id,home_id,thread_id,created_at_ms ASC,ordinal ASC,message_id ASC);
CREATE INDEX IF NOT EXISTS idx_public_thread_messages_seq ON public_thread_messages(owner_id,home_id,thread_id,message_seq ASC);
CREATE TABLE IF NOT EXISTS agent_private_entries (
 entry_seq INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,
 home_id TEXT NOT NULL,
 security_tier TEXT NOT NULL DEFAULT 'verified' CHECK(security_tier IN ('verified','unverified_voice','device_public')),
 scope_key TEXT NOT NULL,
 thread_id TEXT,
 agent_id TEXT NOT NULL,
 parent_turn_id TEXT NOT NULL,
 parent_message_id TEXT,
 sub_task_id TEXT,
 entry_kind TEXT NOT NULL,
 payload_json TEXT NOT NULL,
 superseded_by_turn_id TEXT,
 superseded_at_ms INTEGER,
 expires_at_ms INTEGER,
 idempotency_key TEXT NOT NULL,
 created_at_ms INTEGER NOT NULL,
 CHECK (
  (thread_id IS NOT NULL AND scope_key = 'thread:' || thread_id AND expires_at_ms IS NULL)
  OR (thread_id IS NULL AND scope_key GLOB 'ephemeral:?*' AND expires_at_ms IS NOT NULL)
 ),
 CHECK((superseded_by_turn_id IS NULL) = (superseded_at_ms IS NULL)),
 UNIQUE(owner_id,home_id,security_tier,agent_id,scope_key,idempotency_key),
 FOREIGN KEY(owner_id,home_id,thread_id) REFERENCES public_threads(owner_id,home_id,thread_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_agent_private_active_lookup ON agent_private_entries(owner_id,home_id,security_tier,agent_id,scope_key,superseded_by_turn_id,entry_seq DESC);
CREATE INDEX IF NOT EXISTS idx_agent_private_expires ON agent_private_entries(expires_at_ms) WHERE expires_at_ms IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_agent_private_superseded ON agent_private_entries(superseded_at_ms) WHERE superseded_by_turn_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_agent_private_parent_turn ON agent_private_entries(owner_id,home_id,security_tier,thread_id,parent_turn_id);
CREATE INDEX IF NOT EXISTS idx_agent_private_thread ON agent_private_entries(owner_id,home_id,thread_id) WHERE thread_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS jobs (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,turn_id TEXT NOT NULL,
 message_seq INTEGER NOT NULL REFERENCES private_messages(seq) ON DELETE CASCADE,
 kind TEXT NOT NULL CHECK(kind IN ('memory','summary','dream')),
 generation INTEGER NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','running','done','dead','canceled')),
 lease_until_ms INTEGER NOT NULL DEFAULT 0,next_at_ms INTEGER NOT NULL DEFAULT 0,
 last_error TEXT,created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 dream_through_seq INTEGER,
 dream_start_cursor INTEGER,
 dream_page_end_seq INTEGER,
 dream_start_changes INTEGER,
 FOREIGN KEY(owner_id,home_id,thread_id,agent_id,turn_id) REFERENCES turns(owner_id,home_id,thread_id,agent_id,turn_id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX IF NOT EXISTS jobs_active_unique ON jobs(owner_id,home_id,thread_id,agent_id,turn_id,kind,message_seq) WHERE state IN ('pending','running','dead');
CREATE INDEX IF NOT EXISTS jobs_claim ON jobs(state,next_at_ms,id);
PRAGMA application_id = 1095978290;
CREATE TABLE IF NOT EXISTS maintenance_queues (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,kind TEXT NOT NULL,thread_key TEXT NOT NULL,
 last_dispatch INTEGER NOT NULL DEFAULT 0,
 last_completed_seq INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(owner_id,home_id,agent_id,kind,thread_key)
);
CREATE INDEX IF NOT EXISTS jobs_partition ON jobs(owner_id,home_id,agent_id,kind,state,message_seq);
CREATE INDEX IF NOT EXISTS jobs_message_seq ON jobs(message_seq);
CREATE INDEX IF NOT EXISTS jobs_thread_lookup ON jobs(owner_id,home_id,thread_id,agent_id,id DESC);
CREATE TABLE IF NOT EXISTS thread_deletions (
 deletion_seq INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,
 home_id TEXT NOT NULL,
 security_tier TEXT NOT NULL DEFAULT 'verified' CHECK(security_tier IN ('verified','unverified_voice','device_public')),
 thread_id TEXT NOT NULL,
 deleted_at_ms INTEGER NOT NULL,
 reason TEXT NOT NULL DEFAULT 'thread_deleted'
);
CREATE INDEX IF NOT EXISTS idx_thread_deletions_scope ON thread_deletions(owner_id,home_id,security_tier,deletion_seq ASC);
CREATE INDEX IF NOT EXISTS idx_thread_deletions_time ON thread_deletions(deleted_at_ms ASC);
PRAGMA user_version = 21;
