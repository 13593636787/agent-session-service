use super::*;
use std::collections::{BTreeMap, HashSet};

fn has_column(tx: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = tx.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for row in rows {
        if row? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn logical_home_key(owner_id: &str, category: &str, value_json: &str, fallback_id: &str) -> String {
    let fallback = format!("f:{owner_id}:{fallback_id}");
    let Ok(val) = serde_json::from_str::<Value>(value_json) else {
        return fallback;
    };
    let field = match category {
        "device_aliases" | "home.space_alias" => val.get("alias").and_then(Value::as_str),
        "clarification_defaults" => val.get("command").and_then(Value::as_str),
        _ => None,
    };
    match field {
        Some(raw) if !raw.trim().is_empty() => {
            let folded = crate::text_norm::fold_for_search(raw.trim());
            if folded.is_empty() {
                fallback
            } else {
                format!("k:{folded}")
            }
        }
        _ => fallback,
    }
}

pub(super) fn next_shared_uid() -> String {
    format!("shm_{}", uuid::Uuid::new_v4().simple())
}

pub(super) fn next_shared_ts(c: &Connection, home_id: &str, now: i64) -> Result<i64> {
    let max_mem: i64 = c.query_row(
        "SELECT coalesce(max(max(updated_at_ms, coalesce(deleted_at_ms, 0))), 0) FROM shared_memories WHERE home_id=?1",
        params![home_id],
        |r| r.get(0),
    )?;
    let max_state: i64 = c.query_row(
        "SELECT coalesce(max(updated_at_ms), 0) FROM shared_category_state WHERE home_id=?1",
        params![home_id],
        |r| r.get(0),
    )?;
    Ok(now.max(max_mem.max(max_state).saturating_add(1)))
}

pub(super) fn migrate_v15_to_v16(conn: &mut Connection) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;")?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    for (col, ddl) in [
        (
            "scope_type",
            "ALTER TABLE shared_memories ADD COLUMN scope_type TEXT NOT NULL DEFAULT 'user' CHECK(scope_type IN ('user','home'))",
        ),
        (
            "memory_key",
            "ALTER TABLE shared_memories ADD COLUMN memory_key TEXT NOT NULL DEFAULT ''",
        ),
        (
            "memory_uid",
            "ALTER TABLE shared_memories ADD COLUMN memory_uid TEXT NOT NULL DEFAULT ''",
        ),
        (
            "source_agent_id",
            "ALTER TABLE shared_memories ADD COLUMN source_agent_id TEXT NOT NULL DEFAULT ''",
        ),
        (
            "source_turn_id",
            "ALTER TABLE shared_memories ADD COLUMN source_turn_id TEXT",
        ),
        (
            "deleted_at_ms",
            "ALTER TABLE shared_memories ADD COLUMN deleted_at_ms INTEGER",
        ),
    ] {
        if !has_column(&tx, "shared_memories", col)? {
            tx.execute(ddl, [])?;
        }
    }

    struct OldRow {
        owner_id: String,
        home_id: String,
        id: String,
        category: String,
        value_json: String,
        create_time: String,
        revision: i64,
        updated_at_ms: i64,
    }

    let old_home_rows: Vec<OldRow> = {
        let mut stmt = tx.prepare(
            "SELECT owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms
             FROM shared_memories
             WHERE category IN ('device_aliases','clarification_defaults','home.space_alias') AND owner_id != ?1",
        )?;
        let rows = stmt
            .query_map(params![HOME_SHARED_OWNER], |r| {
                Ok(OldRow {
                    owner_id: r.get(0)?,
                    home_id: r.get(1)?,
                    id: r.get(2)?,
                    category: r.get(3)?,
                    value_json: r.get(4)?,
                    create_time: r.get(5)?,
                    revision: r.get(6)?,
                    updated_at_ms: r.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };

    let old_home_states: Vec<(String, String, i64, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT home_id, category, max(revision), max(updated_at_ms)
             FROM shared_category_state
             WHERE category IN ('device_aliases','clarification_defaults','home.space_alias')
             GROUP BY home_id, category",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };

    let old_home_sources: Vec<(String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT home_id, category, thread_id
             FROM shared_sources
             WHERE category IN ('device_aliases','clarification_defaults','home.space_alias')",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };

    let mut homes_touched = HashSet::<String>::new();
    for (home_id, category, max_rev, max_ts) in &old_home_states {
        homes_touched.insert(home_id.clone());
        tx.execute(
            "INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms)
             VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(owner_id,home_id,category) DO UPDATE SET
               revision=max(shared_category_state.revision, excluded.revision),
               updated_at_ms=max(shared_category_state.updated_at_ms, excluded.updated_at_ms)",
            params![HOME_SHARED_OWNER, home_id, category, (*max_rev).max(1), max_ts],
        )?;
    }

    let mut grouped: BTreeMap<(String, String), Vec<OldRow>> = BTreeMap::new();
    for row in old_home_rows {
        homes_touched.insert(row.home_id.clone());
        grouped
            .entry((row.home_id.clone(), row.category.clone()))
            .or_default()
            .push(row);
    }

    tx.execute(
        "DELETE FROM shared_sources WHERE category IN ('device_aliases','clarification_defaults','home.space_alias') AND owner_id != ?1",
        params![HOME_SHARED_OWNER],
    )?;
    tx.execute(
        "DELETE FROM shared_memories WHERE category IN ('device_aliases','clarification_defaults','home.space_alias') AND owner_id != ?1",
        params![HOME_SHARED_OWNER],
    )?;
    tx.execute(
        "DELETE FROM shared_category_state WHERE category IN ('device_aliases','clarification_defaults','home.space_alias') AND owner_id != ?1",
        params![HOME_SHARED_OWNER],
    )?;

    for home_id in homes_touched {
        tx.execute(
            "INSERT OR IGNORE INTO owner_state(owner_id,home_id,generation,shared_barrier)
             VALUES(?1,?2,0,0)",
            params![HOME_SHARED_OWNER, home_id],
        )?;
    }

    for ((home_id, category), rows) in grouped {
        let mut by_logical: BTreeMap<String, OldRow> = BTreeMap::new();
        for row in rows {
            let lkey = logical_home_key(&row.owner_id, &category, &row.value_json, &row.id);
            let replace = match by_logical.get(&lkey) {
                None => true,
                Some(cur) => {
                    (
                        row.updated_at_ms,
                        row.create_time.as_str(),
                        row.revision,
                        row.owner_id.as_str(),
                        row.id.as_str(),
                    ) > (
                        cur.updated_at_ms,
                        cur.create_time.as_str(),
                        cur.revision,
                        cur.owner_id.as_str(),
                        cur.id.as_str(),
                    )
                }
            };
            if replace {
                by_logical.insert(lkey, row);
            }
        }
        let mut winners: Vec<(String, OldRow)> = by_logical.into_iter().collect();
        winners.sort_by(|(_, a), (_, b)| {
            a.create_time
                .cmp(&b.create_time)
                .then_with(|| a.updated_at_ms.cmp(&b.updated_at_ms))
                .then_with(|| a.owner_id.cmp(&b.owner_id))
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut max_rev = 1_i64;
        let mut max_ts = 0_i64;
        for (idx, (_lkey, row)) in winners.into_iter().enumerate() {
            let new_id = format!("c{idx}");
            let uid = next_shared_uid();
            max_rev = max_rev.max(row.revision);
            max_ts = max_ts.max(row.updated_at_ms);
            let resolved_key = serde_json::from_str::<Value>(&row.value_json)
                .ok()
                .and_then(|v| super::memory_crud::resolve_public_memory_key(&category, None, &v).ok())
                .unwrap_or_default();
            tx.execute(
                "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms,scope_type,memory_key,memory_uid,source_agent_id,source_turn_id,deleted_at_ms)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'home',?9,?10,'',NULL,NULL)",
                params![
                    HOME_SHARED_OWNER,
                    home_id,
                    new_id,
                    category,
                    row.value_json,
                    row.create_time,
                    row.revision.max(1),
                    row.updated_at_ms,
                    resolved_key,
                    uid,
                ],
            )?;
        }
        tx.execute(
            "INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms)
             VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(owner_id,home_id,category) DO UPDATE SET
               revision=max(shared_category_state.revision, excluded.revision),
               updated_at_ms=max(shared_category_state.updated_at_ms, excluded.updated_at_ms)",
            params![HOME_SHARED_OWNER, home_id, category, max_rev, max_ts],
        )?;
    }

    for (home_id, category, thread_id) in &old_home_sources {
        tx.execute(
            "INSERT OR IGNORE INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms) VALUES(?1,?2,?3,1,0)",
            params![HOME_SHARED_OWNER, home_id, category],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO shared_sources(owner_id,home_id,category,thread_id) VALUES(?1,?2,?3,?4)",
            params![HOME_SHARED_OWNER, home_id, category, thread_id],
        )?;
    }

    let missing_uids: Vec<(String, String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT owner_id,home_id,category,id FROM shared_memories WHERE memory_uid = ''",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    for (owner_id, home_id, category, id) in missing_uids {
        let uid = next_shared_uid();
        let stype = scope_type_for_category(&category);
        tx.execute(
            "UPDATE shared_memories SET memory_uid=?1, scope_type=?2 WHERE owner_id=?3 AND home_id=?4 AND category=?5 AND id=?6",
            params![uid, stype, owner_id, home_id, category, id],
        )?;
    }
    backfill_public_memory_keys_in_tx(&tx)?;

    tx.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_shared_memories_key ON shared_memories(owner_id,home_id,category,memory_key) WHERE memory_key != '' AND deleted_at_ms IS NULL;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_shared_memories_uid ON shared_memories(memory_uid) WHERE memory_uid != '';
         CREATE INDEX IF NOT EXISTS idx_shared_memories_home_scope ON shared_memories(home_id,scope_type,deleted_at_ms,updated_at_ms DESC);
         CREATE INDEX IF NOT EXISTS idx_shared_memories_deleted ON shared_memories(deleted_at_ms) WHERE deleted_at_ms IS NOT NULL;
         CREATE TABLE IF NOT EXISTS public_threads (
          owner_id TEXT NOT NULL,
          home_id TEXT NOT NULL,
          thread_id TEXT NOT NULL,
          subject_kind TEXT NOT NULL CHECK(subject_kind IN ('user','device_public')),
          security_tier TEXT NOT NULL DEFAULT 'verified' CHECK(security_tier IN ('verified','unverified_voice','device_public')),
          thread_type TEXT NOT NULL DEFAULT 'default' CHECK(thread_type IN ('default','voice','agent','audio')),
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
         CREATE TABLE IF NOT EXISTS private_kv_memories (
          owner_id TEXT NOT NULL,
          home_id TEXT NOT NULL,
          agent_id TEXT NOT NULL,
          namespace TEXT NOT NULL DEFAULT 'default',
          memory_key TEXT NOT NULL,
          value_json TEXT NOT NULL,
          revision INTEGER NOT NULL DEFAULT 1,
          updated_at_ms INTEGER NOT NULL,
          PRIMARY KEY(owner_id,home_id,agent_id,namespace,memory_key)
         );
         CREATE INDEX IF NOT EXISTS idx_private_kv_lookup ON private_kv_memories(owner_id,home_id,agent_id,namespace,updated_at_ms DESC);",
    )?;

    let fk_err = {
        let mut stmt = tx.prepare("PRAGMA foreign_key_check")?;
        let mut rows = stmt.query([])?;
        rows.next()?.is_some()
    };
    if fk_err {
        return Err(Error::Storage);
    }

    tx.execute_batch("PRAGMA user_version = 16;")?;
    tx.commit()?;
    Ok(())
}

fn table_exists(tx: &Connection, table: &str) -> Result<bool> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        params![table],
        |r| r.get(0),
    )?;
    Ok(exists)
}

fn extract_plain_text_from_kv(raw: &str) -> String {
    let extracted = match serde_json::from_str::<Value>(raw) {
        Ok(Value::String(s)) => s,
        Ok(Value::Object(map)) => {
            if let Some(s) = map
                .get("markdown")
                .or_else(|| map.get("content"))
                .or_else(|| map.get("text"))
                .and_then(Value::as_str)
            {
                s.to_owned()
            } else {
                raw.to_owned()
            }
        }
        _ => raw.to_owned(),
    };
    let mut clean: String = extracted
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    if clean.len() > EXPLICIT_PRIVATE_TEXT_BYTES {
        let mut end = EXPLICIT_PRIVATE_TEXT_BYTES;
        while end > 0 && !clean.is_char_boundary(end) {
            end -= 1;
        }
        clean.truncate(end);
    }
    clean
}

pub(super) fn migrate_v16_to_v17(conn: &mut Connection) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;")?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    if !has_column(&tx, "private_messages", "manage_memory")? {
        tx.execute(
            "ALTER TABLE private_messages ADD COLUMN manage_memory INTEGER NOT NULL DEFAULT 1 CHECK(manage_memory IN (0,1))",
            [],
        )?;
    }
    if !has_column(&tx, "public_messages", "manage_memory")? {
        tx.execute(
            "ALTER TABLE public_messages ADD COLUMN manage_memory INTEGER NOT NULL DEFAULT 1 CHECK(manage_memory IN (0,1))",
            [],
        )?;
    }
    for (col, ddl) in [
        (
            "namespace",
            "ALTER TABLE private_memories ADD COLUMN namespace TEXT NOT NULL DEFAULT ''",
        ),
        (
            "memory_key",
            "ALTER TABLE private_memories ADD COLUMN memory_key TEXT NOT NULL DEFAULT ''",
        ),
        (
            "row_revision",
            "ALTER TABLE private_memories ADD COLUMN row_revision INTEGER NOT NULL DEFAULT 1",
        ),
    ] {
        if !has_column(&tx, "private_memories", col)? {
            tx.execute(ddl, [])?;
        }
    }

    tx.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_private_memories_ns_key ON private_memories(owner_id,home_id,agent_id,namespace,memory_key) WHERE namespace != '' AND memory_key != '';
         DROP INDEX IF EXISTS idx_private_memories_ns;
         CREATE INDEX IF NOT EXISTS idx_private_memories_ns ON private_memories(owner_id,home_id,agent_id,namespace,updated_at_ms DESC);",
    )?;

    if table_exists(&tx, "private_kv_memories")? {
        type LegacyKvRow = (String, String, String, String, String, String, i64, i64);
        let rows: Vec<LegacyKvRow> = {
            let mut stmt = tx.prepare(
                "SELECT owner_id,home_id,agent_id,namespace,memory_key,value_json,revision,updated_at_ms
                 FROM private_kv_memories
                 ORDER BY updated_at_ms DESC",
            )?;
            let items = stmt
                .query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            items
        };
        for (owner_id, home_id, agent_id, namespace, memory_key, value_json, rev, updated_at_ms) in rows {
            let text = extract_plain_text_from_kv(&value_json);
            if text.trim().is_empty() {
                continue;
            }
            let id = format!("pm_{}", uuid::Uuid::new_v4().simple());
            let create_time = date_string_from_ms(updated_at_ms);
            let usage = serde_json::to_string(&MemoryUsage::default()).unwrap_or_else(|_| "{}".to_owned());
            tx.execute(
                "INSERT OR IGNORE INTO private_state(owner_id,home_id,agent_id) VALUES(?1,?2,?3)",
                params![owner_id, home_id, agent_id],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json,namespace,memory_key,row_revision)
                 VALUES(?1,?2,?3,?4,?5,'memory',?6,?7,'',?6,?6,'','',1,'','[]',?8,?9,?10,?11)",
                params![
                    owner_id,
                    home_id,
                    agent_id,
                    id,
                    text,
                    updated_at_ms,
                    create_time,
                    usage,
                    namespace,
                    memory_key,
                    rev.max(1)
                ],
            )?;
        }
        tx.execute_batch("DROP INDEX IF EXISTS idx_private_kv_lookup; DROP TABLE IF EXISTS private_kv_memories;")?;
    }

    tx.execute(
        "DELETE FROM shared_sources WHERE category NOT IN ('device_aliases','clarification_defaults','media_preferences','volume_preference','locale_preference','reply_preferences')",
        [],
    )?;
    tx.execute(
        "DELETE FROM shared_memories WHERE category NOT IN ('device_aliases','clarification_defaults','media_preferences','volume_preference','locale_preference','reply_preferences')",
        [],
    )?;
    tx.execute(
        "DELETE FROM shared_category_state WHERE category NOT IN ('device_aliases','clarification_defaults','media_preferences','volume_preference','locale_preference','reply_preferences')",
        [],
    )?;

    let fk_err = {
        let mut stmt = tx.prepare("PRAGMA foreign_key_check")?;
        let mut rows = stmt.query([])?;
        rows.next()?.is_some()
    };
    if fk_err {
        return Err(Error::Storage);
    }

    tx.execute_batch("DROP TABLE IF EXISTS maintenance_notifications; DROP TABLE IF EXISTS dead_jobs; PRAGMA user_version = 17;")?;
    tx.commit()?;
    Ok(())
}

pub(super) fn migrate_v17_to_v18(c: &mut Connection) -> Result<()> {
    c.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = OFF; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
    let res = (|| -> Result<()> {
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE summaries_v18 (
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,
               document_json TEXT NOT NULL DEFAULT '{}',
               text TEXT NOT NULL,through_seq INTEGER NOT NULL,revision INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
               CHECK(length(CAST(text AS BLOB))<=65857),PRIMARY KEY(owner_id,home_id,thread_id)
             );
             INSERT INTO summaries_v18(owner_id,home_id,thread_id,document_json,text,through_seq,revision,updated_at_ms)
               SELECT owner_id,home_id,thread_id,document_json,text,through_seq,revision,updated_at_ms FROM summaries;
             DROP TABLE summaries;
             ALTER TABLE summaries_v18 RENAME TO summaries;

             CREATE TABLE jobs_v18 (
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
             INSERT INTO jobs_v18(id,owner_id,home_id,thread_id,agent_id,turn_id,message_seq,kind,generation,attempts,state,lease_until_ms,next_at_ms,last_error,created_at_ms,updated_at_ms,dream_through_seq,dream_start_cursor,dream_page_end_seq,dream_start_changes)
               SELECT id,owner_id,home_id,thread_id,agent_id,turn_id,message_seq,kind,generation,attempts,state,lease_until_ms,next_at_ms,last_error,created_at_ms,updated_at_ms,dream_through_seq,dream_start_cursor,dream_page_end_seq,dream_start_changes FROM jobs;
             DROP TABLE jobs;
             ALTER TABLE jobs_v18 RENAME TO jobs;
             CREATE UNIQUE INDEX IF NOT EXISTS jobs_active_unique ON jobs(owner_id,home_id,thread_id,agent_id,turn_id,kind,message_seq) WHERE state IN ('pending','running','dead');
             CREATE INDEX IF NOT EXISTS jobs_claim ON jobs(state,next_at_ms,id);
             CREATE INDEX IF NOT EXISTS jobs_partition ON jobs(owner_id,home_id,agent_id,kind,state,message_seq);
             CREATE INDEX IF NOT EXISTS jobs_message_seq ON jobs(message_seq);
             CREATE INDEX IF NOT EXISTS jobs_thread_lookup ON jobs(owner_id,home_id,thread_id,agent_id,id DESC);
             CREATE INDEX IF NOT EXISTS idx_public_thread_messages_seq ON public_thread_messages(owner_id,home_id,thread_id,message_seq ASC);",
        )?;
        let fk_err = {
            let mut stmt = tx.prepare("PRAGMA foreign_key_check")?;
            let mut rows = stmt.query([])?;
            rows.next()?.is_some()
        };
        if fk_err {
            return Err(Error::Storage);
        }
        tx.execute_batch("PRAGMA user_version = 18;")?;
        tx.commit()?;
        Ok(())
    })();
    let _ = c.execute_batch("PRAGMA foreign_keys = ON;");
    res
}

pub(super) fn migrate_v18_to_v19(c: &mut Connection) -> Result<()> {
    c.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
    let tx = c.transaction()?;
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_private_memories_recent ON private_memories(owner_id,home_id,agent_id,updated_at_ms DESC,id ASC);
         CREATE INDEX IF NOT EXISTS idx_private_memories_accessed ON private_memories(owner_id,home_id,agent_id,last_accessed_at_ms DESC,id ASC);
         CREATE INDEX IF NOT EXISTS idx_private_memories_validity ON private_memories(validity_date,owner_id,home_id,agent_id) WHERE validity_date != '';
         CREATE VIRTUAL TABLE IF NOT EXISTS private_memories_fts USING fts5(scope_key, text_tokens, trigger_tokens, key_tokens, tokenize='unicode61 remove_diacritics 0');
         CREATE TRIGGER IF NOT EXISTS private_memories_fts_ad AFTER DELETE ON private_memories BEGIN
           DELETE FROM private_memories_fts WHERE rowid = OLD.rowid;
         END;
         DELETE FROM private_memories_fts;",
    )?;
    let rows: Vec<(i64, String, String, String, String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT rowid, owner_id, home_id, agent_id, text, recall_triggers_json, memory_key FROM private_memories",
        )?;
        let out = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        out
    };
    for (rowid, owner_id, home_id, agent_id, text, triggers_json, memory_key) in rows {
        let triggers: Vec<String> = serde_json::from_str(&triggers_json).unwrap_or_default();
        super::fts::upsert_private_memory(
            &tx,
            rowid,
            &owner_id,
            &home_id,
            &agent_id,
            &text,
            &triggers,
            &memory_key,
        )?;
    }
    tx.execute_batch("PRAGMA user_version = 19;")?;
    tx.commit()?;
    Ok(())
}

