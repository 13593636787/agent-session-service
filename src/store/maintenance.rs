use super::*;
use serde_json::json;
use std::collections::HashSet;

pub(super) fn queue(
    c: &Connection,
    s: &Scope,
    turn_id: &str,
    kind: &str,
    message_seq: i64,
    public_writer: bool,
) -> Result<()> {
    if kind == "memory" {
        let start:i64=c.query_row("SELECT coalesce(min(seq),0) FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,turn_id],|r|r.get(0))?;
        if start <= memory_barrier(c, s, public_writer)? {
            return Ok(());
        }
    }
    let exists:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND kind=?6 AND message_seq=?7)",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,turn_id,kind,message_seq],|r|r.get(0))?;
    if exists {
        return Ok(());
    }
    let active: i64 = c.query_row(
        "SELECT count(*) FROM jobs WHERE state IN ('pending','running')",
        [],
        |r| r.get(0),
    )?;
    if active >= MAX_JOBS {
        let overflow = active - MAX_JOBS + 1;
        let now = now_ms();
        let evicted = c.execute(
            "UPDATE jobs SET state='canceled',lease_until_ms=0,last_error='queue_evicted',updated_at_ms=?1
             WHERE id IN (
                 SELECT id FROM jobs WHERE state='pending' ORDER BY created_at_ms ASC, id ASC LIMIT ?2
             )",
            params![now, overflow],
        )?;
        if evicted > 0 {
            tracing::warn!(stage = "queue_evicted", scope = "global", evicted);
        }
        let remaining: i64 = c.query_row(
            "SELECT count(*) FROM jobs WHERE state IN ('pending','running')",
            [],
            |r| r.get(0),
        )?;
        if remaining >= MAX_JOBS {
            return Ok(());
        }
    }
    if !super::scheduling::register(c, s, kind)? {
        return Ok(());
    }
    let epoch = generation(c, s)?;
    let now = now_ms();
    c.execute("INSERT INTO jobs(owner_id,home_id,thread_id,agent_id,turn_id,kind,generation,created_at_ms,updated_at_ms,message_seq) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8,?9)",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,turn_id,kind,epoch,now,message_seq])?;
    Ok(())
}
pub(super) fn enqueue(
    c: &mut Connection,
    s: &Scope,
    id: &str,
    public_writer: bool,
) -> Result<Value> {
    let tx = c.transaction()?;
    ensure_owner(&tx, s)?;
    let state=tx.query_row("SELECT last_seq,memory_done,completed_at_ms FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,bool>(1)?,r.get::<_,Option<i64>>(2)?))).optional()?.ok_or(Error::NotFound)?;
    if state.2.is_none() {
        return Err(Error::Conflict("turn_incomplete"));
    }
    let shared_barrier: i64 = tx.query_row(
        "SELECT shared_barrier FROM owner_state WHERE owner_id=?1 AND home_id=?2",
        params![s.owner_id, s.home_id],
        |r| r.get(0),
    )?;
    let private_barrier: i64 = tx.query_row(
        "SELECT barrier FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
        params![s.owner_id, s.home_id, s.agent_id],
        |r| r.get(0),
    )?;
    let first_seq:i64=tx.query_row("SELECT coalesce(min(seq),0) FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,id],|r|r.get(0))?;
    if first_seq
        <= if public_writer {
            shared_barrier
        } else {
            private_barrier
        }
    {
        return Err(Error::Conflict("memory_extraction_revoked"));
    }
    if state.1 {
        return Ok(json!({"status":"complete"}));
    }
    queue(&tx, s, id, "memory", state.0, public_writer)?;

    let state:String=tx.query_row("SELECT state FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND kind='memory' ORDER BY message_seq DESC LIMIT 1",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,id],|r|r.get(0))?;
    tx.commit()?;
    Ok(json!({"status":state}))
}
pub(super) fn claim(
    c: &mut Connection,
    kind: Option<&str>,
    public_agent_id: &str,
    dream_enabled: bool,
) -> Result<Option<JobSnapshot>> {
    let now = now_ms();
    let job = {
        let tx = c.transaction()?;
        super::scheduling::expire(&tx, now)?;
        let mut selected = super::scheduling::select(&tx, kind, dream_enabled, now)?;
        let Some(mut job) = selected.take() else {
            tx.commit()?;
            return Ok(None);
        };
        job.attempts += 1;
        tx.execute(
            "UPDATE jobs SET state='running',attempts=?1,lease_until_ms=?2,updated_at_ms=?3 WHERE id=?4",
            params![job.attempts, now + JOB_LEASE_MS, now, job.id],
        )?;
        tx.commit()?;
        job
    };
    let snapshot_result: Result<JobSnapshot> = (|| {
        let tx = c.transaction()?;
        let public_writer = job.scope.agent_id == public_agent_id;
        let barrier = if job.kind == "memory" {
            memory_barrier(&tx, &job.scope, public_writer)?
        } else {
            0
        };
        let turn = event_turn(&tx, &job)?;
        let before_seq = turn.messages.first().map_or(job.message_seq, |m| m.seq);
        let recent_turns = queries::recent_before(&tx, &job.scope, false, 4, before_seq)?
            .into_iter()
            .filter(|turn| {
                turn.messages.first().is_some_and(|m| m.seq > barrier)
                    && turn
                        .messages
                        .last()
                        .is_some_and(|m| m.seq < before_seq)
            })
            .collect();
        let summary = if barrier > 0 {
            Summary::default()
        } else {
            queries::summary(&tx, &job.scope)?
        };
        let snapshot = JobSnapshot {
            dream: super::dream::page(&tx, &job, public_agent_id)?,
            turn,
            recent_turns,
            summary,
            shared: if public_writer {
                queries::shared_snapshot(&tx, &job.scope)?
            } else {
                vec![]
            },
            private: if !public_writer {
                queries::private(&tx, &job.scope)?
            } else {
                MemorySnapshot::default()
            },
            job: job.clone(),
        };
        tx.commit()?;
        Ok(snapshot)
    })();
    match snapshot_result {
        Ok(snapshot) => Ok(Some(snapshot)),
        Err(error) => {
            if let Ok(tx) = c.transaction() {
                let code = error.to_string();
                let _ = super::scheduling::fail(&tx, &job, &code, now_ms());
                let _ = prune(&tx);
                let _ = tx.commit();
            }
            Err(error)
        }
    }
}
/// User events observe only themselves; assistant events assemble the turn from
/// the most recent preceding user message (head) through this assistant message (tail).
fn event_turn(c: &Connection, job: &Job) -> Result<Turn> {
    let s = &job.scope;
    let message = c.query_row(
        "SELECT seq,message_id,turn_id,ordinal,role,content,lang,final_message,created_at_ms,memory_extracted
         FROM private_messages
         WHERE seq=?1 AND owner_id=?2 AND home_id=?3 AND thread_id=?4 AND agent_id=?5",
        params![job.message_seq, s.owner_id, s.home_id, s.thread_id, s.agent_id],
        queries::row_message,
    )?;
    if message.input.role == Role::Assistant {
        queries::turn_by_tail(c, s, message.seq)
    } else if job.kind == "memory" {
        Ok(Turn {
            turn_id: message.input.turn_id.clone(),
            completed_at_ms: message.created_at_ms,
            messages: vec![message],
        })
    } else {
        Err(Error::Invalid("summary_requires_assistant_message"))
    }
}

pub(super) fn finish(
    c: &mut Connection,
    snapshot: &JobSnapshot,
    mut update: MaintenanceUpdate,
    public_agent_id: &str,
    dream_enabled: bool,
) -> Result<()> {
    let mut normalized_shared = Vec::new();
    for shared in update.shared {
        if shared.operation != crate::shared::Operation::Delete {
            if let Some(items) = shared.value.as_array() {
                for (index, item) in items.iter().enumerate() {
                    let mut expanded = shared.clone();
                    expanded.id = format!("c{index}");
                    expanded.value = item.clone();
                    normalized_shared.push(expanded);
                }
                continue;
            }
        }
        normalized_shared.push(shared);
    }
    update.shared = normalized_shared;
    for shared in &mut update.shared {
        if shared.operation == crate::shared::Operation::Delete {
            shared.value = json!({});
        } else {
            crate::shared::canonicalize_item_value(&mut shared.category, &mut shared.value)?;
        }
    }
    let public_writer = snapshot.job.scope.agent_id == public_agent_id;
    validate_update(snapshot, &update, public_writer)?;
    let tx = c.transaction()?;
    let job = &snapshot.job;
    let s = &job.scope;
    let now = now_ms();
    let live:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=?1 AND state='running' AND generation=?2 AND attempts=?3 AND lease_until_ms>?4 AND owner_id=?5 AND home_id=?6 AND thread_id=?7 AND agent_id=?8 AND turn_id=?9 AND kind=?10 AND message_seq=?11)",params![job.id,job.generation,job.attempts,now,s.owner_id,s.home_id,s.thread_id,s.agent_id,job.turn_id,job.kind,job.message_seq],|r|r.get(0))?;
    if !live || generation(&tx, s)? != job.generation {
        return Err(Error::Conflict("stale_job"));
    }
    let mut revisions = std::collections::BTreeMap::<String, i64>::new();
    for change in &update.shared {
        let revision = *revisions.entry(change.category.clone()).or_insert_with(|| {
            tx.query_row(
                "SELECT revision FROM shared_category_state WHERE owner_id=?1 AND home_id=?2 AND category=?3",
                params![s.owner_id, s.home_id, change.category],
                |r| r.get(0),
            ).optional().unwrap_or(None).unwrap_or(0)
        });
        if revision != change.expected_revision {
            return Err(Error::Conflict("revision_conflict"));
        }
    }
    for change in &update.shared {
        let revision = revisions[&change.category];
        let effective_id = if change.operation != crate::shared::Operation::Delete
            && change.id.is_empty()
        {
            let mut index = 0_u32;
            loop {
                let candidate = format!("c{index}");
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4)",
                    params![s.owner_id, s.home_id, change.category, candidate],
                    |r| r.get(0),
                )?;
                if !exists {
                    break candidate;
                }
                index = index.saturating_add(1);
                if index > 10_000 {
                    return Err(Error::Capacity);
                }
            }
        } else {
            change.id.clone()
        };
        if change.operation == crate::shared::Operation::Delete {
            let category: Option<String> = tx
                .query_row(
                    "SELECT category FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4",
                    params![s.owner_id, s.home_id, change.category, effective_id],
                    |r| r.get(0),
                )
                .optional()?;
            if category.as_deref() != Some(change.category.as_str()) {
                return Err(Error::Invalid("unknown_shared_memory_id"));
            }
            tx.execute(
                "DELETE FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4",
                params![s.owner_id, s.home_id, change.category, effective_id],
            )?;
        } else {
            let existing_category: Option<String> = tx
                .query_row(
                    "SELECT category FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4",
                    params![s.owner_id, s.home_id, change.category, effective_id],
                    |r| r.get(0),
                )
                .optional()?;
            if existing_category.is_some_and(|category| category != change.category) {
                return Err(Error::Invalid("shared_memory_id_category_mismatch"));
            }
            tx.execute(
                "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
                 ON CONFLICT(owner_id,home_id,category,id) DO UPDATE SET value_json=excluded.value_json,revision=excluded.revision,updated_at_ms=excluded.updated_at_ms",
                params![s.owner_id, s.home_id, effective_id, change.category, change.value.to_string(), date_string_from_ms(now), revision + 1, now],
            )?;
        }
    }
    for (category, revision) in &revisions {
        tx.execute(
            "INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms)
             VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(owner_id,home_id,category) DO UPDATE SET revision=excluded.revision,updated_at_ms=excluded.updated_at_ms",
            params![s.owner_id, s.home_id, category, revision + 1, now],
        )?;
        tx.execute("INSERT OR IGNORE INTO shared_sources(owner_id,home_id,category,thread_id) VALUES(?1,?2,?3,?4)",params![s.owner_id,s.home_id,category,s.thread_id])?;
    }
    if let Some(mut memory) = update.private {
        let current = queries::private(&tx, s)?;
        if current.revision != memory.revision {
            return Err(Error::Conflict("revision_conflict"));
        }
        let current_by_id: std::collections::HashMap<&str, &MemoryEntry> = current
            .entries
            .iter()
            .map(|e| (e.id.as_str(), e))
            .collect();
        let snap_by_id: std::collections::HashMap<&str, &MemoryEntry> = snapshot
            .private
            .entries
            .iter()
            .map(|e| (e.id.as_str(), e))
            .collect();
        // Preserve fresher recall statistics written by concurrent `touch()` calls.
        for m in &mut memory.entries {
            if let Some(live) = current_by_id.get(m.id.as_str()) {
                m.usage.recall_count = m.usage.recall_count.max(live.usage.recall_count);
                m.usage.access_count = m.usage.access_count.max(live.usage.access_count);
                m.last_accessed_at_ms = m.last_accessed_at_ms.max(live.last_accessed_at_ms);
                if live.usage.last_recalled_at_ms > m.usage.last_recalled_at_ms {
                    m.usage.last_recalled_at_ms = live.usage.last_recalled_at_ms;
                }
            }
        }
        // Protect entries recalled after this snapshot was taken from being dropped by stale work.
        let surviving_ids: HashSet<String> = memory.entries.iter().map(|m| m.id.clone()).collect();
        for live in &current.entries {
            if !surviving_ids.contains(&live.id) {
                let recalled_since_snapshot = snap_by_id.get(live.id.as_str()).is_some_and(|old| {
                    live.usage.recall_count > old.usage.recall_count
                        || live.usage.last_recalled_at_ms > old.usage.last_recalled_at_ms
                });
                if recalled_since_snapshot {
                    memory.entries.push(live.clone());
                }
            }
        }
        crate::lifecycle::enforce_capacity(&mut memory);
        tx.execute(
            "DELETE FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![s.owner_id, s.home_id, s.agent_id],
        )?;
        for m in memory.entries {
            tx.execute("INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",params![s.owner_id,s.home_id,s.agent_id,m.id,m.text,kind_str(&m.kind),m.created_at_ms,m.create_time,m.validity_date,m.updated_at_ms,m.last_accessed_at_ms,m.source_thread_id,m.source_turn_id,m.user_asserted,m.evidence,serde_json::to_string(&m.recall_triggers)?,serde_json::to_string(&m.usage)?])?;
        }
        tx.execute("INSERT OR IGNORE INTO private_sources(owner_id,home_id,agent_id,thread_id) VALUES(?1,?2,?3,?4)",params![s.owner_id,s.home_id,s.agent_id,s.thread_id])?;
        tx.execute("UPDATE private_state SET revision=revision+1,changes=?1 WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4",params![memory.changes_since_review,s.owner_id,s.home_id,s.agent_id])?;
    }
    if let Some(summary) = update.summary {
        let current = queries::summary(&tx, s)?;
        if current.revision != summary.revision {
            return Err(Error::Conflict("revision_conflict"));
        }
        tx.execute("INSERT INTO summaries(owner_id,home_id,thread_id,text,through_seq,revision,updated_at_ms,document_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(owner_id,home_id,thread_id) DO UPDATE SET text=excluded.text,through_seq=excluded.through_seq,revision=excluded.revision,updated_at_ms=excluded.updated_at_ms,document_json=excluded.document_json",params![s.owner_id,s.home_id,s.thread_id,summary.text,summary.through_seq,current.revision+1,now,serde_json::to_string(&summary.document)?])?;
    }
    let continued = match update.dream_cursor {
        Some(end) => super::dream::commit(&tx, snapshot, end, public_writer)?,
        None => false,
    };
    if continued {
        tx.execute("UPDATE jobs SET state='pending',attempts=0,lease_until_ms=0,next_at_ms=0,updated_at_ms=?1,last_error=NULL WHERE id=?2",params![now,job.id])?;
    } else {
        tx.execute("UPDATE jobs SET state='done',lease_until_ms=0,updated_at_ms=?1,last_error=NULL WHERE id=?2",params![now,job.id])?;
    }
    if !continued {
        tx.execute("UPDATE maintenance_queues SET last_completed_seq=max(last_completed_seq,?1) WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4 AND kind=?5 AND thread_key=?6",params![job.message_seq,s.owner_id,s.home_id,s.agent_id,job.kind,if job.kind!="summary"{""}else{s.thread_id.as_str()}])?;
    }
    if update.memory_extracted {
        for message in snapshot
            .turn
            .messages
            .iter()
            .filter(|m| m.input.role == Role::User && !m.memory_extracted)
        {
            tx.execute(
                "UPDATE private_messages SET memory_extracted=1,memory_extracted_at_ms=?1 WHERE seq=?2 AND owner_id=?3 AND home_id=?4 AND thread_id=?5 AND agent_id=?6 AND role='user'",
                params![now, message.seq, s.owner_id, s.home_id, s.thread_id, s.agent_id],
            )?;
        }
    }
    let final_event = snapshot
        .turn
        .messages
        .iter()
        .any(|m| m.seq == job.message_seq && m.input.role == Role::Assistant);
    if !continued && job.kind != "dream" && (job.kind == "summary" || final_event) {
        let column = if job.kind == "memory" {
            "memory_done"
        } else {
            "summary_done"
        };
        tx.execute(&format!("UPDATE turns SET {column}=1 WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5"),params![s.owner_id,s.home_id,s.thread_id,s.agent_id,job.turn_id])?;
    }
    if dream_enabled && job.kind == "memory" && final_event && !public_writer {
        let changes: u32 = tx.query_row(
            "SELECT changes FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![s.owner_id, s.home_id, s.agent_id],
            |r| r.get(0),
        )?;
        let pending:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind='dream' AND state='pending')", params![s.owner_id,s.home_id,s.agent_id],|r|r.get(0))?;
        if !pending && changes >= DREAM_CHANGE_THRESHOLD {
            if let Err(error) = queue(&tx, s, &job.turn_id, "dream", job.message_seq, false) {
                tracing::warn!(
                    stage = "dream_enqueue",
                    job_id = job.id,
                    code = %error,
                    "skipping dream enqueue after memory commit"
                );
            }
        } else if pending {
            tx.execute("UPDATE jobs SET dream_through_seq=NULL,thread_id=?4,turn_id=?5,message_seq=?6 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind='dream' AND state='pending' AND NOT EXISTS(SELECT 1 FROM jobs existing WHERE existing.owner_id=?1 AND existing.home_id=?2 AND existing.agent_id=?3 AND existing.thread_id=?4 AND existing.turn_id=?5 AND existing.kind='dream' AND existing.message_seq=?6 AND existing.id!=jobs.id)",params![s.owner_id,s.home_id,s.agent_id,s.thread_id,job.turn_id,job.message_seq])?;
        }
    }
    prune(&tx)?;
    tx.commit()?;
    tracing::info!(stage="maintenance_commit",job_id=job.id,message_seq=job.message_seq,
        kind=%job.kind,memory_extracted=update.memory_extracted,final_event,status="ok");
    Ok(())
}
fn validate_update(
    snapshot: &JobSnapshot,
    update: &MaintenanceUpdate,
    public_writer: bool,
) -> Result<()> {
    if update.dream_cursor.is_some() && (snapshot.job.kind != "dream" || public_writer) {
        return Err(Error::Invalid("invalid_dream_cursor"));
    }
    if (!update.shared.is_empty() && !public_writer) || (update.private.is_some() && public_writer)
    {
        return Err(Error::Invalid("memory_route_mismatch"));
    }
    if update.memory_extracted
        && (snapshot.job.kind != "memory"
            || !snapshot
                .turn
                .messages
                .iter()
                .any(|m| m.input.role == Role::User && !m.memory_extracted)
            || !crate::lifecycle::memory_content_changed(snapshot, update))
    {
        return Err(Error::Invalid("invalid_extraction_marker"));
    }
    if snapshot.job.kind == "summary" {
        if !update.shared.is_empty()
            || update.summary.is_none()
            || update.private.is_some()
            || !public_writer
        {
            return Err(Error::Invalid("invalid_summary_update"));
        }
    } else if update.summary.is_some() {
        return Err(Error::Invalid("invalid_memory_update"));
    }
    if let Some(summary) = &update.summary {
        crate::notes::validate_summary(summary)?;
        let last = snapshot
            .turn
            .messages
            .iter()
            .map(|m| m.seq)
            .max()
            .unwrap_or(0);
        if summary.text.contains('\0')
            || summary.text.len() > NOTE_STORAGE_BYTES
            || summary.through_seq != last
            || summary.through_seq < snapshot.summary.through_seq
            || summary.revision != snapshot.summary.revision
        {
            return Err(Error::Invalid("invalid_summary"));
        }
    }
    if update.shared.len() > 16 {
        return Err(Error::Invalid("invalid_shared_update"));
    }
    let mut operations = HashSet::new();
    for shared in &update.shared {
        if !crate::shared::CATEGORIES.contains(&shared.category.as_str())
            || shared.id.len() > 128
            || !operations.insert((&shared.category, &shared.id, &shared.operation))
            || shared.value.to_string().len() > 16384
        {
            return Err(Error::Invalid("invalid_shared_update"));
        }
        if shared.operation != crate::shared::Operation::Delete {
            crate::shared::validate_category(&shared.category, &shared.value)?;
        } else if shared.id.is_empty() {
            return Err(Error::Invalid("invalid_shared_delete"));
        }
    }
    if let Some(memory) = &update.private {
        if memory
            .entries
            .iter()
            .map(|m| m.evidence.len())
            .sum::<usize>()
            > MEMORY_ITEMS * 16384
            || memory.entries.len() > MEMORY_ITEMS
            || memory.revision != snapshot.private.revision
        {
            return Err(Error::Invalid("invalid_private_window"));
        }
        let mut ids = HashSet::new();
        for m in &memory.entries {
            let cleaned_triggers = crate::retrieval::sanitize_triggers(&m.text, &m.recall_triggers);
            if m.usage.access_count == 0
                || m.id.is_empty()
                || m.id.len() > 128
                || m.text.contains('\0')
                || m.evidence.contains('\0')
                || m.text.trim().is_empty()
                || !ids.insert(&m.id)
                || m.evidence.len() > 16384
                || m.recall_triggers.len() > crate::contract::RECALL_TRIGGER_ITEMS
                || crate::contract::memory_trigger_bytes(m) > crate::contract::RECALL_TRIGGER_BYTES
                || m.recall_triggers
                    .iter()
                    .any(|t| t.len() > crate::contract::RECALL_TRIGGER_TEXT_BYTES)
                || cleaned_triggers != m.recall_triggers
                || m.source_thread_id.is_empty()
                || m.source_thread_id.len() > 256
                || m.source_turn_id.is_empty()
                || m.source_turn_id.len() > 128
                || m.created_at_ms < 0
                || chrono::NaiveDate::parse_from_str(&m.create_time, "%Y/%m/%d").is_err()
                || (!m.validity_date.is_empty()
                    && chrono::NaiveDate::parse_from_str(&m.validity_date, "%Y/%m/%d").is_err())
                || m.updated_at_ms < m.created_at_ms
            {
                return Err(Error::Invalid("invalid_private_entry"));
            }
        }
    }
    Ok(())
}
pub(super) fn release(c: &mut Connection, job: &Job) -> Result<()> {
    let tx = c.transaction()?;
    super::scheduling::release(&tx, job, now_ms())?;
    tx.commit()?;
    Ok(())
}
pub(super) fn fail(c: &mut Connection, job: &Job, code: &str) -> Result<()> {
    let tx = c.transaction()?;
    super::scheduling::fail(&tx, job, code, now_ms())?;
    prune(&tx)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn prune(c: &Connection) -> Result<()> {
    c.execute("DELETE FROM jobs WHERE id IN (SELECT id FROM jobs WHERE state IN ('done','canceled','dead') ORDER BY id DESC LIMIT -1 OFFSET ?1)",[MAX_FINISHED_JOBS])?;
    c.execute("DELETE FROM maintenance_queues WHERE NOT EXISTS(SELECT 1 FROM jobs j WHERE j.owner_id=maintenance_queues.owner_id AND j.home_id=maintenance_queues.home_id AND j.agent_id=maintenance_queues.agent_id AND j.kind=maintenance_queues.kind AND (j.kind!='summary' OR j.thread_id=maintenance_queues.thread_key))", [])?;
    Ok(())
}

fn memory_barrier(c: &Connection, s: &Scope, public_writer: bool) -> Result<i64> {
    let shared: i64 = c
        .query_row(
            "SELECT shared_barrier FROM owner_state WHERE owner_id=?1 AND home_id=?2",
            params![s.owner_id, s.home_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let private: i64 = c
        .query_row(
            "SELECT barrier FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![s.owner_id, s.home_id, s.agent_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    Ok(if public_writer { shared } else { private })
}

pub(super) fn retry(c: &mut Connection, s: &Scope, kind: &str, turn_id: &str) -> Result<Value> {
    let tx = c.transaction()?;
    let state=tx.query_row("SELECT id,state FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND kind=?6 ORDER BY CASE WHEN state IN ('pending','running','dead','canceled') THEN 0 ELSE 1 END,message_seq LIMIT 1",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,turn_id,kind],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).optional()?.ok_or(Error::NotFound)?;
    if state.1 == "canceled" || state.1 == "dead" {
        return Err(Error::Conflict("job_revoked"));
    }
    let status = state.1.as_str();
    let result = json!({"status":status});
    tx.commit()?;
    Ok(result)
}

/// Preserve legacy text and usage; normalize the new item capacity once.
pub(super) fn normalize_capacity(c: &Connection) -> Result<()> {
    let scopes = {
        let mut stmt =
            c.prepare("SELECT DISTINCT owner_id,home_id,agent_id FROM private_memories")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Scope {
                    owner_id: r.get(0)?,
                    home_id: r.get(1)?,
                    agent_id: r.get(2)?,
                    thread_id: "migration".into(),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    for s in scopes {
        let mut memory = queries::private(c, &s)?;
        let ids = memory
            .entries
            .iter()
            .map(|m| m.id.clone())
            .collect::<Vec<_>>();
        crate::memory::enforce_capacity(&mut memory);
        for id in ids {
            if !memory.entries.iter().any(|m| m.id == id) {
                c.execute("DELETE FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id=?4",params![s.owner_id,s.home_id,s.agent_id,id])?;
            }
        }
        c.execute("UPDATE private_state SET revision=revision+1 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",params![s.owner_id,s.home_id,s.agent_id])?;
    }
    Ok(())
}
