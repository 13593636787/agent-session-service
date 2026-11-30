use super::*;
use serde_json::json;
use std::collections::HashSet;

pub(super) fn queue(
    c: &Connection,
    s: &Scope,
    turn_id: &str,
    kind: &str,
    message_seq: i64,
) -> Result<()> {
    if kind == "memory" {
        let start:i64=c.query_row("SELECT coalesce(min(seq),0) FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,turn_id],|r|r.get(0))?;
        if start <= memory_barrier(c, s)? {
            return Ok(());
        }
    }
    let exists:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND kind=?6 AND message_seq=?7)",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,turn_id,kind,message_seq],|r|r.get(0))?;
    if exists {
        return Ok(());
    }
    let active: i64 = c.query_row(
        "SELECT count(*) FROM jobs WHERE state IN ('pending','running','dead')",
        [],
        |r| r.get(0),
    )?;
    if active >= MAX_JOBS {
        return Err(Error::Capacity);
    }
    super::scheduling::register(c, s, kind)?;
    let epoch = generation(c, s)?;
    let now = now_ms();
    c.execute("INSERT INTO jobs(owner_id,home_id,thread_id,agent_id,turn_id,kind,generation,created_at_ms,updated_at_ms,message_seq) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8,?9)",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,turn_id,kind,epoch,now,message_seq])?;
    Ok(())
}
pub(super) fn enqueue(c: &mut Connection, s: &Scope, id: &str) -> Result<Value> {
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
        <= if s.agent_id == MASTER_AGENT {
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
    queue(&tx, s, id, "memory", state.0)?;

    let state:String=tx.query_row("SELECT state FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND kind='memory' ORDER BY message_seq DESC LIMIT 1",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,id],|r|r.get(0))?;
    tx.commit()?;
    Ok(json!({"status":state}))
}
pub(super) fn claim(c: &mut Connection, kind: Option<&str>) -> Result<Option<JobSnapshot>> {
    let tx = c.transaction()?;
    let now = now_ms();
    super::scheduling::expire(&tx, now)?;
    let mut job = super::scheduling::select(&tx, kind, now)?;
    let Some(mut job) = job.take() else {
        tx.commit()?;
        return Ok(None);
    };
    job.attempts += 1;
    tx.execute("UPDATE jobs SET state='running',attempts=?1,lease_until_ms=?2,updated_at_ms=?3 WHERE id=?4",params![job.attempts,now+JOB_LEASE_MS,now,job.id])?;
    let barrier = if job.kind == "memory" {
        memory_barrier(&tx, &job.scope)?
    } else {
        0
    };
    let recent_turns = queries::recent_before(&tx, &job.scope, false, 4, job.message_seq)?
        .into_iter()
        .filter(|turn| {
            turn.messages.first().is_some_and(|m| m.seq > barrier)
                && turn
                    .messages
                    .last()
                    .is_some_and(|m| m.seq < job.message_seq)
        })
        .collect();
    let summary = if barrier > 0 {
        Summary::default()
    } else {
        queries::summary(&tx, &job.scope)?
    };
    let snapshot = JobSnapshot {
        dream: super::dream::page(&tx, &job)?,
        turn: event_turn(&tx, &job)?,
        recent_turns,
        summary,
        shared: if job.scope.agent_id == MASTER_AGENT {
            queries::shared(&tx, &job.scope)?
        } else {
            vec![]
        },
        private: if job.scope.agent_id != MASTER_AGENT {
            queries::private(&tx, &job.scope)?
        } else {
            MemorySnapshot::default()
        },
        job,
    };
    tx.commit()?;
    Ok(Some(snapshot))
}
/// User/non-final events must not observe messages appended after their own event.
fn event_turn(c: &Connection, job: &Job) -> Result<Turn> {
    let s = &job.scope;
    let message = c.query_row("SELECT seq,message_id,turn_id,ordinal,role,content,final_message,created_at_ms,memory_extracted FROM private_messages WHERE seq=?1 AND owner_id=?2 AND home_id=?3 AND thread_id=?4 AND agent_id=?5 AND turn_id=?6", params![job.message_seq,s.owner_id,s.home_id,s.thread_id,s.agent_id,job.turn_id], queries::row_message)?;
    if message.input.role == Role::Assistant && message.input.final_message {
        queries::turn(c, s, &job.turn_id)
    } else if job.kind == "memory" {
        Ok(Turn {
            turn_id: job.turn_id.clone(),
            completed_at_ms: message.created_at_ms,
            messages: vec![message],
        })
    } else {
        Err(Error::Invalid("summary_requires_final_message"))
    }
}

