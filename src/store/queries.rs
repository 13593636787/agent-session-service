use super::*;
use serde_json::{json, Value};

pub(super) fn row_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    let role: String = r.get(4)?;
    Ok(Message {
        seq: r.get(0)?,
        memory_extracted: r.get(9)?,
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
            lang: r.get(6)?,
            final_message: r.get(7)?,
        },
        created_at_ms: r.get(8)?,
    })
}
/// Assemble a turn ending at `tail_seq` (an assistant message), starting from the
/// most recent preceding user message in the same `(owner, home, thread, agent)` scope.
pub(super) fn turn_by_tail(c: &Connection, s: &Scope, tail_seq: i64) -> Result<Turn> {
    let tail = c
        .query_row(
            "SELECT seq,message_id,turn_id,ordinal,role,content,lang,final_message,created_at_ms,memory_extracted
             FROM private_messages
             WHERE seq=?1 AND owner_id=?2 AND home_id=?3 AND thread_id=?4 AND agent_id=?5",
            params![tail_seq, s.owner_id, s.home_id, s.thread_id, s.agent_id],
            row_message,
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let head_seq: i64 = c
        .query_row(
            "SELECT seq FROM private_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
               AND seq<?5 AND role='user'
             ORDER BY seq DESC LIMIT 1",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, tail_seq],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(tail_seq);
    let mut stmt = c.prepare(
        "SELECT seq,message_id,turn_id,ordinal,role,content,lang,final_message,created_at_ms,memory_extracted
         FROM private_messages
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
           AND seq>=?5 AND seq<=?6
         ORDER BY seq ASC",
    )?;
    let messages = stmt
        .query_map(
            params![
                s.owner_id,
                s.home_id,
                s.thread_id,
                s.agent_id,
                head_seq,
                tail_seq
            ],
            row_message,
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(Turn {
        turn_id: tail.input.turn_id,
        completed_at_ms: tail.created_at_ms,
        messages,
    })
}

/// Resolve any message `(msg_seq, role)` to its completed `user -> [tool...] -> assistant`
/// turn span `(head_seq, tail_seq, tail_created_at_ms)`, or `None` if no assistant reply exists yet.
fn completed_turn_span_for_message(
    c: &Connection,
    s: &Scope,
    msg_seq: i64,
    role: &str,
) -> Result<Option<(i64, i64, i64)>> {
    let head_seq = if role == "user" {
        Some(msg_seq)
    } else {
        c.query_row(
            "SELECT seq FROM private_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
               AND seq<?5 AND role='user'
             ORDER BY seq DESC LIMIT 1",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, msg_seq],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    };
    let Some(head_seq) = head_seq else {
        if role == "assistant" {
            let created_at_ms: i64 = c.query_row(
                "SELECT created_at_ms FROM private_messages WHERE seq=?1",
                [msg_seq],
                |r| r.get(0),
            )?;
            return Ok(Some((msg_seq, msg_seq, created_at_ms)));
        }
        return Ok(None);
    };
    let next_user_seq: Option<i64> = c
        .query_row(
            "SELECT seq FROM private_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
               AND seq>?5 AND role='user'
             ORDER BY seq ASC LIMIT 1",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, head_seq],
            |r| r.get(0),
        )
        .optional()?;
    let tail: Option<(i64, i64)> = c
        .query_row(
            "SELECT seq, created_at_ms FROM private_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
               AND seq>?5 AND (?6 IS NULL OR seq<?6) AND role='assistant'
             ORDER BY seq DESC LIMIT 1",
            params![
                s.owner_id,
                s.home_id,
                s.thread_id,
                s.agent_id,
                head_seq,
                next_user_seq
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(tail
        .filter(|(tail_seq, _)| msg_seq <= *tail_seq)
        .map(|(tail_seq, created_at_ms)| (head_seq, tail_seq, created_at_ms)))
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
    if public {
        return public_recent(c, s, limit, before_seq);
    }
    let mut stmt = c.prepare(
        "SELECT seq FROM private_messages
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
           AND role='assistant' AND seq<?5
         ORDER BY created_at_ms DESC, seq DESC",
    )?;
    let mut rows = stmt.query(params![
        s.owner_id,
        s.home_id,
        s.thread_id,
        s.agent_id,
        before_seq
    ])?;
    let mut seen_heads = std::collections::BTreeSet::new();
    let mut selected_tails = Vec::with_capacity(limit);
    while let Some(row) = rows.next()? {
        let tail_seq: i64 = row.get(0)?;
        let head_seq: i64 = c
            .query_row(
                "SELECT seq FROM private_messages
                 WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
                   AND seq<?5 AND role='user'
                 ORDER BY seq DESC LIMIT 1",
                params![s.owner_id, s.home_id, s.thread_id, s.agent_id, tail_seq],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(tail_seq);
        if seen_heads.insert(head_seq) {
            selected_tails.push(tail_seq);
            if selected_tails.len() >= limit {
                break;
            }
        }
    }
    let mut turns = Vec::with_capacity(selected_tails.len());
    for tail_seq in selected_tails.into_iter().rev() {
        turns.push(turn_by_tail(c, s, tail_seq)?);
    }
    Ok(turns)
}

fn public_recent(c: &Connection, s: &Scope, limit: usize, before_seq: i64) -> Result<Vec<Turn>> {
    let mut stmt = c.prepare(
        "SELECT seq, turn_id, created_at_ms FROM public_messages
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND role='assistant' AND +seq<?4
         ORDER BY created_at_ms DESC, seq DESC",
    )?;
    let mut rows = stmt.query(params![s.owner_id, s.home_id, s.thread_id, before_seq])?;
    let mut seen_heads = std::collections::BTreeSet::new();
    let mut selected = Vec::with_capacity(limit);
    while let Some(row) = rows.next()? {
        let tail_seq: i64 = row.get(0)?;
        let turn_id: String = row.get(1)?;
        let created_at_ms: i64 = row.get(2)?;
        let head_seq: i64 = c
            .query_row(
                "SELECT seq FROM public_messages
                 WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND seq<?4 AND role='user'
                 ORDER BY seq DESC LIMIT 1",
                params![s.owner_id, s.home_id, s.thread_id, tail_seq],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(tail_seq);
        if seen_heads.insert(head_seq) {
            selected.push((head_seq, tail_seq, turn_id, created_at_ms));
            if selected.len() >= limit {
                break;
            }
        }
    }
    let mut turns = Vec::with_capacity(selected.len());
    for (head_seq, tail_seq, turn_id, completed_at_ms) in selected.into_iter().rev() {
        let mut msg_stmt = c.prepare(
            "SELECT seq,message_id,turn_id,ordinal,role,content,lang,final_message,created_at_ms,0
             FROM public_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND seq>=?4 AND seq<=?5
             ORDER BY seq ASC",
        )?;
        let messages = msg_stmt
            .query_map(
                params![s.owner_id, s.home_id, s.thread_id, head_seq, tail_seq],
                row_message,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        turns.push(Turn {
            turn_id,
            completed_at_ms,
            messages,
        });
    }
    Ok(turns)
}
pub(super) fn summary(c: &Connection, s: &Scope) -> Result<Summary> {
    Ok(c.query_row("SELECT text,through_seq,revision,updated_at_ms,document_json FROM summaries WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",params![s.owner_id,s.home_id,s.thread_id],|r|Ok(Summary{text:r.get(0)?,through_seq:r.get(1)?,revision:r.get(2)?,updated_at_ms:r.get(3)?,document:serde_json::from_str(&r.get::<_,String>(4)?).map_err(|e|rusqlite::Error::FromSqlConversionFailure(4,rusqlite::types::Type::Text,Box::new(e)))?})).optional()?.unwrap_or_default())
}
pub(super) fn shared(c: &Connection, s: &Scope) -> Result<Vec<SharedCategory>> {
    shared_inner(c, s, false)
}
pub(super) fn shared_snapshot(c: &Connection, s: &Scope) -> Result<Vec<SharedCategory>> {
    shared_inner(c, s, true)
}
fn shared_inner(c: &Connection, s: &Scope, include_empty: bool) -> Result<Vec<SharedCategory>> {
    let sql = if include_empty {
        "SELECT m.id,s.category,m.value_json,m.create_time,s.revision,s.updated_at_ms
         FROM shared_category_state s LEFT JOIN shared_memories m
         ON m.owner_id=s.owner_id AND m.home_id=s.home_id AND m.category=s.category
         WHERE s.owner_id=?1 AND s.home_id=?2 ORDER BY s.category,m.id"
    } else {
        "SELECT m.id,m.category,m.value_json,m.create_time,s.revision,s.updated_at_ms
         FROM shared_memories m JOIN shared_category_state s
         ON s.owner_id=m.owner_id AND s.home_id=m.home_id AND s.category=m.category
         WHERE m.owner_id=?1 AND m.home_id=?2 ORDER BY m.category,m.id"
    };
    let mut stmt = c.prepare(sql)?;
    let mut grouped: std::collections::BTreeMap<String, (Vec<Value>, i64, i64)> =
        std::collections::BTreeMap::new();
    let rows = stmt.query_map(params![s.owner_id, s.home_id], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
        ))
    })?;
    for row in rows {
        let (id, category, text, create_time, revision, updated_at_ms) = row?;
        let entry = grouped
            .entry(category)
            .or_insert_with(|| (Vec::new(), revision, updated_at_ms));
        if let (Some(id), Some(text), Some(create_time)) = (id, text, create_time) {
            let mut value: Value = serde_json::from_str(&text).map_err(|_| Error::Storage)?;
            if let Some(object) = value.as_object_mut() {
                object.insert("id".to_owned(), Value::String(id));
                object.insert("create_time".to_owned(), Value::String(create_time));
            }
            entry.0.push(value);
        }
    }
    grouped
        .into_iter()
        .map(|(category, (items, revision, updated_at_ms))| {
            Ok(SharedCategory {
                category,
                value: Value::Array(items),
                revision,
                updated_at_ms,
            })
        })
        .collect()
}
pub(super) fn private(c: &Connection, s: &Scope) -> Result<MemorySnapshot> {
    let (revision,changes)=c.query_row("SELECT revision,changes FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",params![s.owner_id,s.home_id,s.agent_id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,u32>(1)?))).optional()?.unwrap_or((0,0));
    let mut stmt=c.prepare("SELECT id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 ORDER BY id")?;
    let entries = stmt
        .query_map(params![s.owner_id, s.home_id, s.agent_id], |r| {
            Ok(MemoryEntry {
                id: r.get(0)?,
                text: r.get(1)?,
                kind: MemoryKind::Memory,
                created_at_ms: r.get(3)?,
                create_time: r.get(4)?,
                validity_date: r.get(5)?,
                updated_at_ms: r.get(6)?,
                last_accessed_at_ms: r.get(7)?,
                source_thread_id: r.get(8)?,
                source_turn_id: r.get(9)?,
                user_asserted: r.get(10)?,
                evidence: r.get(11)?,
                recall_triggers: serde_json::from_str(&r.get::<_, String>(12)?).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        12,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?,
                usage: serde_json::from_str(&r.get::<_, String>(13)?).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        13,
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
    let groups = keywords.iter().map(|k| vec![k.clone()]).collect::<Vec<_>>();
    let fts_match = fts::build_match_query(s, &groups);
    let mut sql = String::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(match_expr) = fts_match {
        sql.push_str(
            "SELECT m.seq,m.message_id,m.turn_id,m.ordinal,m.role,m.content,m.lang,m.final_message,m.created_at_ms,m.memory_extracted
             FROM private_messages_fts f
             CROSS JOIN private_messages m ON m.seq=f.rowid
             WHERE private_messages_fts MATCH ? AND m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=?",
        );
        values.push(match_expr.into());
    } else {
        sql.push_str(
            "SELECT m.seq,m.message_id,m.turn_id,m.ordinal,m.role,m.content,m.lang,m.final_message,m.created_at_ms,m.memory_extracted
             FROM private_messages m
             WHERE m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=?",
        );
    }
    values.push(s.owner_id.clone().into());
    values.push(s.home_id.clone().into());
    values.push(s.thread_id.clone().into());
    values.push(s.agent_id.clone().into());
    if let Some(start) = since {
        sql.push_str(" AND m.created_at_ms>=?");
        values.push(start.into());
    }
    if let Some(end) = until {
        sql.push_str(" AND m.created_at_ms<?");
        values.push(end.into());
    }
    if !keywords.is_empty() {
        sql.push_str(" AND (");
        for (i, key) in keywords.iter().enumerate() {
            if i > 0 {
                sql.push_str(" OR ");
            }
            sql.push_str("instr(m.content_folded,?)>0");
            values.push(key.to_lowercase().into());
        }
        sql.push(')');
    }
    sql.push_str(" ORDER BY m.created_at_ms DESC,m.seq DESC LIMIT ?");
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
        if state == "pending" || state == "running" {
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
    if keywords.is_empty() && ranges.iter().any(|(a, b)| a.is_none() && b.is_none()) {
        let mut turns = recent_before(c, s, false, limit, i64::MAX)?;
        turns.reverse();
        return Ok(turns);
    }
    let fts_match = fts::build_match_query(s, keywords);
    let mut sql = String::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(match_expr) = fts_match {
        sql.push_str(
            "SELECT m.seq, m.role
             FROM private_messages_fts f
             CROSS JOIN private_messages m ON m.seq=f.rowid
             WHERE private_messages_fts MATCH ? AND m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=? AND (",
        );
        values.push(match_expr.into());
    } else {
        sql.push_str(
            "SELECT m.seq, m.role
             FROM private_messages m
             WHERE m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=? AND (",
        );
    }
    values.push(s.owner_id.clone().into());
    values.push(s.home_id.clone().into());
    values.push(s.thread_id.clone().into());
    values.push(s.agent_id.clone().into());
    append_range_filter(&mut sql, &mut values, ranges);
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
    let candidate_limit = limit.saturating_mul(16).clamp(256, 1024) as i64;
    sql.push_str(" ORDER BY m.created_at_ms DESC,m.seq DESC LIMIT ?");
    values.push(candidate_limit.into());
    let mut stmt = c.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
    let mut seen_tails = std::collections::BTreeMap::<i64, i64>::new();
    let mut seen_spans = Vec::<(i64, i64)>::with_capacity(limit);
    while let Some(row) = rows.next()? {
        let msg_seq: i64 = row.get(0)?;
        if seen_spans
            .iter()
            .any(|&(head, tail)| msg_seq >= head && msg_seq <= tail)
        {
            continue;
        }
        let role: String = row.get(1)?;
        if let Some((head_seq, tail_seq, tail_created_at_ms)) =
            completed_turn_span_for_message(c, s, msg_seq, &role)?
        {
            if seen_tails.insert(tail_seq, tail_created_at_ms).is_none() {
                seen_spans.push((head_seq, tail_seq));
                if seen_tails.len() >= limit {
                    break;
                }
            }
        }
    }
    drop(rows);
    drop(stmt);
    let mut ordered = seen_tails.into_iter().collect::<Vec<_>>();
    ordered.sort_by(|(seq_a, ts_a), (seq_b, ts_b)| ts_b.cmp(ts_a).then_with(|| seq_b.cmp(seq_a)));
    ordered
        .into_iter()
        .take(limit)
        .map(|(tail_seq, _)| turn_by_tail(c, s, tail_seq))
        .collect()
}

/// Fallback private-context search using SQLite FTS5 + built-in `bm25()` ranking
/// over query bigrams within optional absolute time ranges, returning completed
/// `user -> [tool...] -> assistant` turns ordered by BM25 relevance (best first).
pub(super) fn search_turns_fts_bm25(
    c: &Connection,
    s: &Scope,
    ranges: &[(Option<i64>, Option<i64>)],
    terms: &[String],
    limit: usize,
) -> Result<Vec<Turn>> {
    let has_date_bounds = ranges.iter().any(|(a, b)| a.is_some() || b.is_some());
    if let Some(match_expr) = fts::build_fallback_match_query(s, terms) {
        let candidate_limit = limit.saturating_mul(8).clamp(256, 1024) as i64;
        let mut sql = String::from(
            "SELECT m.seq, m.role, bm25(private_messages_fts, 0.0, 1.0) AS rank_score
             FROM private_messages_fts
             CROSS JOIN private_messages m ON m.seq=private_messages_fts.rowid
             WHERE private_messages_fts MATCH ? AND m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=? AND (",
        );
        let mut values: Vec<rusqlite::types::Value> = vec![
            match_expr.into(),
            s.owner_id.clone().into(),
            s.home_id.clone().into(),
            s.thread_id.clone().into(),
            s.agent_id.clone().into(),
        ];
        append_range_filter(&mut sql, &mut values, ranges);
        sql.push_str(") ORDER BY rank_score ASC, m.created_at_ms DESC, m.seq DESC LIMIT ?");
        values.push(candidate_limit.into());
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
        // Rows arrive best-BM25-first, so the first message seen for a turn carries its best score.
        let mut best_by_tail = std::collections::BTreeMap::<i64, (f64, i64)>::new();
        let mut seen_spans = Vec::<(i64, i64)>::with_capacity(limit);
        while let Some(row) = rows.next()? {
            let msg_seq: i64 = row.get(0)?;
            if seen_spans
                .iter()
                .any(|&(head, tail)| msg_seq >= head && msg_seq <= tail)
            {
                continue;
            }
            let role: String = row.get(1)?;
            let rank_score: f64 = row.get(2)?;
            if let Some((head_seq, tail_seq, tail_created_at_ms)) =
                completed_turn_span_for_message(c, s, msg_seq, &role)?
            {
                if best_by_tail
                    .insert(tail_seq, (rank_score, tail_created_at_ms))
                    .is_none()
                {
                    seen_spans.push((head_seq, tail_seq));
                    if best_by_tail.len() >= limit {
                        break;
                    }
                }
            }
        }
        drop(rows);
        drop(stmt);
        let mut ranked = best_by_tail.into_iter().collect::<Vec<_>>();
        ranked.sort_by(|(seq_a, (score_a, ts_a)), (seq_b, (score_b, ts_b))| {
            score_a
                .total_cmp(score_b)
                .then_with(|| ts_b.cmp(ts_a))
                .then_with(|| seq_b.cmp(seq_a))
        });
        return ranked
            .into_iter()
            .take(limit)
            .map(|(tail_seq, _)| turn_by_tail(c, s, tail_seq))
            .collect();
    }
    if !terms.is_empty() {
        let candidate_limit = limit.saturating_mul(16).clamp(256, 1024) as i64;
        let mut sql = String::from(
            "SELECT m.seq, m.role
             FROM private_messages m
             WHERE m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=? AND (",
        );
        let mut values: Vec<rusqlite::types::Value> = vec![
            s.owner_id.clone().into(),
            s.home_id.clone().into(),
            s.thread_id.clone().into(),
            s.agent_id.clone().into(),
        ];
        append_range_filter(&mut sql, &mut values, ranges);
        sql.push_str(") AND (");
        for (i, term) in terms.iter().enumerate() {
            if i > 0 {
                sql.push_str(" OR ");
            }
            sql.push_str("instr(m.content_folded,?)>0");
            values.push(term.to_lowercase().into());
        }
        sql.push_str(") ORDER BY m.created_at_ms DESC, m.seq DESC LIMIT ?");
        values.push(candidate_limit.into());
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
        let mut seen = std::collections::BTreeMap::<i64, i64>::new();
        let mut seen_spans = Vec::<(i64, i64)>::with_capacity(limit);
        while let Some(row) = rows.next()? {
            let msg_seq: i64 = row.get(0)?;
            if seen_spans
                .iter()
                .any(|&(head, tail)| msg_seq >= head && msg_seq <= tail)
            {
                continue;
            }
            let role: String = row.get(1)?;
            if let Some((head_seq, tail_seq, tail_created_at_ms)) =
                completed_turn_span_for_message(c, s, msg_seq, &role)?
            {
                if seen.insert(tail_seq, tail_created_at_ms).is_none() {
                    seen_spans.push((head_seq, tail_seq));
                    if seen.len() >= limit {
                        break;
                    }
                }
            }
        }
        drop(rows);
        drop(stmt);
        let mut ordered = seen.into_iter().collect::<Vec<_>>();
        ordered
            .sort_by(|(seq_a, ts_a), (seq_b, ts_b)| ts_b.cmp(ts_a).then_with(|| seq_b.cmp(seq_a)));
        return ordered
            .into_iter()
            .take(limit)
            .map(|(tail_seq, _)| turn_by_tail(c, s, tail_seq))
            .collect();
    }
    if has_date_bounds {
        let candidate_limit = limit.saturating_mul(16).clamp(256, 1024) as i64;
        let mut sql = String::from(
            "SELECT m.seq, m.role
             FROM private_messages m
             WHERE m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=? AND (",
        );
        let mut values: Vec<rusqlite::types::Value> = vec![
            s.owner_id.clone().into(),
            s.home_id.clone().into(),
            s.thread_id.clone().into(),
            s.agent_id.clone().into(),
        ];
        append_range_filter(&mut sql, &mut values, ranges);
        sql.push_str(") ORDER BY m.created_at_ms DESC, m.seq DESC LIMIT ?");
        values.push(candidate_limit.into());
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
        let mut seen = std::collections::BTreeMap::<i64, i64>::new();
        let mut seen_spans = Vec::<(i64, i64)>::with_capacity(limit);
        while let Some(row) = rows.next()? {
            let msg_seq: i64 = row.get(0)?;
            if seen_spans
                .iter()
                .any(|&(head, tail)| msg_seq >= head && msg_seq <= tail)
            {
                continue;
            }
            let role: String = row.get(1)?;
            if let Some((head_seq, tail_seq, tail_created_at_ms)) =
                completed_turn_span_for_message(c, s, msg_seq, &role)?
            {
                if seen.insert(tail_seq, tail_created_at_ms).is_none() {
                    seen_spans.push((head_seq, tail_seq));
                    if seen.len() >= limit {
                        break;
                    }
                }
            }
        }
        drop(rows);
        drop(stmt);
        let mut ordered = seen.into_iter().collect::<Vec<_>>();
        ordered
            .sort_by(|(seq_a, ts_a), (seq_b, ts_b)| ts_b.cmp(ts_a).then_with(|| seq_b.cmp(seq_a)));
        return ordered
            .into_iter()
            .take(limit)
            .map(|(tail_seq, _)| turn_by_tail(c, s, tail_seq))
            .collect();
    }
    Ok(Vec::new())
}

fn append_range_filter(
    sql: &mut String,
    values: &mut Vec<rusqlite::types::Value>,
    ranges: &[(Option<i64>, Option<i64>)],
) {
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
}
