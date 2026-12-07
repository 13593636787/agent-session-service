//! Durable notification outbox and explicit, scope-bound operator decisions.
use super::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewDecision {
    pub job_id: i64,
    pub action: ReviewAction,
    pub note: String,
    pub expected_revision: Option<i64>,
    #[serde(default)]
    pub private_texts: Vec<String>,
    #[serde(default)]
    pub replace_ids: Vec<String>,
    #[serde(default)]
    pub shared: Vec<SharedUpdate>,
}
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAction {
    Retry,
    Discard,
    Manual,
}

pub(super) fn notifications(c: &Connection, s: &Scope) -> Result<Value> {
    let mut stmt=c.prepare("SELECT n.id,n.job_id,n.code,n.created_at_ms,d.status,j.thread_id,j.turn_id,j.kind FROM maintenance_notifications n JOIN jobs j ON j.id=n.job_id JOIN dead_jobs d ON d.job_id=j.id WHERE j.owner_id=?1 AND j.home_id=?2 AND j.agent_id=?3 AND n.acknowledged_at_ms IS NULL ORDER BY n.id LIMIT 100")?;
    let entries=stmt.query_map(params![s.owner_id,s.home_id,s.agent_id],|r|Ok(json!({"notification_id":r.get::<_,i64>(0)?,"job_id":r.get::<_,i64>(1)?,"code":r.get::<_,String>(2)?,"created_at_ms":r.get::<_,i64>(3)?,"status":r.get::<_,String>(4)?,"thread_id":r.get::<_,String>(5)?,"turn_id":r.get::<_,String>(6)?,"kind":r.get::<_,String>(7)?})))?.collect::<std::result::Result<Vec<_>,_>>()?;
    Ok(json!({"notifications":entries}))
}
pub(super) fn inspect(c: &Connection, s: &Scope, id: i64) -> Result<Value> {
    let (thread,turn,status,kind):(String,String,String,String)=c.query_row("SELECT j.thread_id,j.turn_id,d.status,j.kind FROM jobs j JOIN dead_jobs d ON d.job_id=j.id WHERE j.id=?1 AND j.owner_id=?2 AND j.home_id=?3 AND j.agent_id=?4",params![id,s.owner_id,s.home_id,s.agent_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?.ok_or(Error::NotFound)?;
    let mut stmt=c.prepare("SELECT seq,message_id,turn_id,ordinal,role,content,lang,final_message,created_at_ms,memory_extracted FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND thread_id=?4 AND turn_id=?5 ORDER BY seq")?;
    let messages = stmt
        .query_map(
            params![s.owner_id, s.home_id, s.agent_id, thread, turn],
            queries::row_message,
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(
        json!({"job_id":id,"status":status,"kind":kind,"thread_id":thread,"turn_id":turn,"messages":messages,"private":queries::private(c,s)?,"shared":queries::shared(c,s)?}),
    )
}
pub(super) fn resolve(
    c: &mut Connection,
    s: &Scope,
    mut r: ReviewDecision,
    public_writer: bool,
) -> Result<Value> {
    for update in &mut r.shared {
        if update.operation == crate::shared::Operation::Delete {
            if update.id.is_empty() {
                return Err(Error::Invalid("invalid_shared_delete"));
            }
            update.value = serde_json::json!({});
        } else {
            crate::shared::canonicalize_item_value(&mut update.category, &mut update.value)?;
        }
    }
    if r.note.trim().is_empty()
        || r.note.len() > 1024
        || r.note.contains('\0')
        || r.private_texts.len() > 16
        || r.replace_ids.len() > 32
        || r.shared.len() > 16
    {
        return Err(Error::Invalid("invalid_review_decision"));
    }
    if r.action != ReviewAction::Manual
        && (!r.private_texts.is_empty() || !r.replace_ids.is_empty() || !r.shared.is_empty())
    {
        return Err(Error::Invalid("unexpected_manual_content"));
    }
    let tx = c.transaction()?;
    let (thread,turn,kind,state):(String,String,String,String)=tx.query_row("SELECT j.thread_id,j.turn_id,j.kind,d.status FROM jobs j JOIN dead_jobs d ON d.job_id=j.id WHERE j.id=?1 AND j.owner_id=?2 AND j.home_id=?3 AND j.agent_id=?4 AND j.state='dead'",params![r.job_id,s.owner_id,s.home_id,s.agent_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?.ok_or(Error::NotFound)?;
    if state != "review" {
        return Err(Error::Conflict("job_not_awaiting_review"));
    }
    let now = now_ms();
    let result = match r.action {
        ReviewAction::Retry => {
            tx.execute(
                "UPDATE dead_jobs SET status='pending',decision_note=?1 WHERE job_id=?2",
                params![r.note, r.job_id],
            )?;
            tx.execute(
                "UPDATE jobs SET next_at_ms=0,generation=?1 WHERE id=?2",
                params![generation(&tx, s)?, r.job_id],
            )?;
            "retry_scheduled"
        }
        ReviewAction::Discard => {
            tx.execute(
                "UPDATE dead_jobs SET status='discarded',decision_note=?1 WHERE job_id=?2",
                params![r.note, r.job_id],
            )?;
            tx.execute(
                "UPDATE jobs SET state='canceled',updated_at_ms=?1 WHERE id=?2",
                params![now, r.job_id],
            )?;
            "discarded"
        }
        ReviewAction::Manual => {
            if kind != "memory" && kind != "dream" {
                return Err(Error::Invalid("manual_memory_job_required"));
            }
            let running:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind IN ('memory','dream') AND state='running')",params![s.owner_id,s.home_id,s.agent_id],|row|row.get(0))?;
            if running {
                return Err(Error::Conflict("partition_busy"));
            }
            if public_writer {
                if r.shared.is_empty() || !r.private_texts.is_empty() || !r.replace_ids.is_empty() {
                    return Err(Error::Invalid("memory_route_mismatch"));
                }
                let mut seen = std::collections::HashSet::<(String, String)>::new();
                for update in &mut r.shared {
                    if !seen.insert((update.category.clone(), update.id.clone()))
                        || update.value.to_string().len() > 16384
                    {
                        return Err(Error::Invalid("invalid_shared_update"));
                    }
                    if update.operation != crate::shared::Operation::Delete {
                        crate::shared::validate_category(&update.category, &update.value)?;
                        if update.id.is_empty() {
                            let mut index = 0_u32;
                            loop {
                                let candidate = format!("c{index}");
                                let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4)", params![s.owner_id, s.home_id, update.category, candidate], |row| row.get(0))?;
                                if !exists {
                                    update.id = candidate;
                                    break;
                                }
                                index = index.saturating_add(1);
                                if index > 10_000 {
                                    return Err(Error::Capacity);
                                }
                            }
                        }
                    }
                    let revision:i64=tx.query_row("SELECT revision FROM shared_category_state WHERE owner_id=?1 AND home_id=?2 AND category=?3",params![s.owner_id,s.home_id,update.category],|row|row.get(0)).optional()?.unwrap_or(0);
                    if revision != update.expected_revision {
                        return Err(Error::Conflict("revision_conflict"));
                    }
                    if update.operation == crate::shared::Operation::Delete {
                        let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4)",params![s.owner_id,s.home_id,update.category,update.id],|row|row.get(0))?;
                        if !exists {
                            return Err(Error::Invalid("unknown_shared_memory_id"));
                        }
                        tx.execute("DELETE FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4",params![s.owner_id,s.home_id,update.category,update.id])?;
                    } else {
                        tx.execute("INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(owner_id,home_id,category,id) DO UPDATE SET value_json=excluded.value_json,revision=excluded.revision,updated_at_ms=excluded.updated_at_ms",params![s.owner_id,s.home_id,update.id,update.category,update.value.to_string(),date_string_from_ms(now),revision+1,now])?;
                    }
                    tx.execute("INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(owner_id,home_id,category) DO UPDATE SET revision=excluded.revision,updated_at_ms=excluded.updated_at_ms",params![s.owner_id,s.home_id,update.category,revision+1,now])?;
                    tx.execute("INSERT OR IGNORE INTO shared_sources(owner_id,home_id,category,thread_id) VALUES(?1,?2,?3,?4)",params![s.owner_id,s.home_id,update.category,s.thread_id])?;
                }
            } else {
                if !r.shared.is_empty() || (r.private_texts.is_empty() && r.replace_ids.is_empty())
                {
                    return Err(Error::Invalid("memory_route_mismatch"));
                }
                let mut memory = queries::private(&tx, s)?;
                if r.expected_revision != Some(memory.revision) {
                    return Err(Error::Conflict("revision_conflict"));
                }
                for id in &r.replace_ids {
                    if !memory.entries.iter().any(|m| &m.id == id) {
                        return Err(Error::Invalid("unknown_memory_id"));
                    }
                }
                crate::lifecycle::forget_private_component(&mut memory.entries, &r.replace_ids);
                for (i, text) in r.private_texts.iter().enumerate() {
                    if text.trim().is_empty()
                        || text.len() > crate::memory_stages::policy()?.memory_text_bytes
                        || text.contains('\0')
                    {
                        return Err(Error::Invalid("invalid_manual_memory"));
                    }
                    let id = crate::lifecycle::stable_id(&[
                        "human",
                        &r.job_id.to_string(),
                        &i.to_string(),
                        text,
                    ]);
                    memory.entries.push(MemoryEntry {
                        id,
                        text: text.clone(),
                        kind: MemoryKind::Memory,
                        created_at_ms: now,
                        create_time: date_string_from_ms(now),
                        validity_date: String::new(),
                        updated_at_ms: now,
                        last_accessed_at_ms: now,
                        source_thread_id: thread.clone(),
                        source_turn_id: turn.clone(),
                        user_asserted: false,
                        evidence: String::new(),
                        recall_triggers: vec![],
                        usage: MemoryUsage::default(),
                    });
                }
                // Human changes share the same count and score capacity invariant.
                crate::memory::enforce_capacity(&mut memory);
                tx.execute(
                    "DELETE FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
                    params![s.owner_id, s.home_id, s.agent_id],
                )?;
                for m in memory.entries {
                    tx.execute("INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",params![s.owner_id,s.home_id,s.agent_id,m.id,m.text,kind_str(&m.kind),m.created_at_ms,m.create_time,m.validity_date,m.updated_at_ms,m.last_accessed_at_ms,m.source_thread_id,m.source_turn_id,m.user_asserted,m.evidence,serde_json::to_string(&m.recall_triggers)?,serde_json::to_string(&m.usage)?])?;
                }
                tx.execute("UPDATE private_state SET revision=revision+1 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",params![s.owner_id,s.home_id,s.agent_id])?;
            }
            tx.execute("UPDATE private_messages SET memory_extracted=1,memory_extracted_at_ms=?1 WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4 AND thread_id=?5 AND turn_id=?6 AND role='user'",params![now,s.owner_id,s.home_id,s.agent_id,thread,turn])?;
            tx.execute("UPDATE maintenance_queues SET last_completed_seq=max(last_completed_seq,(SELECT message_seq FROM jobs WHERE id=?1)) WHERE owner_id=?2 AND home_id=?3 AND agent_id=?4 AND kind='memory' AND thread_key=''",params![r.job_id,s.owner_id,s.home_id,s.agent_id])?;
            tx.execute(
                "UPDATE dead_jobs SET status='resolved',decision_note=?1 WHERE job_id=?2",
                params![r.note, r.job_id],
            )?;
            tx.execute(
                "UPDATE jobs SET state='done',updated_at_ms=?1,last_error=NULL WHERE id=?2",
                params![now, r.job_id],
            )?;
            "maintained"
        }
    };
    tx.execute(
        "UPDATE maintenance_notifications SET acknowledged_at_ms=?1 WHERE job_id=?2",
        params![now, r.job_id],
    )?;
    tx.commit()?;
    Ok(json!({"status":result}))
}
