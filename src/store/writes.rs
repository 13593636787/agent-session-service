use super::*;
use serde_json::json;

pub(super) fn append(c: &mut Connection, s: &Scope, m: &MessageInput) -> Result<Value> {
    let tx = c.transaction()?;
    let previous=tx.query_row("SELECT seq,message_id,turn_id,ordinal,role,content,final_message,created_at_ms,memory_extracted FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND (message_id=?5 OR (turn_id=?6 AND ordinal=?7))",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,m.message_id,m.turn_id,m.ordinal],queries::row_message).optional()?;
    if let Some(old) = previous {
        if old.input == *m {
            return Ok(
                json!({"message_seq":old.seq,"duplicate":true,"completed":m.final_message,"memory_extracted":old.memory_extracted}),
            );
        }
        return Err(Error::Conflict("idempotency_conflict"));
    }
    let count: i64 = tx.query_row("SELECT count(*) FROM private_messages", [], |r| r.get(0))?;
    if count >= MAX_MESSAGES {
        return Err(Error::Capacity);
    }
    ensure_owner(&tx, s)?;
    let state=tx.query_row("SELECT next_ordinal,completed_at_ms FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,m.turn_id],|r|Ok((r.get::<_,u32>(0)?,r.get::<_,Option<i64>>(1)?))).optional()?;
    match state {
        Some((_, Some(_))) => return Err(Error::Conflict("turn_completed")),
        Some((ordinal, None)) if ordinal != m.ordinal => {
            return Err(Error::Conflict("message_out_of_order"))
        }
        None if m.ordinal != 0 || m.role != Role::User => {
            return Err(Error::Conflict("turn_must_start_with_user"))
        }
        _ => {}
    }
    let bytes:i64=tx.query_row("SELECT coalesce(sum(length(CAST(content AS BLOB))),0) FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,m.turn_id],|r|r.get(0))?;
    if bytes + m.content.len() as i64 > 65536 {
        return Err(Error::Capacity);
    }
    let now = now_ms();
    tx.execute("INSERT OR IGNORE INTO turns(owner_id,home_id,thread_id,agent_id,turn_id,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6)",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,m.turn_id,now])?;
    tx.execute("INSERT INTO private_messages(owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,content,content_folded,final_message,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,m.turn_id,m.message_id,m.ordinal,role_str(&m.role),m.content,m.content.to_lowercase(),m.final_message,now])?;
    let seq = tx.last_insert_rowid();
    tx.execute("UPDATE turns SET last_seq=?1,next_ordinal=?2,completed_at_ms=?3 WHERE owner_id=?4 AND home_id=?5 AND thread_id=?6 AND agent_id=?7 AND turn_id=?8",params![seq,m.ordinal+1,if m.final_message{Some(now)}else{None},s.owner_id,s.home_id,s.thread_id,s.agent_id,m.turn_id])?;
    if s.agent_id == MASTER_AGENT && m.role != Role::Tool {
        tx.execute("INSERT INTO public_messages SELECT seq,owner_id,home_id,thread_id,turn_id,message_id,ordinal,role,content,final_message,created_at_ms FROM private_messages WHERE seq=?1",[seq])?;
    }
    if m.role != Role::Tool {
        maintenance::queue(&tx, s, &m.turn_id, "memory", seq)?;
    }
    if m.final_message && s.agent_id == MASTER_AGENT {
        maintenance::queue(&tx, s, &m.turn_id, "summary", seq)?;
    }
    tx.commit()?;
    Ok(
        json!({"message_seq":seq,"duplicate":false,"completed":m.final_message,"memory_extracted":false}),
    )
}
pub(super) fn delete_thread(c: &mut Connection, s: &Scope) -> Result<()> {
    let tx = c.transaction()?;
    ensure_owner(&tx, s)?;
    // A thread owns dialogue and pending work, never long-term memories.
    // Revoke in-flight snapshots that may have read the deleted public dialogue.
    tx.execute(
        "UPDATE owner_state SET generation=generation+1 WHERE owner_id=?1 AND home_id=?2",
        params![s.owner_id, s.home_id],
    )?;
    tx.execute(
        "DELETE FROM summaries WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
        params![s.owner_id, s.home_id, s.thread_id],
    )?;
    tx.execute(
        "DELETE FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
        params![s.owner_id, s.home_id, s.thread_id],
    )?;
    // These optional provenance indexes are not memory ownership. Entry-level
    // source IDs remain for audit, even when the original dialogue is gone.
    for table in ["shared_sources", "private_sources"] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3"),
            params![s.owner_id, s.home_id, s.thread_id],
        )?;
    }
    invalidate_remaining(&tx, s)?;
    maintenance::prune(&tx)?;
    tx.commit()?;
    Ok(())
}
pub(super) fn clear_memory(c: &mut Connection, s: &Scope, shared: bool) -> Result<()> {
    let tx = c.transaction()?;
    ensure_owner(&tx, s)?;
    let barrier: i64 = tx.query_row(
        "SELECT coalesce(max(seq),0) FROM private_messages",
        [],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE owner_state SET generation=generation+1 WHERE owner_id=?1 AND home_id=?2",
        params![s.owner_id, s.home_id],
    )?;
    if shared {
        tx.execute(
            "UPDATE owner_state SET shared_barrier=?1 WHERE owner_id=?2 AND home_id=?3",
            params![barrier, s.owner_id, s.home_id],
        )?;
        tx.execute(
            "DELETE FROM shared_memories WHERE owner_id=?1 AND home_id=?2",
            params![s.owner_id, s.home_id],
        )?;
        tx.execute("UPDATE jobs SET state='canceled',updated_at_ms=?1 WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4 AND kind IN ('memory','dream') AND state IN ('pending','running','dead')",params![now_ms(),s.owner_id,s.home_id,MASTER_AGENT])?;
    } else {
        tx.execute("UPDATE private_state SET revision=revision+1,changes=0,barrier=?1,dream_cursor=max(dream_cursor,?1) WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4",params![barrier,s.owner_id,s.home_id,s.agent_id])?;
        tx.execute(
            "DELETE FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![s.owner_id, s.home_id, s.agent_id],
        )?;
        tx.execute(
            "DELETE FROM private_sources WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![s.owner_id, s.home_id, s.agent_id],
        )?;
        tx.execute("UPDATE jobs SET state='canceled',updated_at_ms=?1 WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4 AND kind IN ('memory','dream') AND state IN ('pending','running','dead')",params![now_ms(),s.owner_id,s.home_id,s.agent_id])?;
    }
    invalidate_remaining(&tx, s)?;
    maintenance::prune(&tx)?;
    tx.commit()?;
    Ok(())
}
fn invalidate_remaining(c: &Connection, s: &Scope) -> Result<()> {
    let epoch = generation(c, s)?;
    // Surviving work is retried from a fresh snapshot. A prior lease cannot commit.
    c.execute("UPDATE dead_jobs SET status='pending' WHERE status='retrying' AND job_id IN (SELECT id FROM jobs WHERE owner_id=?1 AND home_id=?2 AND state='running')",params![s.owner_id,s.home_id])?;
    c.execute("UPDATE jobs SET generation=?1,state=CASE WHEN EXISTS(SELECT 1 FROM dead_jobs d WHERE d.job_id=jobs.id) THEN 'dead' ELSE 'pending' END,attempts=0,lease_until_ms=0,next_at_ms=0 WHERE owner_id=?2 AND home_id=?3 AND state IN ('pending','running','dead')",params![epoch,s.owner_id,s.home_id])?;
    Ok(())
}

pub(super) fn purge_owner(c: &mut Connection, s: &Scope) -> Result<()> {
    let tx = c.transaction()?;
    ensure_owner(&tx, s)?;
    let barrier: i64 = tx.query_row(
        "SELECT coalesce(max(seq),0) FROM private_messages",
        [],
        |r| r.get(0),
    )?;
    tx.execute("UPDATE owner_state SET generation=generation+1,shared_barrier=?1 WHERE owner_id=?2 AND home_id=?3",params![barrier,s.owner_id,s.home_id])?;
    for table in [
        "turns",
        "summaries",
        "shared_memories",
        "private_memories",
        "private_sources",
        "private_state",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE owner_id=?1 AND home_id=?2"),
            params![s.owner_id, s.home_id],
        )?;
    }
    tx.commit()?;
    Ok(())
}
