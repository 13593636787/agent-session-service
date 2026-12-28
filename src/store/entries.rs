use super::{
    threads::{has_implicit_legacy_thread, load_public_thread_raw, require_thread_access, validate_thread_id},
    *,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const CLEANUP_BATCH_LIMIT: i64 = 500;
const CLEANUP_MAX_BATCHES: usize = 20;
const MAX_ENTRY_KINDS_FILTER: usize = 32;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivateEntry {
    pub entry_seq: i64,
    pub scope_key: String,
    pub thread_id: Option<String>,
    pub agent_id: String,
    pub parent_turn_id: String,
    pub parent_message_id: Option<String>,
    pub sub_task_id: Option<String>,
    pub entry_kind: String,
    pub payload: Value,
    pub expires_at_ms: Option<i64>,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WritePrivateEntryInput {
    pub home_id: Option<String>,
    pub agent_id: Option<String>,
    pub thread_id: Option<String>,
    pub ephemeral_session_id: Option<String>,
    pub parent_turn_id: String,
    pub parent_message_id: Option<String>,
    pub sub_task_id: Option<String>,
    pub entry_kind: String,
    pub payload: Value,
    pub idempotency_key: String,
    pub expires_at_ms: Option<i64>,
    pub ttl_ms: Option<i64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClearPrivateEntriesInput {
    pub home_id: Option<String>,
    pub agent_id: Option<String>,
    pub thread_id: Option<String>,
    pub ephemeral_session_id: Option<String>,
    pub entry_kinds: Option<Vec<String>>,
    pub parent_turn_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListPrivateEntriesInput {
    pub home_id: Option<String>,
    pub agent_id: Option<String>,
    pub thread_id: Option<String>,
    pub ephemeral_session_id: Option<String>,
    pub limit: Option<usize>,
    pub entry_kinds: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReport {
    pub expired_entries: usize,
    pub superseded_entries: usize,
    pub expired_tombstones: usize,
    #[serde(default)]
    pub expired_private_memories: usize,
}

fn validate_entry_kind(raw: &str) -> Result<()> {
    if raw.is_empty()
        || raw.len() > 64
        || raw.trim() != raw
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::Invalid("invalid_entry_kind"));
    }
    Ok(())
}

fn validate_id_opt(raw: Option<&str>, max_len: usize, err: &'static str) -> Result<()> {
    if let Some(v) = raw {
        if v.is_empty() || v.len() > max_len || v.trim() != v || v.chars().any(char::is_control) {
            return Err(Error::Invalid(err));
        }
    }
    Ok(())
}

fn row_private_entry(r: &rusqlite::Row<'_>) -> rusqlite::Result<PrivateEntry> {
    let payload_raw: String = r.get(8)?;
    let payload = serde_json::from_str(&payload_raw).unwrap_or(Value::Null);
    Ok(PrivateEntry {
        entry_seq: r.get(0)?,
        scope_key: r.get(1)?,
        thread_id: r.get(2)?,
        agent_id: r.get(3)?,
        parent_turn_id: r.get(4)?,
        parent_message_id: r.get(5)?,
        sub_task_id: r.get(6)?,
        entry_kind: r.get(7)?,
        payload,
        expires_at_ms: r.get(9)?,
        created_at_ms: r.get(10)?,
    })
}

fn resolve_entry_scope(
    thread_id: Option<&str>,
    ephemeral_session_id: Option<&str>,
) -> Result<(Option<String>, String)> {
    match (thread_id, ephemeral_session_id) {
        (Some(tid), None) => {
            validate_thread_id(tid)?;
            Ok((Some(tid.to_owned()), format!("thread:{tid}")))
        }
        (None, Some(sid)) => {
            validate_ephemeral_session_id(sid)?;
            Ok((None, format!("ephemeral:{sid}")))
        }
        _ => Err(Error::Invalid("invalid_entry_scope")),
    }
}

pub(super) fn write_private_entry(
    c: &mut Connection,
    p: &CallerPrincipal,
    input: &WritePrivateEntryInput,
) -> Result<Value> {
    let (thread_opt, scope_key) = resolve_entry_scope(
        input.thread_id.as_deref(),
        input.ephemeral_session_id.as_deref(),
    )?;
    validate_turn_id(&input.parent_turn_id)?;
    validate_id_opt(
        input.parent_message_id.as_deref(),
        MAX_MESSAGE_ID_BYTES,
        "invalid_parent_message_id",
    )?;
    validate_id_opt(input.sub_task_id.as_deref(), 128, "invalid_sub_task_id")?;
    validate_entry_kind(&input.entry_kind)?;
    validate_id_opt(Some(&input.idempotency_key), 256, "invalid_idempotency_key")?;
    let payload_json =
        serde_json::to_string(&input.payload).map_err(|_| Error::Invalid("invalid_payload"))?;
    if payload_json.len() > MAX_PAYLOAD_JSON_BYTES {
        return Err(Error::Invalid("payload_too_large"));
    }

    let now = now_ms();
    let expires_at_ms = if thread_opt.is_some() {
        if input.expires_at_ms.is_some() || input.ttl_ms.is_some() {
            return Err(Error::Invalid("thread_entry_cannot_expire"));
        }
        None
    } else {
        match (input.expires_at_ms, input.ttl_ms) {
            (Some(_), Some(_)) => return Err(Error::Invalid("invalid_expiry")),
            (Some(exp), None) => {
                if exp <= now || exp > now.saturating_add(MAX_EPHEMERAL_TTL_MS) {
                    return Err(Error::Invalid("invalid_expiry"));
                }
                Some(exp)
            }
            (None, Some(ttl)) => {
                if ttl <= 0 || ttl > MAX_EPHEMERAL_TTL_MS {
                    return Err(Error::Invalid("invalid_expiry"));
                }
                Some(now.saturating_add(ttl))
            }
            (None, None) => Some(now.saturating_add(MAX_EPHEMERAL_TTL_MS)),
        }
    };

    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some(ref tid) = thread_opt {
        let _ = require_thread_access(&tx, p, tid)?;
    }

    if thread_opt.is_none() {
        tx.execute(
            "DELETE FROM agent_private_entries
             WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND agent_id=?4 AND scope_key=?5
               AND expires_at_ms IS NOT NULL AND expires_at_ms<=?6",
            params![
                p.owner_id,
                p.home_id,
                p.security_tier.as_str(),
                p.agent_id,
                scope_key,
                now
            ],
        )?;
    }

    let existing: Option<(PrivateEntry, Option<String>)> = tx
        .query_row(
            "SELECT entry_seq,scope_key,thread_id,agent_id,parent_turn_id,parent_message_id,sub_task_id,entry_kind,payload_json,expires_at_ms,created_at_ms,superseded_by_turn_id
             FROM agent_private_entries
             WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND agent_id=?4 AND scope_key=?5 AND idempotency_key=?6",
            params![
                p.owner_id,
                p.home_id,
                p.security_tier.as_str(),
                p.agent_id,
                scope_key,
                input.idempotency_key
            ],
            |r| Ok((row_private_entry(r)?, r.get(11)?)),
        )
        .optional()?;

    if let Some((old, superseded)) = existing {
        if old.parent_turn_id == input.parent_turn_id
            && old.parent_message_id == input.parent_message_id
            && old.sub_task_id == input.sub_task_id
            && old.entry_kind == input.entry_kind
            && old.payload == input.payload
        {
            tx.commit()?;
            return Ok(json!({
                "duplicate": true,
                "superseded": superseded.is_some(),
                "supersededByTurnId": superseded,
                "entry": old
            }));
        }
        return Err(Error::Conflict("idempotency_conflict"));
    }

    if thread_opt.is_none() {
        let has_active_in_scope: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_private_entries
             WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND agent_id=?4 AND scope_key=?5
               AND superseded_by_turn_id IS NULL AND expires_at_ms > ?6)",
            params![
                p.owner_id,
                p.home_id,
                p.security_tier.as_str(),
                p.agent_id,
                scope_key,
                now
            ],
            |r| r.get(0),
        )?;
        if !has_active_in_scope {
            tx.execute(
                "DELETE FROM agent_private_entries
                 WHERE entry_seq IN (
                   SELECT entry_seq FROM agent_private_entries
                   WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3
                     AND thread_id IS NULL AND expires_at_ms IS NOT NULL AND expires_at_ms <= ?4
                   LIMIT 500
                 )",
                params![
                    p.owner_id,
                    p.home_id,
                    p.security_tier.as_str(),
                    now
                ],
            )?;
            let active_sessions: i64 = tx.query_row(
                "SELECT count(*) FROM (
                   SELECT DISTINCT agent_id, scope_key FROM agent_private_entries
                   WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3
                     AND thread_id IS NULL AND superseded_by_turn_id IS NULL AND expires_at_ms > ?4
                 )",
                params![
                    p.owner_id,
                    p.home_id,
                    p.security_tier.as_str(),
                    now
                ],
                |r| r.get(0),
            )?;
            if active_sessions >= EPHEMERAL_ACTIVE_SESSIONS_LIMIT as i64 {
                return Err(Error::Capacity);
            }
        }
    }

    tx.execute(
        "INSERT INTO agent_private_entries(owner_id,home_id,security_tier,scope_key,thread_id,agent_id,parent_turn_id,parent_message_id,sub_task_id,entry_kind,payload_json,superseded_by_turn_id,superseded_at_ms,expires_at_ms,idempotency_key,created_at_ms)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,NULL,NULL,?12,?13,?14)",
        params![
            p.owner_id,
            p.home_id,
            p.security_tier.as_str(),
            scope_key,
            thread_opt,
            p.agent_id,
            input.parent_turn_id,
            input.parent_message_id,
            input.sub_task_id,
            input.entry_kind,
            payload_json,
            expires_at_ms,
            input.idempotency_key,
            now
        ],
    )?;
    let seq = tx.last_insert_rowid();

    let cap = if thread_opt.is_some() {
        THREAD_PRIVATE_ENTRY_LIMIT as i64
    } else {
        EPHEMERAL_PRIVATE_ENTRY_LIMIT as i64
    };
    tx.execute(
        "DELETE FROM agent_private_entries
         WHERE entry_seq IN (
           SELECT entry_seq FROM agent_private_entries
           WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND agent_id=?4 AND scope_key=?5
             AND superseded_by_turn_id IS NULL
           ORDER BY entry_seq DESC
           LIMIT -1 OFFSET ?6
         )",
        params![
            p.owner_id,
            p.home_id,
            p.security_tier.as_str(),
            p.agent_id,
            scope_key,
            cap
        ],
    )?;

    let stored = tx.query_row(
        "SELECT entry_seq,scope_key,thread_id,agent_id,parent_turn_id,parent_message_id,sub_task_id,entry_kind,payload_json,expires_at_ms,created_at_ms
         FROM agent_private_entries WHERE entry_seq=?1",
        [seq],
        row_private_entry,
    )?;
    tx.commit()?;
    Ok(json!({
        "duplicate": false,
        "entry": stored
    }))
}

