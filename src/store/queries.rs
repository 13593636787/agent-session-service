use super::*;
use serde_json::json;

pub(super) fn row_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    let role: String = r.get(4)?;
    Ok(Message {
        seq: r.get(0)?,
        memory_extracted: r.get(8)?,
        input: MessageInput {
            message_id: r.get(1)?,
            turn_id: r.get(2)?,
            ordinal: r.get(3)?,
            role: if role == "user" {
                Role::User
            } else if role == "tool" {
                Role::Tool
            } else {
                Role::Assistant
            },
            content: r.get(5)?,
            final_message: r.get(6)?,
        },
        created_at_ms: r.get(7)?,
    })
}
pub(super) fn turn(c: &Connection, s: &Scope, id: &str) -> Result<Turn> {
    let completed:i64=c.query_row("SELECT completed_at_ms FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 AND completed_at_ms IS NOT NULL",params![s.owner_id,s.home_id,s.thread_id,s.agent_id,id],|r|r.get(0)).optional()?.ok_or(Error::NotFound)?;
    let mut stmt=c.prepare("SELECT seq,message_id,turn_id,ordinal,role,content,final_message,created_at_ms,memory_extracted FROM private_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND turn_id=?5 ORDER BY ordinal")?;
    let messages = stmt
        .query_map(
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, id],
            row_message,
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(Turn {
        turn_id: id.into(),
        messages,
        completed_at_ms: completed,
    })
}
pub(super) fn recent(c: &Connection, s: &Scope, public: bool, limit: usize) -> Result<Vec<Turn>> {
    recent_before(c, s, public, limit, i64::MAX)
}
pub(super) fn recent_before(
    c: &Connection,
    s: &Scope,
    public: bool,
    limit: usize,
    before_seq: i64,
) -> Result<Vec<Turn>> {
    let mut scope = s.clone();
    if public {
        scope.agent_id = MASTER_AGENT.into();
    }
    let mut stmt=c.prepare("SELECT turn_id FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND completed_at_ms IS NOT NULL AND last_seq<?6 ORDER BY created_at_ms DESC,last_seq DESC LIMIT ?5")?;
    let ids = stmt
        .query_map(
            params![
                scope.owner_id,
                scope.home_id,
                scope.thread_id,
                scope.agent_id,
                limit as i64,
                before_seq
            ],
            |r| r.get::<_, String>(0),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut turns = Vec::new();
    for id in ids.into_iter().rev() {
        let mut item = turn(c, &scope, &id)?;
        if public {
            item.messages.retain(|m| m.input.role != Role::Tool);
        }
        turns.push(item);
    }
    Ok(turns)
}
pub(super) fn summary(c: &Connection, s: &Scope) -> Result<Summary> {
    Ok(c.query_row("SELECT text,through_seq,revision,updated_at_ms,document_json FROM summaries WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",params![s.owner_id,s.home_id,s.thread_id],|r|Ok(Summary{text:r.get(0)?,through_seq:r.get(1)?,revision:r.get(2)?,updated_at_ms:r.get(3)?,document:serde_json::from_str(&r.get::<_,String>(4)?).map_err(|e|rusqlite::Error::FromSqlConversionFailure(4,rusqlite::types::Type::Text,Box::new(e)))?})).optional()?.unwrap_or_default())
}
pub(super) fn shared(c: &Connection, s: &Scope) -> Result<Vec<SharedCategory>> {
    let mut stmt=c.prepare("SELECT category,value_json,revision,updated_at_ms FROM shared_memories WHERE owner_id=?1 AND home_id=?2 ORDER BY category")?;
    let rows = stmt
        .query_map(params![s.owner_id, s.home_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(category, text, revision, updated_at_ms)| {
            Ok(SharedCategory {
                category,
                value: serde_json::from_str(&text).map_err(|_| Error::Storage)?,
                revision,
                updated_at_ms,
            })
        })
        .collect()
}
pub(super) fn private(c: &Connection, s: &Scope) -> Result<MemorySnapshot> {
    let (revision,changes)=c.query_row("SELECT revision,changes FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",params![s.owner_id,s.home_id,s.agent_id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,u32>(1)?))).optional()?.unwrap_or((0,0));
    let mut stmt=c.prepare("SELECT id,text,tier,created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,superseded_by,usage_json FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 ORDER BY id")?;
    let entries = stmt
        .query_map(params![s.owner_id, s.home_id, s.agent_id], |r| {
            let tier: String = r.get(2)?;
            Ok(MemoryEntry {
                id: r.get(0)?,
                text: r.get(1)?,
                tier: match tier.as_str() {
                    "profile" => MemoryTier::Profile,
                    "active" => MemoryTier::Active,
                    _ => MemoryTier::Outdated,
                },
                created_at_ms: r.get(3)?,
                updated_at_ms: r.get(4)?,
                last_accessed_at_ms: r.get(5)?,
                source_thread_id: r.get(6)?,
                source_turn_id: r.get(7)?,
                user_asserted: r.get(8)?,
                evidence: r.get(9)?,
                superseded_by: r.get(10)?,
                usage: serde_json::from_str(&r.get::<_, String>(11)?).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        11,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(MemorySnapshot {
        revision,
        changes_since_review: changes,
        entries,
    })
}
pub(super) fn search(
    c: &Connection,
    s: &Scope,
    since: Option<i64>,
    until: Option<i64>,
    keywords: &[String],
    limit: usize,
) -> Result<Vec<Message>> {
    let mut sql=String::from("SELECT seq,message_id,turn_id,ordinal,role,content,final_message,created_at_ms,memory_extracted FROM private_messages WHERE owner_id=? AND home_id=? AND thread_id=? AND agent_id=?");
    let mut values: Vec<rusqlite::types::Value> = vec![
        s.owner_id.clone().into(),
        s.home_id.clone().into(),
        s.thread_id.clone().into(),
        s.agent_id.clone().into(),
    ];
    if let Some(start) = since {
        sql.push_str(" AND created_at_ms>=?");
        values.push(start.into());
    }
    if let Some(end) = until {
        sql.push_str(" AND created_at_ms<?");
        values.push(end.into());
    }
    if !keywords.is_empty() {
        sql.push_str(" AND (");
        for (i, key) in keywords.iter().enumerate() {
            if i > 0 {
                sql.push_str(" OR ");
            }
            sql.push_str("instr(content_folded,?)>0");
            values.push(key.to_lowercase().into());
        }
        sql.push(')');
    }
    sql.push_str(" ORDER BY created_at_ms DESC,seq DESC LIMIT ?");
    values.push((limit as i64).into());
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(values), row_message)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}
pub(super) fn jobs(c: &Connection, s: &Scope) -> Result<Value> {
    let mut stmt=c.prepare("SELECT state,count(*),min(created_at_ms) FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 GROUP BY state")?;
    let rows = stmt
        .query_map(
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut counts = serde_json::Map::new();
    let mut oldest = None;
    for (state, count, created) in rows {
        if state == "pending" || state == "running" || state == "dead" {
            oldest = Some(oldest.map_or(created, |v: i64| v.min(created)));
        }
        counts.insert(state, json!(count));
    }
    let mut stmt=c.prepare("SELECT id,kind,turn_id,state,attempts,updated_at_ms,last_error,message_seq FROM jobs WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 ORDER BY id DESC LIMIT 20")?;
    let recent=stmt.query_map(params![s.owner_id,s.home_id,s.thread_id,s.agent_id],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"kind":r.get::<_,String>(1)?,"turn_id":r.get::<_,String>(2)?,"state":r.get::<_,String>(3)?,"attempts":r.get::<_,u32>(4)?,"updated_at_ms":r.get::<_,i64>(5)?,"last_error":r.get::<_,Option<String>>(6)?,"message_seq":r.get::<_,i64>(7)?})))?.collect::<std::result::Result<Vec<_>,_>>()?;
    Ok(
        json!({"counts":counts,"oldest_pending_at_ms":oldest,"recent":recent,"dream_cursor":super::dream::cursor(c,s)?}),
    )
}

pub(super) fn search_turns(
    c: &Connection,
    s: &Scope,
    ranges: &[(Option<i64>, Option<i64>)],
    keywords: &[Vec<String>],
    limit: usize,
) -> Result<Vec<Turn>> {
    let mut sql=String::from("SELECT m.turn_id FROM private_messages m JOIN turns t ON (t.owner_id=m.owner_id AND t.home_id=m.home_id AND t.thread_id=m.thread_id AND t.agent_id=m.agent_id AND t.turn_id=m.turn_id) WHERE m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=? AND t.completed_at_ms IS NOT NULL AND (");
    let mut values: Vec<rusqlite::types::Value> = vec![
        s.owner_id.clone().into(),
        s.home_id.clone().into(),
        s.thread_id.clone().into(),
        s.agent_id.clone().into(),
    ];
    for (i, (since, until)) in ranges.iter().enumerate() {
        if i > 0 {
            sql.push_str(" OR ");
        }
        sql.push_str("(1=1");
        if let Some(start) = since {
            sql.push_str(" AND m.created_at_ms>=?");
            values.push((*start).into());
        }
        if let Some(end) = until {
            sql.push_str(" AND m.created_at_ms<?");
            values.push((*end).into());
        }
        sql.push(')');
    }
    sql.push(')');
    if !keywords.is_empty() {
        sql.push_str(" AND (");
        for (i, k) in keywords.iter().enumerate() {
            if i > 0 {
                sql.push_str(" OR ");
            }
            sql.push('(');
            for (index, term) in k.iter().enumerate() {
                if index > 0 {
                    sql.push_str(" AND ");
                }
                sql.push_str("instr(m.content_folded,?)>0");
                values.push(term.to_lowercase().into());
            }
            sql.push(')');
        }
        sql.push(')');
    }
    sql.push_str(" GROUP BY m.turn_id ORDER BY t.created_at_ms DESC,t.last_seq DESC LIMIT ?");
    values.push((limit as i64).into());
    let mut stmt = c.prepare(&sql)?;
    let ids = stmt
        .query_map(rusqlite::params_from_iter(values), |r| {
            r.get::<_, String>(0)
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ids.into_iter().map(|id| turn(c, s, &id)).collect()
}
