use super::*;
use serde_json::json;

pub(super) fn append(
    c: &mut Connection,
    s: &Scope,
    m: &MessageInput,
    public_writer: bool,
) -> Result<Value> {
    let tx = c.transaction()?;
    let is_turn_end = m.role == Role::Assistant;
    let previous = tx
        .query_row(
            "SELECT seq,message_id,turn_id,ordinal,role,content,lang,final_message,created_at_ms,memory_extracted
             FROM private_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND message_id=?5",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, m.message_id],
            queries::row_message,
        )
        .optional()?;
    if let Some(old) = previous {
        if old.input.turn_id == m.turn_id
            && old.input.role == m.role
            && old.input.content == m.content
            && old.input.lang == m.lang
        {
            return Ok(json!({
                "message_seq": old.seq,
                "duplicate": true,
                "completed": is_turn_end,
                "memory_extracted": old.memory_extracted
            }));
        }
        return Err(Error::Conflict("idempotency_conflict"));
    }
    ensure_owner(&tx, s)?;
    // Turn boundaries follow user -> [tool...] -> assistant:
    // any tool or assistant message attaches to the most recent preceding user message.
    if m.role != Role::User {
        let head_user_seq: Option<i64> = tx
            .query_row(
                "SELECT seq FROM private_messages
                 WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND role='user'
                 ORDER BY seq DESC LIMIT 1",
                params![s.owner_id, s.home_id, s.thread_id, s.agent_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(head_seq) = head_user_seq else {
            return Err(Error::Conflict("turn_must_start_with_user"));
        };
        let bytes: i64 = tx.query_row(
            "SELECT coalesce(sum(length(CAST(content AS BLOB))),0) FROM private_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND seq>=?5",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, head_seq],
            |r| r.get(0),
        )?;
        if bytes + m.content.len() as i64 > 65536 {
            return Err(Error::Capacity);
        }
    } else if m.content.len() as i64 > 65536 {
        return Err(Error::Capacity);
    }
    let stored_ordinal: u32 = tx.query_row(
        "SELECT coalesce(max(ordinal) + 1, 0) FROM private_messages
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5",
        params![s.owner_id, s.home_id, s.thread_id, s.agent_id, m.turn_id],
        |r| r.get(0),
    )?;
    let now = now_ms();
    let content_folded = m.content.to_lowercase();
    tx.execute(
        "INSERT OR IGNORE INTO turns(owner_id,home_id,thread_id,agent_id,turn_id,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6)",
        params![s.owner_id, s.home_id, s.thread_id, s.agent_id, m.turn_id, now],
    )?;
    tx.execute(
        "INSERT INTO private_messages(owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,content,content_folded,lang,final_message,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![
            s.owner_id,
            s.home_id,
            s.thread_id,
            s.agent_id,
            m.turn_id,
            m.message_id,
            stored_ordinal,
            role_str(&m.role),
            m.content,
            content_folded,
            m.lang,
            is_turn_end,
            now
        ],
    )?;
    let seq = tx.last_insert_rowid();
    fts::insert(&tx, seq, s, &content_folded)?;
    tx.execute(
        "UPDATE turns SET last_seq=?1,next_ordinal=?2,completed_at_ms=CASE WHEN ?3 IS NOT NULL THEN ?3 ELSE completed_at_ms END WHERE owner_id=?4 AND home_id=?5 AND thread_id=?6 AND agent_id=?7 AND turn_id=?8",
        params![
            seq,
            stored_ordinal + 1,
            is_turn_end.then_some(now),
            s.owner_id,
            s.home_id,
            s.thread_id,
            s.agent_id,
            m.turn_id
        ],
    )?;
    if public_writer && m.role != Role::Tool {
        tx.execute(
            "INSERT INTO public_messages SELECT seq,owner_id,home_id,thread_id,turn_id,message_id,ordinal,role,content,lang,final_message,created_at_ms FROM private_messages WHERE seq=?1",
            [seq],
        )?;
    }
    tx.commit()?;
    // Decouple durable message persistence from background maintenance queuing:
    // raw dialogue always commits first; queue pressure evicts oldest pending jobs
    // or logs a warning without ever rolling back user dialogue.
    if m.role != Role::Tool || (is_turn_end && public_writer) {
        let enqueue = (|| -> Result<()> {
            let tx = c.transaction()?;
            if m.role != Role::Tool {
                maintenance::queue(&tx, s, &m.turn_id, "memory", seq, public_writer)?;
            }
            if is_turn_end && public_writer {
                maintenance::queue(&tx, s, &m.turn_id, "summary", seq, public_writer)?;
            }
            maintenance::prune(&tx)?;
            tx.commit()?;
            Ok(())
        })();
        if let Err(error) = enqueue {
            tracing::warn!(
                stage = "maintenance_enqueue",
                turn_id = %m.turn_id,
                message_seq = seq,
                code = %error,
                "message persisted; background enqueue skipped"
            );
        }
    }
    Ok(json!({
        "message_seq": seq,
        "duplicate": false,
        "completed": is_turn_end,
        "memory_extracted": false
    }))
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
pub(super) fn clear_memory(
    c: &mut Connection,
    s: &Scope,
    shared: bool,
    public_agent_id: &str,
) -> Result<()> {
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
        tx.execute(
            "DELETE FROM shared_category_state WHERE owner_id=?1 AND home_id=?2",
            params![s.owner_id, s.home_id],
        )?;
        tx.execute("UPDATE jobs SET state='canceled',updated_at_ms=?1 WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4 AND kind IN ('memory','dream') AND state IN ('pending','running','dead')",params![now_ms(),s.owner_id,s.home_id,public_agent_id])?;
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
    c.execute("UPDATE jobs SET generation=?1,state='pending',attempts=0,lease_until_ms=0,next_at_ms=0 WHERE owner_id=?2 AND home_id=?3 AND state IN ('pending','running')",params![epoch,s.owner_id,s.home_id])?;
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
        "shared_category_state",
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