pub(super) fn finish(
    c: &mut Connection,
    snapshot: &JobSnapshot,
    update: MaintenanceUpdate,
) -> Result<()> {
    validate_update(snapshot, &update)?;
    let tx = c.transaction()?;
    let job = &snapshot.job;
    let s = &job.scope;
    let now = now_ms();
    let live:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=?1 AND state='running' AND generation=?2 AND attempts=?3 AND lease_until_ms>?4 AND owner_id=?5 AND home_id=?6 AND thread_id=?7 AND agent_id=?8 AND turn_id=?9 AND kind=?10 AND message_seq=?11)",params![job.id,job.generation,job.attempts,now,s.owner_id,s.home_id,s.thread_id,s.agent_id,job.turn_id,job.kind,job.message_seq],|r|r.get(0))?;
    if !live || generation(&tx, s)? != job.generation {
        return Err(Error::Conflict("stale_job"));
    }
    let stale_replay: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM dead_jobs d WHERE d.job_id=?1) AND EXISTS(SELECT 1 FROM maintenance_queues q WHERE q.owner_id=?2 AND q.home_id=?3 AND q.agent_id=?4 AND q.kind=?5 AND q.thread_key=CASE WHEN ?5!='summary' THEN '' ELSE ?6 END AND q.last_completed_seq>?7)", params![job.id,s.owner_id,s.home_id,s.agent_id,job.kind,s.thread_id,job.message_seq], |r| r.get(0))?;
    if stale_replay
        && (update.private.is_some() || !update.shared.is_empty() || update.summary.is_some())
    {
        return Err(Error::Conflict("stale_dead_replay_requires_review"));
    }
    for category in &update.shared {
        let revision:i64=tx.query_row("SELECT revision FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3",params![s.owner_id,s.home_id,category.category],|r|r.get(0)).optional()?.unwrap_or(0);
        if revision != category.expected_revision {
            return Err(Error::Conflict("revision_conflict"));
        }
        tx.execute("INSERT INTO shared_memories(owner_id,home_id,category,value_json,revision,updated_at_ms) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(owner_id,home_id,category) DO UPDATE SET value_json=excluded.value_json,revision=excluded.revision,updated_at_ms=excluded.updated_at_ms",params![s.owner_id,s.home_id,category.category,category.value.to_string(),revision+1,now])?;
        tx.execute("INSERT OR IGNORE INTO shared_sources(owner_id,home_id,category,thread_id) VALUES(?1,?2,?3,?4)",params![s.owner_id,s.home_id,category.category,s.thread_id])?;
    }
    if let Some(mut memory) = update.private {
        let current = queries::private(&tx, s)?;
        if current.revision != memory.revision {
            return Err(Error::Conflict("revision_conflict"));
        }
        crate::lifecycle::enforce_capacity(&mut memory);
        tx.execute(
            "DELETE FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![s.owner_id, s.home_id, s.agent_id],
        )?;
        for m in memory.entries {
            tx.execute("INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,usage_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",params![s.owner_id,s.home_id,s.agent_id,m.id,m.text,kind_str(&m.kind),m.created_at_ms,m.updated_at_ms,m.last_accessed_at_ms,m.source_thread_id,m.source_turn_id,m.user_asserted,m.evidence,serde_json::to_string(&m.usage)?])?;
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
        Some(end) => super::dream::commit(&tx, snapshot, end)?,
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
    if continued {
        tx.execute("UPDATE jobs SET state='dead' WHERE id=?1 AND EXISTS(SELECT 1 FROM dead_jobs WHERE job_id=?1)", [job.id])?;
        tx.execute(
            "UPDATE dead_jobs SET status='pending' WHERE job_id=?1",
            [job.id],
        )?;
    } else {
        tx.execute(
            "UPDATE dead_jobs SET status='resolved' WHERE job_id=?1",
            [job.id],
        )?;
    }
    if update.memory_extracted {
        for message in snapshot
            .turn
            .messages
            .iter()
            .filter(|m| m.input.role == Role::User && !m.memory_extracted)
        {
            tx.execute("UPDATE private_messages SET memory_extracted=1,memory_extracted_at_ms=?1 WHERE seq=?2 AND owner_id=?3 AND home_id=?4 AND thread_id=?5 AND agent_id=?6 AND turn_id=?7 AND role='user'", params![now,message.seq,s.owner_id,s.home_id,s.thread_id,s.agent_id,job.turn_id])?;
        }
    }
    let final_event = snapshot
        .turn
        .messages
        .iter()
        .any(|m| m.seq == job.message_seq && m.input.final_message);
    if !continued && job.kind != "dream" && (job.kind == "summary" || final_event) {
        let column = if job.kind == "memory" {
            "memory_done"
        } else {
            "summary_done"
        };
        tx.execute(&format!("UPDATE turns SET {column}=1 WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5"),params![s.owner_id,s.home_id,s.thread_id,s.agent_id,job.turn_id])?;
    }
    if job.kind == "memory" && final_event && s.agent_id != MASTER_AGENT {
        let pending:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind='dream' AND state='pending')", params![s.owner_id,s.home_id,s.agent_id],|r|r.get(0))?;
        if !pending {
            queue(&tx, s, &job.turn_id, "dream", job.message_seq)?;
        } else {
            tx.execute("UPDATE jobs SET dream_through_seq=NULL,thread_id=?4,turn_id=?5,message_seq=?6 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind='dream' AND state='pending' AND NOT EXISTS(SELECT 1 FROM jobs existing WHERE existing.owner_id=?1 AND existing.home_id=?2 AND existing.agent_id=?3 AND existing.thread_id=?4 AND existing.turn_id=?5 AND existing.kind='dream' AND existing.message_seq=?6 AND existing.id!=jobs.id)",params![s.owner_id,s.home_id,s.agent_id,s.thread_id,job.turn_id,job.message_seq])?;
        }
    }
    prune(&tx)?;
    tx.commit()?;
    tracing::info!(stage="maintenance_commit",job_id=job.id,message_seq=job.message_seq,
        kind=%job.kind,memory_extracted=update.memory_extracted,final_event,status="ok");
    Ok(())
}
fn validate_update(snapshot: &JobSnapshot, update: &MaintenanceUpdate) -> Result<()> {
    if update.dream_cursor.is_some()
        && (snapshot.job.kind != "dream" || snapshot.job.scope.agent_id == MASTER_AGENT)
    {
        return Err(Error::Invalid("invalid_dream_cursor"));
    }
    if (!update.shared.is_empty() && snapshot.job.scope.agent_id != MASTER_AGENT)
        || (update.private.is_some() && snapshot.job.scope.agent_id == MASTER_AGENT)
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
            || snapshot.job.scope.agent_id != MASTER_AGENT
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
    if update.shared.len() > 6 {
        return Err(Error::Invalid("invalid_shared_update"));
    }
    let mut categories = HashSet::new();
    for shared in &update.shared {
        if !categories.insert(&shared.category) || shared.value.to_string().len() > 16384 {
            return Err(Error::Invalid("invalid_shared_update"));
        }
        crate::shared::validate_category(&shared.category, &shared.value)?;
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
            if m.usage.access_count == 0
                || m.id.is_empty()
                || m.id.len() > 128
                || m.text.contains('\0')
                || m.evidence.contains('\0')
                || m.text.trim().is_empty()
                || m.text.len() > WINDOW_BYTES
                || !ids.insert(&m.id)
                || m.evidence.len() > 16384
                || m.source_thread_id.is_empty()
                || m.source_thread_id.len() > 256
                || m.source_turn_id.is_empty()
                || m.source_turn_id.len() > 128
                || m.created_at_ms < 0
                || m.updated_at_ms < m.created_at_ms
            {
                return Err(Error::Invalid("invalid_private_entry"));
            }
        }
    }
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
    c.execute("DELETE FROM jobs WHERE id IN (SELECT id FROM jobs WHERE state IN ('done','canceled') ORDER BY id DESC LIMIT -1 OFFSET ?1)",[MAX_FINISHED_JOBS])?;
    c.execute("DELETE FROM maintenance_queues WHERE NOT EXISTS(SELECT 1 FROM jobs j WHERE j.owner_id=maintenance_queues.owner_id AND j.home_id=maintenance_queues.home_id AND j.agent_id=maintenance_queues.agent_id AND j.kind=maintenance_queues.kind AND (j.kind!='summary' OR j.thread_id=maintenance_queues.thread_key))", [])?;
    Ok(())
}

fn memory_barrier(c: &Connection, s: &Scope) -> Result<i64> {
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
    Ok(if s.agent_id == MASTER_AGENT {
        shared
    } else {
        private
    })
}

pub(super) fn retry(c: &mut Connection, s: &Scope, kind: &str, turn_id: &str) -> Result<Value> {
    let tx = c.transaction()?;
    let state=tx.query_row("SELECT id,state FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND kind=?6 ORDER BY CASE WHEN state IN ('pending','running','dead','canceled') THEN 0 ELSE 1 END,message_seq LIMIT 1",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,turn_id,kind],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).optional()?.ok_or(Error::NotFound)?;
    if state.1 == "canceled" {
        return Err(Error::Conflict("job_revoked"));
    }
    if state.1 == "dead" {
        return Err(Error::Conflict("human_review_required"));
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
