BEGIN IMMEDIATE;
PRAGMA foreign_keys=OFF;
ALTER TABLE shared_memories RENAME TO shared_memories_v11;
ALTER TABLE shared_sources RENAME TO shared_sources_v11;
CREATE TABLE shared_memories (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,id TEXT NOT NULL,category TEXT NOT NULL,
 value_json TEXT NOT NULL,revision INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,home_id,category,id)
);
CREATE TABLE shared_category_state (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,category TEXT NOT NULL,
 revision INTEGER NOT NULL DEFAULT 0,updated_at_ms INTEGER NOT NULL,
 PRIMARY KEY(owner_id,home_id,category)
);
INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms)
 SELECT owner_id,home_id,category,revision,updated_at_ms FROM shared_memories_v11;
INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,revision,updated_at_ms)
 SELECT m.owner_id,m.home_id,'c'||CAST(j.key AS TEXT),m.category,j.value,m.revision,m.updated_at_ms
 FROM shared_memories_v11 m, json_each(m.value_json) j
 WHERE json_type(m.value_json)='array';
INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,revision,updated_at_ms)
 SELECT owner_id,home_id,'c0',category,value_json,revision,updated_at_ms
 FROM shared_memories_v11
 WHERE json_type(value_json)='object';
DROP TABLE shared_memories_v11;
CREATE TABLE shared_sources_new (
 owner_id TEXT NOT NULL,home_id TEXT NOT NULL,category TEXT NOT NULL,thread_id TEXT NOT NULL,
 PRIMARY KEY(owner_id,home_id,category,thread_id),
 FOREIGN KEY(owner_id,home_id,category) REFERENCES shared_category_state(owner_id,home_id,category) ON DELETE CASCADE
);
INSERT INTO shared_sources_new(owner_id,home_id,category,thread_id)
 SELECT owner_id,home_id,category,thread_id FROM shared_sources_v11;
DROP TABLE shared_sources_v11;
ALTER TABLE shared_sources_new RENAME TO shared_sources;
PRAGMA user_version=12;
PRAGMA foreign_keys=ON;
COMMIT;
