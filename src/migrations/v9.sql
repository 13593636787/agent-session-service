BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS maintenance_queues (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,kind TEXT NOT NULL,thread_key TEXT NOT NULL,
 last_dispatch INTEGER NOT NULL DEFAULT 0,
 last_completed_seq INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(owner_id,home_id,agent_id,kind,thread_key)
);
INSERT OR IGNORE INTO maintenance_queues(owner_id,home_id,agent_id,kind,thread_key)
 SELECT DISTINCT owner_id,home_id,agent_id,kind,CASE WHEN kind='summary' THEN thread_id ELSE '' END FROM jobs;
CREATE TABLE IF NOT EXISTS dead_jobs (
 job_id INTEGER PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
 status TEXT NOT NULL CHECK(status IN ('pending','retrying','review','resolved','discarded')),
 recovery_attempts INTEGER NOT NULL DEFAULT 0,
 failed_at_ms INTEGER NOT NULL,review_reason TEXT,decision_note TEXT
);
INSERT OR IGNORE INTO dead_jobs(job_id,status,failed_at_ms) SELECT id,'pending',updated_at_ms FROM jobs WHERE state='dead';
CREATE TABLE IF NOT EXISTS maintenance_notifications (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 job_id INTEGER NOT NULL UNIQUE REFERENCES jobs(id) ON DELETE CASCADE,
 code TEXT NOT NULL,created_at_ms INTEGER NOT NULL,acknowledged_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS jobs_partition ON jobs(owner_id,home_id,agent_id,kind,state,message_seq);
UPDATE maintenance_queues SET last_completed_seq=coalesce((SELECT max(j.message_seq) FROM jobs j WHERE j.owner_id=maintenance_queues.owner_id AND j.home_id=maintenance_queues.home_id AND j.agent_id=maintenance_queues.agent_id AND j.kind=maintenance_queues.kind AND (j.kind='memory' OR j.thread_id=maintenance_queues.thread_key) AND j.state='done'),0);
PRAGMA user_version=9;
COMMIT;
