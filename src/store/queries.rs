use super::*;
use serde_json::{json, Value};

pub(super) fn row_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    let role: String = r.get(4)?;
    Ok(Message {
        seq: r.get(0)?,
        memory_extracted: r.get(8)?,
        input: MessageInput {
            message_id: r.get(1)?,
            turn_id: r.get(2)?,
            role: if role == "user" {
                Role::User
            } else if role == "tool" {
                Role::Tool
            } else {
                Role::Assistant
            },
            content: r.get(5)?,
            lang: r.get(6)?,
        },
        created_at_ms: r.get(7)?,
    })
}
pub(super) fn turn_by_id(c: &Connection, s: &Scope, turn_id: &str) -> Result<Turn> {
    turn_by_id_upto(c, s, turn_id, i64::MAX)
}

pub(super) fn turn_by_id_upto(
    c: &Connection,
    s: &Scope,
    turn_id: &str,
    max_seq: i64,
) -> Result<Turn> {
    let (completed_at_ms, last_final_seq): (i64, i64) = c
        .query_row(
            "SELECT completed_at_ms, last_seq FROM turns
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
               AND turn_id=?5 AND completed_at_ms IS NOT NULL",
            params![s.owner_id, s.home_id, s.thread_id, s.agent_id, turn_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let ceiling = max_seq.min(last_final_seq);
    let mut stmt = c.prepare(
        "SELECT seq,message_id,turn_id,ordinal,role,content,lang,created_at_ms,memory_extracted
         FROM private_messages
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
           AND turn_id=?5 AND seq<=?6
         ORDER BY ordinal ASC, seq ASC",
    )?;
    let messages = stmt
        .query_map(
            params![
                s.owner_id,
                s.home_id,
                s.thread_id,
                s.agent_id,
                turn_id,
                ceiling
            ],
            row_message,
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if messages.is_empty() {
        return Err(Error::NotFound);
    }
    let effective_completed = if max_seq < last_final_seq {
        messages.last().map_or(completed_at_ms, |m| m.created_at_ms)
    } else {
        completed_at_ms
    };
    Ok(Turn {
        turn_id: turn_id.to_owned(),
        completed_at_ms: effective_completed,
        messages,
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
    if public {
        return public_recent(c, s, limit, before_seq);
    }
    if before_seq < i64::MAX {
        let mut stmt = c.prepare(
            "SELECT seq, turn_id FROM private_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
               AND role='assistant' AND +seq<?5
             ORDER BY seq DESC",
        )?;
        let mut rows = stmt.query(params![
            s.owner_id,
            s.home_id,
            s.thread_id,
            s.agent_id,
            before_seq
        ])?;
        let mut seen_turns = std::collections::HashSet::new();
        let mut selected = Vec::with_capacity(limit);
        while let Some(row) = rows.next()? {
            let final_seq: i64 = row.get(0)?;
            let turn_id: String = row.get(1)?;
            if seen_turns.insert(turn_id.clone()) {
                selected.push((turn_id, final_seq));
                if selected.len() >= limit {
                    break;
                }
            }
        }
        let mut turns = Vec::with_capacity(selected.len());
        for (turn_id, final_seq) in selected.into_iter().rev() {
            turns.push(turn_by_id_upto(c, s, &turn_id, final_seq)?);
        }
        return Ok(turns);
    }
    let mut stmt = c.prepare(
        "SELECT turn_id FROM turns
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4
           AND completed_at_ms IS NOT NULL AND +last_seq<?5
         ORDER BY last_seq DESC
         LIMIT ?6",
    )?;
    let ids = stmt
        .query_map(
            params![
                s.owner_id,
                s.home_id,
                s.thread_id,
                s.agent_id,
                before_seq,
                limit as i64
            ],
            |r| r.get::<_, String>(0),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut turns = Vec::with_capacity(ids.len());
    for turn_id in ids.into_iter().rev() {
        turns.push(turn_by_id(c, s, &turn_id)?);
    }
    Ok(turns)
}

fn public_recent(c: &Connection, s: &Scope, limit: usize, before_seq: i64) -> Result<Vec<Turn>> {
    let mut stmt = c.prepare(
        "SELECT seq, turn_id, created_at_ms FROM public_messages
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3
           AND role='assistant' AND +seq<?4
         ORDER BY seq DESC",
    )?;
    let mut rows = stmt.query(params![s.owner_id, s.home_id, s.thread_id, before_seq])?;
    let mut seen_turns = std::collections::HashSet::new();
    let mut selected = Vec::with_capacity(limit);
    while let Some(row) = rows.next()? {
        let final_seq: i64 = row.get(0)?;
        let turn_id: String = row.get(1)?;
        let completed_at_ms: i64 = row.get(2)?;
        if seen_turns.insert(turn_id.clone()) {
            selected.push((turn_id, final_seq, completed_at_ms));
            if selected.len() >= limit {
                break;
            }
        }
    }
    let mut turns = Vec::with_capacity(selected.len());
    for (turn_id, final_seq, completed_at_ms) in selected.into_iter().rev() {
        let mut msg_stmt = c.prepare(
            "SELECT seq,message_id,turn_id,ordinal,role,content,lang,created_at_ms,0
             FROM public_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3
               AND turn_id=?4 AND seq<=?5
             ORDER BY ordinal ASC, seq ASC",
        )?;
        let messages = msg_stmt
            .query_map(
                params![s.owner_id, s.home_id, s.thread_id, turn_id, final_seq],
                row_message,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if !messages.is_empty() {
            turns.push(Turn {
                turn_id,
                completed_at_ms,
                messages,
            });
        }
    }
    Ok(turns)
}
pub(super) fn summary(c: &Connection, s: &Scope) -> Result<Summary> {
    Ok(c.query_row("SELECT text,through_seq,revision,updated_at_ms,document_json FROM summaries WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",params![s.owner_id,s.home_id,s.thread_id],|r|Ok(Summary{text:r.get(0)?,through_seq:r.get(1)?,revision:r.get(2)?,updated_at_ms:r.get(3)?,document:serde_json::from_str(&r.get::<_,String>(4)?).map_err(|e|rusqlite::Error::FromSqlConversionFailure(4,rusqlite::types::Type::Text,Box::new(e)))?})).optional()?.unwrap_or_default())
}
pub(super) fn shared_for_tier(
    c: &Connection,
    s: &Scope,
    tier: SecurityTier,
) -> Result<Vec<SharedCategory>> {
    shared_inner(c, s, false, tier)
}
pub(super) fn shared_snapshot(c: &Connection, s: &Scope) -> Result<Vec<SharedCategory>> {
    shared_inner(c, s, true, SecurityTier::Verified)
}
fn shared_inner(
    c: &Connection,
    s: &Scope,
    include_empty: bool,
    tier: SecurityTier,
) -> Result<Vec<SharedCategory>> {
    let allow_user = i32::from(tier.allows_user_memories());
    let sql = if include_empty {
        "SELECT m.id,s.category,m.value_json,m.create_time,s.revision,s.updated_at_ms
         FROM shared_category_state s LEFT JOIN shared_memories m
         ON m.owner_id=s.owner_id AND m.home_id=s.home_id AND m.category=s.category AND m.deleted_at_ms IS NULL
         WHERE s.home_id=?2 AND (
           (s.owner_id=?3 AND s.category IN ('device_aliases','clarification_defaults'))
           OR (?4=1 AND s.owner_id=?1 AND s.category IN ('media_preferences','volume_preference','locale_preference','reply_preferences'))
         )
         ORDER BY s.category, m.create_time ASC, m.updated_at_ms ASC,
                  CASE WHEN m.id GLOB 'c[0-9]*' THEN CAST(substr(m.id,2) AS INTEGER) ELSE 0 END ASC,
                  m.id ASC"
    } else {
        "SELECT m.id,m.category,m.value_json,m.create_time,s.revision,s.updated_at_ms
         FROM shared_memories m JOIN shared_category_state s
         ON s.owner_id=m.owner_id AND s.home_id=m.home_id AND s.category=m.category
         WHERE m.home_id=?2 AND m.deleted_at_ms IS NULL AND (
           (m.owner_id=?3 AND m.scope_type='home' AND m.category IN ('device_aliases','clarification_defaults'))
           OR (?4=1 AND m.owner_id=?1 AND m.scope_type='user' AND m.category IN ('media_preferences','volume_preference','locale_preference','reply_preferences'))
         )
         ORDER BY m.category, m.create_time ASC, m.updated_at_ms ASC,
                  CASE WHEN m.id GLOB 'c[0-9]*' THEN CAST(substr(m.id,2) AS INTEGER) ELSE 0 END ASC,
                  m.id ASC"
    };
    let mut stmt = c.prepare(sql)?;
    let mut grouped: std::collections::BTreeMap<String, (Vec<Value>, i64, i64)> =
        std::collections::BTreeMap::new();
    let rows = stmt.query_map(params![s.owner_id, s.home_id, HOME_SHARED_OWNER, allow_user], |r| {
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
pub(super) fn private_revision(c: &Connection, s: &Scope) -> Result<i64> {
    Ok(c.query_row(
        "SELECT revision FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
        params![s.owner_id, s.home_id, s.agent_id],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or(0))
}
pub(super) const PRIVATE_FULL_LOAD_THRESHOLD: usize = 256;
const PRIVATE_SELECT_COLS: &str = "id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json,namespace,memory_key,row_revision,event_start_ymd,event_end_ymd,temporal_kind";

fn row_private_entry_at(r: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<MemoryEntry> {
    Ok(MemoryEntry {
        id: r.get(offset)?,
        text: r.get(offset + 1)?,
        kind: MemoryKind::Memory,
        created_at_ms: r.get(offset + 3)?,
        create_time: r.get(offset + 4)?,
        validity_date: r.get(offset + 5)?,
        updated_at_ms: r.get(offset + 6)?,
        last_accessed_at_ms: r.get(offset + 7)?,
        source_thread_id: r.get(offset + 8)?,
        source_turn_id: r.get(offset + 9)?,
        user_asserted: r.get(offset + 10)?,
        evidence: r.get(offset + 11)?,
        recall_triggers: serde_json::from_str(&r.get::<_, String>(offset + 12)?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                offset + 12,
                rusqlite::types::Type::Text,
                Box::new(e),
            )
        })?,
        usage: serde_json::from_str(&r.get::<_, String>(offset + 13)?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                offset + 13,
                rusqlite::types::Type::Text,
                Box::new(e),
            )
        })?,
        namespace: r.get(offset + 14)?,
        memory_key: r.get(offset + 15)?,
        row_revision: r.get(offset + 16)?,
        event_start_ymd: r.get(offset + 17)?,
        event_end_ymd: r.get(offset + 18)?,
        temporal_kind: r.get(offset + 19)?,
    })
}

pub(super) fn private_state_meta(c: &Connection, s: &Scope) -> Result<(i64, u32)> {
    Ok(c.query_row(
        "SELECT revision,changes FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
        params![s.owner_id, s.home_id, s.agent_id],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?)),
    )
    .optional()?
    .unwrap_or((0, 0)))
}

pub(super) fn private_count(c: &Connection, s: &Scope) -> Result<usize> {
    let cnt: i64 = c.query_row(
        "SELECT count(*) FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
        params![s.owner_id, s.home_id, s.agent_id],
        |r| r.get(0),
    )?;
    Ok(cnt.max(0) as usize)
}

pub(super) type PrivateRowsWithMeta = (i64, u32, Vec<(i64, MemoryEntry)>);

pub(super) fn private_with_rowids(c: &Connection, s: &Scope) -> Result<PrivateRowsWithMeta> {
    let (revision, changes) = private_state_meta(c, s)?;
    let sql = format!(
        "SELECT rowid,{PRIVATE_SELECT_COLS} FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 ORDER BY id"
    );
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt
        .query_map(params![s.owner_id, s.home_id, s.agent_id], |r| {
            Ok((r.get::<_, i64>(0)?, row_private_entry_at(r, 1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok((revision, changes, rows))
}

pub(super) fn private_by_ids(c: &Connection, s: &Scope, ids: &[&str]) -> Result<Vec<(i64, MemoryEntry)>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(200) {
        let placeholders = (0..chunk.len())
            .map(|i| format!("?{}", i + 4))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT rowid,{PRIVATE_SELECT_COLS} FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id IN ({placeholders})"
        );
        let mut values: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 3);
        values.push(s.owner_id.clone().into());
        values.push(s.home_id.clone().into());
        values.push(s.agent_id.clone().into());
        for id in chunk {
            values.push((*id).to_owned().into());
        }
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(values), |r| {
                Ok((r.get::<_, i64>(0)?, row_private_entry_at(r, 1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        out.extend(rows);
    }
    Ok(out)
}

pub(super) fn private(c: &Connection, s: &Scope) -> Result<MemorySnapshot> {
    let (revision, changes) = private_state_meta(c, s)?;
    let sql = format!(
        "SELECT {PRIVATE_SELECT_COLS} FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 ORDER BY id"
    );
    let mut stmt = c.prepare(&sql)?;
    let entries = stmt
        .query_map(params![s.owner_id, s.home_id, s.agent_id], |r| {
            row_private_entry_at(r, 0)
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let total_entries = entries.len();
    Ok(MemorySnapshot {
        revision,
        changes_since_review: changes,
        entries,
        partial: false,
        total_entries,
    })
}

fn push_unique_entries(
    dest: &mut Vec<MemoryEntry>,
    seen: &mut std::collections::HashSet<String>,
    items: Vec<MemoryEntry>,
) {
    for item in items {
        if seen.insert(item.id.clone()) {
            dest.push(item);
        }
    }
}

fn query_private_fts(
    c: &Connection,
    s: &Scope,
    today_ymd: &str,
    queries: &[&str],
    lang: Option<crate::lang::Lang>,
    limit: usize,
) -> Result<Vec<MemoryEntry>> {
    let Some(match_expr) =
        fts::build_private_memory_match_query(&s.owner_id, &s.home_id, &s.agent_id, queries, lang)
    else {
        return Ok(Vec::new());
    };
    let sql = "SELECT pm.id,pm.text,pm.kind,pm.created_at_ms,pm.create_time,pm.validity_date,pm.updated_at_ms,pm.last_accessed_at_ms,pm.source_thread_id,pm.source_turn_id,pm.user_asserted,pm.evidence,pm.recall_triggers_json,pm.usage_json,pm.namespace,pm.memory_key,pm.row_revision,pm.event_start_ymd,pm.event_end_ymd,pm.temporal_kind
         FROM private_memories_fts
         JOIN private_memories pm ON pm.rowid = private_memories_fts.rowid
         WHERE private_memories_fts MATCH ?1
           AND pm.owner_id=?2 AND pm.home_id=?3 AND pm.agent_id=?4
           AND (pm.validity_date = '' OR pm.validity_date >= ?5)
         ORDER BY bm25(private_memories_fts, 0.0, 0.75, 0.60, 0.40, 0.45) ASC, pm.last_accessed_at_ms DESC
         LIMIT ?6";
    let mut stmt = c.prepare(sql)?;
    let rows = stmt
        .query_map(
            params![match_expr, s.owner_id, s.home_id, s.agent_id, today_ymd, limit as i64],
            |r| row_private_entry_at(r, 0),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn query_private_ordered(
    c: &Connection,
    s: &Scope,
    today_ymd: &str,
    order_sql: &str,
    extra_where: &str,
    limit: usize,
) -> Result<Vec<MemoryEntry>> {
    let sql = format!(
        "SELECT {PRIVATE_SELECT_COLS} FROM private_memories
         WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3
           AND (validity_date = '' OR validity_date >= ?4){extra_where}
         ORDER BY {order_sql}
         LIMIT ?5"
    );
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt
        .query_map(
            params![s.owner_id, s.home_id, s.agent_id, today_ymd, limit as i64],
            |r| row_private_entry_at(r, 0),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn query_private_by_event_window(
    c: &Connection,
    s: &Scope,
    today_ymd: &str,
    win_start_ymd: &str,
    win_end_ymd: &str,
    limit: usize,
) -> Result<Vec<MemoryEntry>> {
    let sql = format!(
        "SELECT {PRIVATE_SELECT_COLS} FROM private_memories
         WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3
           AND (validity_date = '' OR validity_date >= ?4)
           AND event_start_ymd != ''
           AND event_start_ymd <= ?5
           AND (CASE WHEN event_end_ymd != '' THEN event_end_ymd ELSE event_start_ymd END) >= ?6
         ORDER BY event_start_ymd DESC, updated_at_ms DESC, id ASC
         LIMIT ?7"
    );
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt
        .query_map(
            params![
                s.owner_id,
                s.home_id,
                s.agent_id,
                today_ymd,
                win_end_ymd,
                win_start_ymd,
                limit as i64
            ],
            |r| row_private_entry_at(r, 0),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(super) fn private_recall_candidates(
    c: &Connection,
    s: &Scope,
    today_ymd: &str,
    queries: &[&str],
    lang: Option<crate::lang::Lang>,
) -> Result<MemorySnapshot> {
    let total = private_count(c, s)?;
    if total <= PRIVATE_FULL_LOAD_THRESHOLD {
        return private(c, s);
    }
    let (revision, changes) = private_state_meta(c, s)?;
    let mut entries = Vec::with_capacity(360);
    let mut seen = std::collections::HashSet::with_capacity(360);
    push_unique_entries(&mut entries, &mut seen, query_private_fts(c, s, today_ymd, queries, lang, 256)?);
    if let Some(&raw_q) = queries.first() {
        if let Ok(today) = chrono::NaiveDate::parse_from_str(today_ymd, "%Y/%m/%d") {
            if let Ok(cal) = crate::dates::Calendar::new() {
                let ext = cal.extract_recall_dates_for_lang(raw_q, today, lang);
                for w in &ext.windows {
                    let ws = w.start.format("%Y-%m-%d").to_string();
                    let we = w.end.format("%Y-%m-%d").to_string();
                    push_unique_entries(
                        &mut entries,
                        &mut seen,
                        query_private_by_event_window(c, s, today_ymd, &ws, &we, 48)?,
                    );
                }
            }
        }
        if crate::retrieval::is_open_recommendation_advice_query(raw_q) {
            push_unique_entries(
                &mut entries,
                &mut seen,
                query_private_ordered(
                    c,
                    s,
                    today_ymd,
                    "updated_at_ms DESC, id ASC",
                    " AND (temporal_kind IN ('standing','recurring','duration_since') OR event_start_ymd = '')",
                    48,
                )?,
            );
        }
    }
    push_unique_entries(
        &mut entries,
        &mut seen,
        query_private_ordered(c, s, today_ymd, "last_accessed_at_ms DESC, id ASC", "", 32)?,
    );
    push_unique_entries(
        &mut entries,
        &mut seen,
        query_private_ordered(c, s, today_ymd, "updated_at_ms DESC, id ASC", "", 32)?,
    );
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(MemorySnapshot {
        revision,
        changes_since_review: changes,
        entries,
        partial: true,
        total_entries: total,
    })
}

pub(super) fn private_candidates_for_extract(
    c: &Connection,
    s: &Scope,
    today_ymd: &str,
    user_texts: &[&str],
    lang: Option<crate::lang::Lang>,
) -> Result<MemorySnapshot> {
    let total = private_count(c, s)?;
    if total <= PRIVATE_FULL_LOAD_THRESHOLD {
        return private(c, s);
    }
    let (revision, changes) = private_state_meta(c, s)?;
    let mut entries = Vec::with_capacity(256);
    let mut seen = std::collections::HashSet::with_capacity(256);
    push_unique_entries(&mut entries, &mut seen, query_private_fts(c, s, today_ymd, user_texts, lang, 180)?);
    push_unique_entries(
        &mut entries,
        &mut seen,
        query_private_ordered(c, s, today_ymd, "updated_at_ms DESC, id ASC", "", 32)?,
    );
    push_unique_entries(
        &mut entries,
        &mut seen,
        query_private_ordered(c, s, today_ymd, "last_accessed_at_ms DESC, id ASC", "", 32)?,
    );
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(MemorySnapshot {
        revision,
        changes_since_review: changes,
        entries,
        partial: true,
        total_entries: total,
    })
}

pub(super) fn private_candidates_for_dream(
    c: &Connection,
    s: &Scope,
    today_ymd: &str,
    dialogue_texts: &[&str],
    last_dream_at_ms: i64,
    lang: Option<crate::lang::Lang>,
) -> Result<MemorySnapshot> {
    let total = private_count(c, s)?;
    if total <= PRIVATE_FULL_LOAD_THRESHOLD {
        return private(c, s);
    }
    let (revision, changes) = private_state_meta(c, s)?;
    let mut entries = Vec::with_capacity(264);
    let mut seen = std::collections::HashSet::with_capacity(264);
    let changed = if last_dream_at_ms > 0 {
        let sql = format!(
            "SELECT {PRIVATE_SELECT_COLS} FROM private_memories
             WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3
               AND (validity_date = '' OR validity_date >= ?4)
               AND updated_at_ms > ?5
             ORDER BY updated_at_ms DESC, id ASC
             LIMIT 40"
        );
        let mut stmt = c.prepare(&sql)?;
        let out = stmt
            .query_map(
                params![s.owner_id, s.home_id, s.agent_id, today_ymd, last_dream_at_ms],
                |r| row_private_entry_at(r, 0),
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if out.is_empty() {
            query_private_ordered(c, s, today_ymd, "updated_at_ms DESC, id ASC", "", 40)?
        } else {
            out
        }
    } else {
        query_private_ordered(c, s, today_ymd, "updated_at_ms DESC, id ASC", "", 40)?
    };
    let mut query_buf: Vec<String> = Vec::with_capacity(changed.len() * 2 + dialogue_texts.len());
    for item in &changed {
        query_buf.push(item.text.clone());
        if !item.recall_triggers.is_empty() {
            query_buf.push(item.recall_triggers.join(" "));
        }
    }
    for text in dialogue_texts {
        if !text.trim().is_empty() {
            query_buf.push((*text).to_owned());
        }
    }
    push_unique_entries(&mut entries, &mut seen, changed);
    let qrefs: Vec<&str> = query_buf.iter().map(String::as_str).collect();
    push_unique_entries(&mut entries, &mut seen, query_private_fts(c, s, today_ymd, &qrefs, lang, 160)?);
    push_unique_entries(
        &mut entries,
        &mut seen,
        query_private_ordered(c, s, today_ymd, "updated_at_ms ASC, id ASC", "", 40)?,
    );
    push_unique_entries(
        &mut entries,
        &mut seen,
        query_private_ordered(c, s, today_ymd, "updated_at_ms DESC, id ASC", " AND recall_triggers_json = '[]'", 24)?,
    );
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(MemorySnapshot {
        revision,
        changes_since_review: changes,
        entries,
        partial: true,
        total_entries: total,
    })
}
pub(super) fn search(
    c: &Connection,
    s: &Scope,
    since: Option<i64>,
    until: Option<i64>,
    keywords: &[String],
    limit: usize,
    lang: Option<crate::lang::Lang>,
) -> Result<Vec<Message>> {
    let groups = keywords.iter().map(|k| vec![k.clone()]).collect::<Vec<_>>();
    let fts_match = fts::build_match_query(s, &groups, lang);
    let used_fts = fts_match.is_some();
    let mut sql = String::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(match_expr) = fts_match {
        sql.push_str(
            "SELECT m.seq,m.message_id,m.turn_id,m.ordinal,m.role,m.content,m.lang,m.created_at_ms,m.memory_extracted
             FROM private_messages_fts f
             CROSS JOIN private_messages m ON m.seq=f.rowid
             WHERE private_messages_fts MATCH ? AND m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=?",
        );
        values.push(match_expr.into());
    } else {
        sql.push_str(
            "SELECT m.seq,m.message_id,m.turn_id,m.ordinal,m.role,m.content,m.lang,m.created_at_ms,m.memory_extracted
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
    if !keywords.is_empty()
        && (!used_fts || keywords.iter().all(|k| crate::text_norm::contains_cjk(k)))
    {
        sql.push_str(" AND (");
        for (i, key) in keywords.iter().enumerate() {
            if i > 0 {
                sql.push_str(" OR ");
            }
            sql.push_str("instr(m.content_folded,?)>0");
            values.push(crate::text_norm::fold_for_search(key).into());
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
    lang: Option<crate::lang::Lang>,
) -> Result<Vec<Turn>> {
    if keywords.is_empty() && ranges.iter().any(|(a, b)| a.is_none() && b.is_none()) {
        let mut turns = recent_before(c, s, false, limit, i64::MAX)?;
        turns.reverse();
        return Ok(turns);
    }
    let fts_match = fts::build_match_query(s, keywords, lang);
    let used_fts = fts_match.is_some();
    let mut sql = String::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(match_expr) = fts_match {
        sql.push_str(
            "SELECT m.turn_id, t.completed_at_ms, t.last_seq
             FROM private_messages_fts f
             CROSS JOIN private_messages m ON m.seq=f.rowid
             JOIN turns t ON (t.owner_id=m.owner_id AND t.home_id=m.home_id AND t.thread_id=m.thread_id AND t.agent_id=m.agent_id AND t.turn_id=m.turn_id)
             WHERE private_messages_fts MATCH ? AND m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=? AND t.completed_at_ms IS NOT NULL AND m.seq<=t.last_seq AND (",
        );
        values.push(match_expr.into());
    } else {
        sql.push_str(
            "SELECT m.turn_id, t.completed_at_ms, t.last_seq
             FROM private_messages m
             JOIN turns t ON (t.owner_id=m.owner_id AND t.home_id=m.home_id AND t.thread_id=m.thread_id AND t.agent_id=m.agent_id AND t.turn_id=m.turn_id)
             WHERE m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=? AND t.completed_at_ms IS NOT NULL AND m.seq<=t.last_seq AND (",
        );
    }
    values.push(s.owner_id.clone().into());
    values.push(s.home_id.clone().into());
    values.push(s.thread_id.clone().into());
    values.push(s.agent_id.clone().into());
    append_range_filter(&mut sql, &mut values, ranges);
    sql.push(')');
    let apply_instr = !keywords.is_empty()
        && (!used_fts
            || keywords
                .iter()
                .all(|group| group.iter().any(|term| crate::text_norm::contains_cjk(term))));
    if apply_instr {
        sql.push_str(" AND (");
        for (i, k) in keywords.iter().enumerate() {
            if i > 0 {
                sql.push_str(" OR ");
            }
            sql.push('(');
            let mut emitted = 0usize;
            for term in k {
                if used_fts {
                    if !crate::text_norm::contains_cjk(term) {
                        continue;
                    }
                    let folded = crate::text_norm::fold_for_search(term);
                    let mut cjk_runs: Vec<String> = Vec::new();
                    let mut run = String::new();
                    for ch in folded.chars() {
                        if crate::text_norm::is_cjk_char(ch) {
                            run.push(ch);
                        } else if !run.is_empty() {
                            if run.chars().count() >= 2 {
                                cjk_runs.push(std::mem::take(&mut run));
                            } else {
                                run.clear();
                            }
                        }
                    }
                    if run.chars().count() >= 2 {
                        cjk_runs.push(run);
                    }
                    for sub in cjk_runs {
                        if emitted > 0 {
                            sql.push_str(" AND ");
                        }
                        sql.push_str("instr(m.content_folded,?)>0");
                        values.push(sub.into());
                        emitted += 1;
                    }
                    continue;
                }
                if emitted > 0 {
                    sql.push_str(" AND ");
                }
                sql.push_str("instr(m.content_folded,?)>0");
                values.push(crate::text_norm::fold_for_search(term).into());
                emitted += 1;
            }
            if emitted == 0 {
                sql.push_str("1=1");
            }
            sql.push(')');
        }
        sql.push(')');
    }
    let candidate_limit = limit.saturating_mul(16).clamp(256, 1024) as i64;
    sql.push_str(" ORDER BY m.created_at_ms DESC,m.seq DESC LIMIT ?");
    values.push(candidate_limit.into());
    collect_turns_from_sql(c, s, &sql, values, limit)
}

fn collect_turns_from_sql(
    c: &Connection,
    s: &Scope,
    sql: &str,
    values: Vec<rusqlite::types::Value>,
    limit: usize,
) -> Result<Vec<Turn>> {
    let mut stmt = c.prepare(sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
    let mut seen_turns = std::collections::BTreeMap::<String, (i64, i64)>::new();
    while let Some(row) = rows.next()? {
        let turn_id: String = row.get(0)?;
        if seen_turns.contains_key(&turn_id) {
            continue;
        }
        let completed_at_ms: i64 = row.get(1)?;
        let last_seq: i64 = row.get(2)?;
        seen_turns.insert(turn_id, (completed_at_ms, last_seq));
        if seen_turns.len() >= limit {
            break;
        }
    }
    drop(rows);
    drop(stmt);
    let mut ordered = seen_turns.into_iter().collect::<Vec<_>>();
    ordered.sort_by(|(_, (ts_a, seq_a)), (_, (ts_b, seq_b))| {
        ts_b.cmp(ts_a).then_with(|| seq_b.cmp(seq_a))
    });
    ordered
        .into_iter()
        .take(limit)
        .map(|(turn_id, _)| turn_by_id(c, s, &turn_id))
        .collect()
}

pub(super) fn search_turns_fts_bm25(
    c: &Connection,
    s: &Scope,
    ranges: &[(Option<i64>, Option<i64>)],
    terms: &[String],
    limit: usize,
    lang: Option<crate::lang::Lang>,
) -> Result<Vec<Turn>> {
    let has_date_bounds = ranges.iter().any(|(a, b)| a.is_some() || b.is_some());
    if let Some(match_expr) = fts::build_fallback_match_query(s, terms, lang) {
        let candidate_limit = limit.saturating_mul(8).clamp(256, 1024) as i64;
        let mut sql = String::from(
            "SELECT m.turn_id, t.completed_at_ms, t.last_seq, bm25(private_messages_fts, 0.0, 1.0) AS rank_score
             FROM private_messages_fts
             CROSS JOIN private_messages m ON m.seq=private_messages_fts.rowid
             JOIN turns t ON (t.owner_id=m.owner_id AND t.home_id=m.home_id AND t.thread_id=m.thread_id AND t.agent_id=m.agent_id AND t.turn_id=m.turn_id)
             WHERE private_messages_fts MATCH ? AND m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=? AND t.completed_at_ms IS NOT NULL AND m.seq<=t.last_seq AND (",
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
        let mut best_by_turn = std::collections::BTreeMap::<String, (f64, i64, i64)>::new();
        while let Some(row) = rows.next()? {
            let turn_id: String = row.get(0)?;
            if best_by_turn.contains_key(&turn_id) {
                continue;
            }
            let completed_at_ms: i64 = row.get(1)?;
            let last_seq: i64 = row.get(2)?;
            let rank_score: f64 = row.get(3)?;
            best_by_turn.insert(turn_id, (rank_score, completed_at_ms, last_seq));
            if best_by_turn.len() >= limit {
                break;
            }
        }
        drop(rows);
        drop(stmt);
        let mut ranked = best_by_turn.into_iter().collect::<Vec<_>>();
        ranked.sort_by(
            |(_, (score_a, ts_a, seq_a)), (_, (score_b, ts_b, seq_b))| {
                score_a
                    .total_cmp(score_b)
                    .then_with(|| ts_b.cmp(ts_a))
                    .then_with(|| seq_b.cmp(seq_a))
            },
        );
        return ranked
            .into_iter()
            .take(limit)
            .map(|(turn_id, _)| turn_by_id(c, s, &turn_id))
            .collect();
    }
    if !terms.is_empty() || has_date_bounds {
        let candidate_limit = limit.saturating_mul(16).clamp(256, 1024) as i64;
        let mut sql = String::from(
            "SELECT m.turn_id, t.completed_at_ms, t.last_seq
             FROM private_messages m
             JOIN turns t ON (t.owner_id=m.owner_id AND t.home_id=m.home_id AND t.thread_id=m.thread_id AND t.agent_id=m.agent_id AND t.turn_id=m.turn_id)
             WHERE m.owner_id=? AND m.home_id=? AND m.thread_id=? AND m.agent_id=? AND t.completed_at_ms IS NOT NULL AND m.seq<=t.last_seq AND (",
        );
        let mut values: Vec<rusqlite::types::Value> = vec![
            s.owner_id.clone().into(),
            s.home_id.clone().into(),
            s.thread_id.clone().into(),
            s.agent_id.clone().into(),
        ];
        append_range_filter(&mut sql, &mut values, ranges);
        if !terms.is_empty() {
            sql.push_str(") AND (");
            for (i, term) in terms.iter().enumerate() {
                if i > 0 {
                    sql.push_str(" OR ");
                }
                sql.push_str("instr(m.content_folded,?)>0");
                values.push(crate::text_norm::fold_for_search(term).into());
            }
        }
        sql.push_str(") ORDER BY m.created_at_ms DESC, m.seq DESC LIMIT ?");
        values.push(candidate_limit.into());
        return collect_turns_from_sql(c, s, &sql, values, limit);
    }
    Ok(Vec::new())
}

pub(super) fn completed_turn_count(c: &Connection, s: &Scope) -> Result<usize> {
    let count: i64 = c.query_row(
        "SELECT COUNT(*) FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND agent_id=?4 AND completed_at_ms IS NOT NULL",
        params![s.owner_id, s.home_id, s.thread_id, s.agent_id],
        |r| r.get(0),
    )?;
    Ok(count.max(0) as usize)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn search_turns_fallback_dual(
    c: &Connection,
    s: &Scope,
    ranges: &[(Option<i64>, Option<i64>)],
    cur_terms: &[String],
    ctx_terms: &[String],
    cur_limit: usize,
    ctx_limit: usize,
    lang: Option<crate::lang::Lang>,
) -> Result<(Vec<Turn>, Vec<Turn>, usize)> {
    let total_turns = completed_turn_count(c, s)?;
    let cur_turns = if cur_terms.is_empty() || cur_limit == 0 {
        Vec::new()
    } else {
        search_turns_fts_bm25(c, s, ranges, cur_terms, cur_limit, lang)?
    };
    let ctx_turns = if ctx_terms.is_empty() || ctx_limit == 0 {
        Vec::new()
    } else {
        search_turns_fts_bm25(c, s, ranges, ctx_terms, ctx_limit, lang)?
    };
    Ok((cur_turns, ctx_turns, total_turns))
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