pub(super) fn clear_private_entries(
    c: &mut Connection,
    p: &CallerPrincipal,
    input: &ClearPrivateEntriesInput,
) -> Result<Value> {
    let (thread_opt, scope_key) = resolve_entry_scope(
        input.thread_id.as_deref(),
        input.ephemeral_session_id.as_deref(),
    )?;
    if let Some(ref pt) = input.parent_turn_id {
        validate_turn_id(pt)?;
    }
    if let Some(ref kinds) = input.entry_kinds {
        if kinds.is_empty() || kinds.len() > MAX_ENTRY_KINDS_FILTER {
            return Err(Error::Invalid("invalid_entry_kinds"));
        }
        for k in kinds {
            validate_entry_kind(k)?;
        }
    }

    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some(ref tid) = thread_opt {
        match require_thread_access(&tx, p, tid) {
            Ok(_) => {}
            Err(Error::NotFound) => {
                tx.commit()?;
                return Ok(json!({"scopeKey": scope_key, "deletedCount": 0}));
            }
            Err(err) => return Err(err),
        }
    }

    let deleted = if let Some(ref kinds) = input.entry_kinds {
        let mut total = 0_usize;
        for kind in kinds {
            let n = if let Some(ref pt) = input.parent_turn_id {
                tx.execute(
                    "DELETE FROM agent_private_entries
                     WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND agent_id=?4 AND scope_key=?5
                       AND entry_kind=?6 AND parent_turn_id=?7",
                    params![
                        p.owner_id,
                        p.home_id,
                        p.security_tier.as_str(),
                        p.agent_id,
                        scope_key,
                        kind,
                        pt
                    ],
                )?
            } else {
                tx.execute(
                    "DELETE FROM agent_private_entries
                     WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND agent_id=?4 AND scope_key=?5
                       AND entry_kind=?6",
                    params![
                        p.owner_id,
                        p.home_id,
                        p.security_tier.as_str(),
                        p.agent_id,
                        scope_key,
                        kind
                    ],
                )?
            };
            total += n;
        }
        total
    } else if let Some(ref pt) = input.parent_turn_id {
        tx.execute(
            "DELETE FROM agent_private_entries
             WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND agent_id=?4 AND scope_key=?5
               AND parent_turn_id=?6",
            params![
                p.owner_id,
                p.home_id,
                p.security_tier.as_str(),
                p.agent_id,
                scope_key,
                pt
            ],
        )?
    } else {
        tx.execute(
            "DELETE FROM agent_private_entries
             WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND agent_id=?4 AND scope_key=?5",
            params![
                p.owner_id,
                p.home_id,
                p.security_tier.as_str(),
                p.agent_id,
                scope_key
            ],
        )?
    };
    tx.commit()?;
    Ok(json!({
        "scopeKey": scope_key,
        "deletedCount": deleted
    }))
}