pub(super) fn migrate_v19_to_v20(c: &mut Connection) -> Result<()> {
    c.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
    let tx = c.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS thread_deletions (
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
         PRAGMA user_version = 20;",
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn backfill_public_memory_keys_in_tx(tx: &Connection) -> Result<()> {
    let candidates: Vec<(String, String, String, String, String, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT owner_id, home_id, category, id, value_json, updated_at_ms
             FROM shared_memories
             WHERE memory_key = '' AND deleted_at_ms IS NULL
             ORDER BY updated_at_ms DESC, rowid DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    let now = now_ms();
    for (owner_id, home_id, category, id, value_json, _) in candidates {
        let Ok(val) = serde_json::from_str::<Value>(&value_json) else {
            continue;
        };
        let Ok(resolved) = super::memory_crud::resolve_public_memory_key(&category, None, &val)
        else {
            continue;
        };
        if resolved.is_empty() {
            continue;
        }
        let conflict: bool = tx.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM shared_memories
               WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND memory_key=?4
                 AND deleted_at_ms IS NULL AND id != ?5
             )",
            params![owner_id, home_id, category, resolved, id],
            |r| r.get(0),
        )?;
        if conflict {
            if category != "media_preferences" {
                tx.execute(
                    "UPDATE shared_memories SET deleted_at_ms=?1, revision=revision+1
                     WHERE owner_id=?2 AND home_id=?3 AND category=?4 AND id=?5",
                    params![now, owner_id, home_id, category, id],
                )?;
            }
        } else {
            tx.execute(
                "UPDATE shared_memories SET memory_key=?1
                 WHERE owner_id=?2 AND home_id=?3 AND category=?4 AND id=?5",
                params![resolved, owner_id, home_id, category, id],
            )?;
        }
    }
    Ok(())
}

pub(super) fn backfill_public_memory_keys(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    backfill_public_memory_keys_in_tx(&tx)?;
    tx.commit()?;
    Ok(())
}


pub(super) fn migrate_v20_to_v21(c: &mut Connection) -> Result<()> {
    c.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
    let tx = c.transaction()?;
    for (col, ddl) in [
        ("event_start_ymd", "ALTER TABLE private_memories ADD COLUMN event_start_ymd TEXT NOT NULL DEFAULT ''"),
        ("event_end_ymd", "ALTER TABLE private_memories ADD COLUMN event_end_ymd TEXT NOT NULL DEFAULT ''"),
        ("temporal_kind", "ALTER TABLE private_memories ADD COLUMN temporal_kind TEXT NOT NULL DEFAULT ''"),
    ] {
        if !has_column(&tx, "private_memories", col)? {
            tx.execute_batch(ddl)?;
        }
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_private_memories_event_time ON private_memories(owner_id,home_id,agent_id,event_start_ymd,event_end_ymd) WHERE event_start_ymd != '';
         DROP TRIGGER IF EXISTS private_memories_fts_ad;
         DROP TABLE IF EXISTS private_memories_fts;
         CREATE VIRTUAL TABLE private_memories_fts USING fts5(scope_key, text_tokens, key_tokens, date_tokens, trigger_tokens, tokenize='unicode61 remove_diacritics 0');
         CREATE TRIGGER private_memories_fts_ad AFTER DELETE ON private_memories BEGIN
           DELETE FROM private_memories_fts WHERE rowid = OLD.rowid;
         END;",
    )?;
    struct V21Row {
        rowid: i64,
        owner_id: String,
        home_id: String,
        agent_id: String,
        id: String,
        text: String,
        triggers_json: String,
        memory_key: String,
        cur_start: String,
        cur_end: String,
    }
    let rows: Vec<V21Row> = {
        let mut stmt = tx.prepare(
            "SELECT rowid, owner_id, home_id, agent_id, id, text, recall_triggers_json, memory_key, event_start_ymd, event_end_ymd FROM private_memories",
        )?;
        let out = stmt
            .query_map([], |r| {
                Ok(V21Row {
                    rowid: r.get(0)?,
                    owner_id: r.get(1)?,
                    home_id: r.get(2)?,
                    agent_id: r.get(3)?,
                    id: r.get(4)?,
                    text: r.get(5)?,
                    triggers_json: r.get(6)?,
                    memory_key: r.get(7)?,
                    cur_start: r.get(8)?,
                    cur_end: r.get(9)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        out
    };
    for V21Row { rowid, owner_id, home_id, agent_id, id, text, triggers_json, memory_key, cur_start, cur_end } in rows {
        let (ev_start, ev_end, ev_kind) = if cur_start.is_empty() {
            crate::dates::extract_event_time_metadata(&text)
        } else {
            (cur_start, cur_end, String::new())
        };
        if !ev_start.is_empty() || !ev_kind.is_empty() {
            tx.execute(
                "UPDATE private_memories SET event_start_ymd=?1, event_end_ymd=?2, temporal_kind=CASE WHEN temporal_kind='' THEN ?3 ELSE temporal_kind END WHERE owner_id=?4 AND home_id=?5 AND agent_id=?6 AND id=?7",
                params![ev_start, ev_end, ev_kind, owner_id, home_id, agent_id, id],
            )?;
        }
        let triggers: Vec<String> = serde_json::from_str(&triggers_json).unwrap_or_default();
        super::fts::upsert_private_memory_full(
            &tx,
            rowid,
            &owner_id,
            &home_id,
            &agent_id,
            &text,
            &triggers,
            &memory_key,
            &ev_start,
            &ev_end,
        )?;
    }
    if !has_column(&tx, "public_threads", "device_id")? {
        tx.execute_batch("ALTER TABLE public_threads ADD COLUMN device_id TEXT NOT NULL DEFAULT '';")?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_public_threads_device ON public_threads(owner_id,home_id,device_id,last_activated_at_ms DESC) WHERE device_id != '';
         PRAGMA user_version = 21;",
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn ensure_v21_columns(c: &mut Connection) -> Result<()> {
    let tx = c.transaction()?;
    if table_exists(&tx, "public_threads")? && !has_column(&tx, "public_threads", "device_id")? {
        tx.execute_batch("ALTER TABLE public_threads ADD COLUMN device_id TEXT NOT NULL DEFAULT '';")?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_public_threads_device ON public_threads(owner_id,home_id,device_id,last_activated_at_ms DESC) WHERE device_id != '';",
    )?;
    tx.commit()?;
    Ok(())
}
