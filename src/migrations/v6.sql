BEGIN IMMEDIATE;
ALTER TABLE private_messages ADD COLUMN memory_extracted INTEGER NOT NULL DEFAULT 0 CHECK(memory_extracted IN (0,1));
ALTER TABLE private_messages ADD COLUMN memory_extracted_at_ms INTEGER;
ALTER TABLE summaries RENAME TO summaries_v5;
CREATE TABLE summaries (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,
 document_json TEXT NOT NULL DEFAULT '{}',
 text TEXT NOT NULL,through_seq INTEGER NOT NULL,revision INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 CHECK(length(CAST(text AS BLOB))<=4297),PRIMARY KEY(owner_id,home_id,thread_id)
);
INSERT INTO summaries SELECT owner_id,home_id,thread_id,document_json,text,through_seq,revision,updated_at_ms FROM summaries_v5;
DROP TABLE summaries_v5;
ALTER TABLE jobs RENAME TO jobs_v5;
CREATE TABLE jobs (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,turn_id TEXT NOT NULL,
 message_seq INTEGER NOT NULL REFERENCES private_messages(seq) ON DELETE CASCADE,
 kind TEXT NOT NULL CHECK(kind IN ('memory','summary')),
 generation INTEGER NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,
 state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','running','done','dead','canceled')),
 lease_until_ms INTEGER NOT NULL DEFAULT 0,next_at_ms INTEGER NOT NULL DEFAULT 0,
 last_error TEXT,created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 UNIQUE(owner_id,home_id,thread_id,agent_id,turn_id,kind,message_seq),
 FOREIGN KEY(owner_id,home_id,thread_id,agent_id,turn_id) REFERENCES turns(owner_id,home_id,thread_id,agent_id,turn_id) ON DELETE CASCADE
);
INSERT INTO jobs(id,owner_id,home_id,thread_id,agent_id,turn_id,message_seq,kind,generation,attempts,state,lease_until_ms,next_at_ms,last_error,created_at_ms,updated_at_ms)
SELECT j.id,j.owner_id,j.home_id,j.thread_id,j.agent_id,j.turn_id,
 (SELECT max(m.seq) FROM private_messages m WHERE m.owner_id=j.owner_id AND m.home_id=j.home_id AND m.thread_id=j.thread_id AND m.agent_id=j.agent_id AND m.turn_id=j.turn_id AND m.final_message=1),
 j.kind,j.generation,j.attempts,j.state,j.lease_until_ms,j.next_at_ms,j.last_error,j.created_at_ms,j.updated_at_ms FROM jobs_v5 j;
DROP TABLE jobs_v5;
CREATE INDEX jobs_claim ON jobs(state,next_at_ms,id);
-- Previously incomplete turns had no maintenance job. Queue their persisted messages
-- in message order, respecting deletion barriers. Completed historical turns retain
-- their existing final-turn tasks; do not invent a successful extraction marker.
INSERT INTO jobs(owner_id,home_id,thread_id,agent_id,turn_id,message_seq,kind,generation,created_at_ms,updated_at_ms)
SELECT m.owner_id,m.home_id,m.thread_id,m.agent_id,m.turn_id,m.seq,'memory',o.generation,m.created_at_ms,m.created_at_ms
FROM private_messages m
JOIN turns t USING(owner_id,home_id,thread_id,agent_id,turn_id)
JOIN owner_state o USING(owner_id,home_id)
JOIN private_state p ON p.owner_id=m.owner_id AND p.home_id=m.home_id AND p.agent_id=m.agent_id
WHERE t.completed_at_ms IS NULL AND m.role IN ('user','assistant')
AND (SELECT min(first.seq) FROM private_messages first WHERE first.owner_id=m.owner_id AND first.home_id=m.home_id AND first.thread_id=m.thread_id AND first.agent_id=m.agent_id AND first.turn_id=m.turn_id)>max(o.shared_barrier,p.barrier)
ORDER BY m.seq;
PRAGMA user_version=6;