pub(super) const CLEANUP_MAX_ROUNDS: usize = CLEANUP_MAX_BATCHES;

pub(super) type DeletedPrivateKey = (String, String, String, String);

pub(super) fn cleanup_expired_records_batch(
    c: &mut Connection,
    now_ms: i64,
) -> Result<(CleanupReport, Vec<DeletedPrivateKey>, bool)> {
    let superseded_cutoff = now_ms.saturating_sub(SUPERSEDED_ENTRY_RETENTION_MS);
    let tombstone_cutoff = now_ms.saturating_sub(SHARED_TOMBSTONE_RETENTION_MS);
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let expired_entries = tx.execute(
        "DELETE FROM agent_private_entries
         WHERE entry_seq IN (
           SELECT entry_seq FROM agent_private_entries
           WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= ?1
           ORDER BY expires_at_ms ASC
           LIMIT ?2
         )",
        params![now_ms, CLEANUP_BATCH_LIMIT],
    )?;
    let superseded_entries = tx.execute(
        "DELETE FROM agent_private_entries
         WHERE entry_seq IN (
           SELECT entry_seq FROM agent_private_entries
           WHERE superseded_by_turn_id IS NOT NULL AND superseded_at_ms <= ?1
           ORDER BY superseded_at_ms ASC
           LIMIT ?2
         )",
        params![superseded_cutoff, CLEANUP_BATCH_LIMIT],
    )?;
    let expired_shared_tombstones = tx.execute(
        "DELETE FROM shared_memories
         WHERE rowid IN (
           SELECT rowid FROM shared_memories
           WHERE deleted_at_ms IS NOT NULL AND deleted_at_ms <= ?1
           ORDER BY deleted_at_ms ASC
           LIMIT ?2
         )",
        params![tombstone_cutoff, CLEANUP_BATCH_LIMIT],
    )?;
    let expired_thread_tombstones = tx.execute(
        "DELETE FROM thread_deletions
         WHERE deletion_seq IN (
           SELECT deletion_seq FROM thread_deletions
           WHERE deleted_at_ms <= ?1
           ORDER BY deleted_at_ms ASC
           LIMIT ?2
         )",
        params![tombstone_cutoff, CLEANUP_BATCH_LIMIT],
    )?;
    let expired_tombstones = expired_shared_tombstones + expired_thread_tombstones;
    let expired_private_cutoff_ymd = date_string_from_ms(tombstone_cutoff);
    let expired_private_targets: Vec<(i64, String, String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT rowid, owner_id, home_id, agent_id, id FROM private_memories
             WHERE validity_date != '' AND validity_date < ?1
             ORDER BY validity_date ASC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![expired_private_cutoff_ymd, CLEANUP_BATCH_LIMIT], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    let mut expired_private_memories = 0usize;
    let mut affected_scopes = std::collections::BTreeSet::new();
    let mut deleted_private_keys = Vec::with_capacity(expired_private_targets.len());
    for (rowid, owner_id, home_id, agent_id, id) in expired_private_targets {
        let n = tx.execute("DELETE FROM private_memories WHERE rowid=?1", [rowid])?;
        if n > 0 {
            expired_private_memories += n;
            affected_scopes.insert((owner_id.clone(), home_id.clone(), agent_id.clone()));
            deleted_private_keys.push((owner_id, home_id, agent_id, id));
        }
    }
    for (owner_id, home_id, agent_id) in affected_scopes {
        tx.execute(
            "UPDATE private_state SET revision = revision + 1
             WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![owner_id, home_id, agent_id],
        )?;
    }
    tx.commit()?;
    let has_more = (expired_entries as i64) >= CLEANUP_BATCH_LIMIT
        || (superseded_entries as i64) >= CLEANUP_BATCH_LIMIT
        || (expired_shared_tombstones as i64) >= CLEANUP_BATCH_LIMIT
        || (expired_thread_tombstones as i64) >= CLEANUP_BATCH_LIMIT
        || (expired_private_memories as i64) >= CLEANUP_BATCH_LIMIT;
    Ok((
        CleanupReport {
            expired_entries,
            superseded_entries,
            expired_tombstones,
            expired_private_memories,
        },
        deleted_private_keys,
        has_more,
    ))
}

pub(super) fn list_private_entries(
    c: &rusqlite::Transaction<'_>,
    p: &CallerPrincipal,
    input: &ListPrivateEntriesInput,
) -> Result<Value> {
    let (thread_opt, scope_key) = resolve_entry_scope(
        input.thread_id.as_deref(),
        input.ephemeral_session_id.as_deref(),
    )?;
    let limit = input.limit.unwrap_or(50);
    if limit == 0 || limit > THREAD_PRIVATE_ENTRY_LIMIT {
        return Err(Error::Invalid("invalid_limit"));
    }
    let parsed_kinds: Option<Vec<String>> = match input.entry_kinds.as_deref() {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                let list: Vec<String> = trimmed
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .collect();
                if list.len() > MAX_ENTRY_KINDS_FILTER {
                    return Err(Error::Invalid("invalid_entry_kinds"));
                }
                for k in &list {
                    validate_entry_kind(k)?;
                }
                Some(list)
            }
        }
    };

    let mut load_entries = true;
    if let Some(ref tid) = thread_opt {
        if let Some(t) = load_public_thread_raw(c, &p.owner_id, &p.home_id, tid)? {
            if t.security_tier != p.security_tier.as_str() {
                return Err(Error::Forbidden);
            }
        } else if !p.security_tier.is_verified()
            && has_implicit_legacy_thread(c, &p.owner_id, &p.home_id, tid)?
        {
            return Err(Error::Forbidden);
        } else {
            load_entries = false;
        }
    }

    let now = now_ms();
    let entries: Vec<PrivateEntry> = if !load_entries {
        Vec::new()
    } else if let Some(ref kinds) = parsed_kinds {
        let placeholders = (0..kinds.len())
            .map(|i| format!("?{}", i + 8))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT entry_seq,scope_key,thread_id,agent_id,parent_turn_id,parent_message_id,sub_task_id,entry_kind,payload_json,expires_at_ms,created_at_ms
             FROM agent_private_entries
             WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND agent_id=?4 AND scope_key=?5
               AND superseded_by_turn_id IS NULL
               AND (expires_at_ms IS NULL OR expires_at_ms > ?6)
               AND entry_kind IN ({placeholders})
             ORDER BY entry_seq DESC
             LIMIT ?7"
        );
        let mut sql_params: Vec<rusqlite::types::Value> = vec![
            rusqlite::types::Value::Text(p.owner_id.clone()),
            rusqlite::types::Value::Text(p.home_id.clone()),
            rusqlite::types::Value::Text(p.security_tier.as_str().to_owned()),
            rusqlite::types::Value::Text(p.agent_id.clone()),
            rusqlite::types::Value::Text(scope_key.clone()),
            rusqlite::types::Value::Integer(now),
            rusqlite::types::Value::Integer(limit as i64),
        ];
        for k in kinds {
            sql_params.push(rusqlite::types::Value::Text(k.clone()));
        }
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt
            .query_map(rusqlite::params_from_iter(sql_params), row_private_entry)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.reverse();
        rows
    } else {
        let mut stmt = c.prepare(
            "SELECT entry_seq,scope_key,thread_id,agent_id,parent_turn_id,parent_message_id,sub_task_id,entry_kind,payload_json,expires_at_ms,created_at_ms
             FROM agent_private_entries
             WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND agent_id=?4 AND scope_key=?5
               AND superseded_by_turn_id IS NULL
               AND (expires_at_ms IS NULL OR expires_at_ms > ?6)
             ORDER BY entry_seq DESC
             LIMIT ?7",
        )?;
        let mut rows = stmt
            .query_map(
                params![
                    p.owner_id,
                    p.home_id,
                    p.security_tier.as_str(),
                    p.agent_id,
                    scope_key,
                    now,
                    limit as i64
                ],
                row_private_entry,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.reverse();
        rows
    };

    Ok(json!({
        "scopeKey": scope_key,
        "entries": entries
    }))
}
