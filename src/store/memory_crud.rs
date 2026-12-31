use super::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MAX_PUBLIC_VALUE_BYTES: usize = 16 * 1024;
pub const MAX_SHARED_ACTIVE_PER_PARTITION: i64 = 500;
pub const MAX_SHARED_TOMBSTONES_PAGE: usize = 500;
pub const MAX_PRIVATE_LIST_LIMIT: usize = 200;

pub const PUBLIC_MEMORY_CATEGORIES: &[&str] = &[
    "device_aliases",
    "clarification_defaults",
    "media_preferences",
    "volume_preference",
    "locale_preference",
    "reply_preferences",
];

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ListPublicMemoriesInput {
    pub home_id: Option<String>,
    pub category: Option<String>,
    pub scope_type: Option<String>,
    pub include_tombstones_since_ms: Option<i64>,
    pub tombstone_cursor: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertPublicMemoryInput {
    pub home_id: Option<String>,
    pub agent_id: Option<String>,
    pub memory_id: Option<String>,
    pub category: String,
    pub scope_type: Option<String>,
    pub memory_key: Option<String>,
    pub value: Value,
    pub expected_revision: Option<i64>,
    pub source_turn_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct DeletePublicMemoryInput {
    pub home_id: Option<String>,
    pub memory_id: Option<String>,
    pub category: Option<String>,
    pub scope_type: Option<String>,
    pub expected_revision: Option<i64>,
    #[serde(default)]
    pub all: bool,
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ListPrivateMemoriesInput {
    pub home_id: Option<String>,
    pub agent_id: Option<String>,
    pub namespace: Option<String>,
    pub memory_key: Option<String>,
    pub id: Option<String>,
    #[serde(default)]
    pub include_expired: bool,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertPrivateMemoryInput {
    pub home_id: Option<String>,
    pub agent_id: Option<String>,
    pub id: Option<String>,
    pub namespace: Option<String>,
    pub memory_key: Option<String>,
    pub text: String,
    pub recall_triggers: Option<Vec<String>>,
    pub validity_date: Option<String>,
    pub expected_revision: Option<i64>,
    pub source_thread_id: Option<String>,
    pub source_turn_id: Option<String>,
    pub lang: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct DeletePrivateMemoryInput {
    pub home_id: Option<String>,
    pub agent_id: Option<String>,
    pub id: Option<String>,
    pub namespace: Option<String>,
    pub memory_key: Option<String>,
    pub expected_revision: Option<i64>,
    #[serde(default)]
    pub all: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PublicMemoryItem {
    pub memory_id: String,
    pub id: String,
    pub category: String,
    pub scope_type: String,
    pub memory_key: String,
    pub value: Value,
    pub create_time: String,
    pub revision: i64,
    pub updated_at_ms: i64,
    pub source_agent_id: String,
    pub source_turn_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PrivateMemoryRecord {
    pub id: String,
    pub text: String,
    pub namespace: String,
    pub memory_key: String,
    pub recall_triggers: Vec<String>,
    pub validity_date: String,
    pub create_time: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub last_accessed_at_ms: i64,
    pub row_revision: i64,
    pub source_thread_id: String,
    pub source_turn_id: String,
    pub user_asserted: bool,
    pub usage: MemoryUsage,
}

pub fn is_supported_public_category(category: &str) -> bool {
    PUBLIC_MEMORY_CATEGORIES.contains(&category)
}

fn contains_control_chars_recursive(v: &Value, depth: usize) -> bool {
    if depth > 8 {
        return true;
    }
    match v {
        Value::String(s) => s.chars().any(char::is_control),
        Value::Array(arr) => arr
            .iter()
            .any(|x| contains_control_chars_recursive(x, depth + 1)),
        Value::Object(map) => map.iter().any(|(k, x)| {
            k.chars().any(char::is_control) || contains_control_chars_recursive(x, depth + 1)
        }),
        _ => false,
    }
}

fn validate_public_value(category: &str, value: &Value) -> Result<String> {
    if !is_supported_public_category(category) {
        return Err(Error::Invalid("unsupported_public_category"));
    }
    let Some(obj) = value.as_object() else {
        return Err(Error::Invalid("invalid_public_memory_value"));
    };
    if obj.is_empty() || contains_control_chars_recursive(value, 0) {
        return Err(Error::Invalid("invalid_public_memory_value"));
    }
    let serialized =
        serde_json::to_string(value).map_err(|_| Error::Invalid("invalid_public_memory_value"))?;
    if serialized.len() > MAX_PUBLIC_VALUE_BYTES {
        return Err(Error::Invalid("public_memory_value_too_large"));
    }
    crate::shared::validate_category(category, value)
        .map_err(|_| Error::Invalid("invalid_public_memory_value"))?;
    Ok(serialized)
}

fn validate_memory_uid(raw: &str) -> Result<()> {
    if raw.is_empty()
        || raw.len() > 256
        || raw.trim() != raw
        || raw.chars().any(|c| c.is_control() || c == '/')
    {
        return Err(Error::Invalid("invalid_memory_id"));
    }
    Ok(())
}

fn validate_private_memory_id(raw: &str) -> Result<()> {
    if raw.is_empty()
        || raw.len() > MAX_MEMORY_ID_BYTES
        || raw.trim() != raw
        || raw.chars().any(|c| c.is_control() || c == '/')
    {
        return Err(Error::Invalid("invalid_memory_id"));
    }
    Ok(())
}

fn parse_tombstone_cursor(raw: &str) -> Result<(i64, String, String)> {
    let mut parts = raw.splitn(3, '|');
    let ts_str = parts.next().ok_or(Error::Invalid("invalid_tombstone_cursor"))?;
    let cat = parts.next().ok_or(Error::Invalid("invalid_tombstone_cursor"))?;
    let id = parts.next().ok_or(Error::Invalid("invalid_tombstone_cursor"))?;
    let ts = ts_str
        .parse::<i64>()
        .map_err(|_| Error::Invalid("invalid_tombstone_cursor"))?;
    if ts < 0 || cat.is_empty() || id.is_empty() {
        return Err(Error::Invalid("invalid_tombstone_cursor"));
    }
    Ok((ts, cat.to_owned(), id.to_owned()))
}

pub(super) fn resolve_public_memory_key(
    category: &str,
    explicit_key: Option<&str>,
    value: &Value,
) -> Result<String> {
    let is_singleton = matches!(category, "volume_preference" | "locale_preference");
    if is_singleton {
        if let Some(k) = explicit_key {
            validate_kv_segment(k)?;
            if k != "default" {
                return Err(Error::Invalid("invalid_singleton_memory_key"));
            }
        }
        return Ok("default".to_owned());
    }
    if let Some(k) = explicit_key {
        validate_kv_segment(k)?;
        return Ok(k.to_owned());
    }
    let derived = match category {
        "device_aliases" => value.get("alias").and_then(Value::as_str),
        "clarification_defaults" => value.get("command").and_then(Value::as_str),
        "media_preferences" => Some("default"),
        _ => None,
    };
    if let Some(raw) = derived {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && trimmed.len() <= 128 && validate_kv_segment(trimmed).is_ok() {
            return Ok(trimmed.to_owned());
        }
    }
    Ok(String::new())
}

fn validate_plain_text(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::Invalid("invalid_memory_text"));
    }
    if raw.len() > EXPLICIT_PRIVATE_TEXT_BYTES {
        return Err(Error::Invalid("memory_text_too_large"));
    }
    if raw
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t' && c != '\r')
    {
        return Err(Error::Invalid("invalid_memory_text"));
    }
    Ok(trimmed.to_owned())
}

fn validate_triggers(text: &str, raw: Option<&[String]>) -> Result<Vec<String>> {
    let Some(items) = raw else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut total_bytes = 0_usize;
    for t in items {
        let trimmed = t.trim();
        if trimmed.is_empty()
            || trimmed.len() > RECALL_TRIGGER_TEXT_BYTES
            || trimmed.chars().any(char::is_control)
        {
            return Err(Error::Invalid("invalid_recall_triggers"));
        }
        let fold = crate::text_norm::fold_for_search(trimmed);
        if seen.insert(fold) {
            total_bytes += trimmed.len() + 1;
            if out.len() >= RECALL_TRIGGER_ITEMS || total_bytes > RECALL_TRIGGER_BYTES {
                return Err(Error::Invalid("invalid_recall_triggers"));
            }
            out.push(trimmed.to_owned());
        }
    }
    Ok(crate::retrieval::sanitize_triggers(text, &out))
}

fn validate_validity_date(raw: Option<&str>) -> Result<String> {
    let Some(s) = raw else {
        return Ok(String::new());
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(trimmed, "%Y/%m/%d")
        .or_else(|_| chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d"))
    {
        return Ok(d.format("%Y/%m/%d").to_string());
    }
    Err(Error::Invalid("invalid_validity_date"))
}

fn validate_private_ns_key(
    ns: Option<&str>,
    key: Option<&str>,
) -> Result<(String, String)> {
    match (ns, key) {
        (None, None) => Ok((String::new(), String::new())),
        (Some(""), None) | (None, Some("")) | (Some(""), Some("")) => {
            Ok((String::new(), String::new()))
        }
        (None, Some(k)) | (Some(""), Some(k)) => {
            validate_kv_segment(k)?;
            Ok(("default".to_owned(), k.to_owned()))
        }
        (Some(_), None) | (Some(_), Some("")) => Err(Error::Invalid("invalid_memory_key")),
        (Some(n), Some(k)) => {
            validate_kv_segment(n)?;
            validate_kv_segment(k)?;
            Ok((n.to_owned(), k.to_owned()))
        }
    }
}

fn validate_opt_short(raw: Option<&str>, max_len: usize, err: &'static str) -> Result<String> {
    let Some(s) = raw else {
        return Ok(String::new());
    };
    if s.is_empty() {
        return Ok(String::new());
    }
    if s.len() > max_len || s.trim() != s || s.chars().any(char::is_control) {
        return Err(Error::Invalid(err));
    }
    Ok(s.to_owned())
}

fn row_private_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<PrivateMemoryRecord> {
    let triggers_raw: String = r.get(4)?;
    let usage_raw: String = r.get(13)?;
    let triggers = serde_json::from_str(&triggers_raw).unwrap_or_default();
    let usage = serde_json::from_str(&usage_raw).unwrap_or_default();
    Ok(PrivateMemoryRecord {
        id: r.get(0)?,
        text: r.get(1)?,
        namespace: r.get(2)?,
        memory_key: r.get(3)?,
        recall_triggers: triggers,
        validity_date: r.get(5)?,
        create_time: r.get(6)?,
        created_at_ms: r.get(7)?,
        updated_at_ms: r.get(8)?,
        last_accessed_at_ms: r.get(9)?,
        row_revision: r.get(10)?,
        source_thread_id: r.get(11)?,
        source_turn_id: r.get(12)?,
        user_asserted: r.get(14)?,
        usage,
    })
}

pub(super) fn list_public_memories(
    tx: &rusqlite::Transaction<'_>,
    p: &CallerPrincipal,
    input: &ListPublicMemoriesInput,
) -> Result<Value> {
    if let Some(ref cat) = input.category {
        if !is_supported_public_category(cat) {
            return Err(Error::Invalid("unsupported_public_category"));
        }
    }
    if let Some(ref st) = input.scope_type {
        if !matches!(st.as_str(), "home" | "user") {
            return Err(Error::Invalid("invalid_scope_type"));
        }
        if st == "user" && !p.security_tier.allows_user_memories() {
            return Err(Error::Forbidden);
        }
        if let Some(ref cat) = input.category {
            if scope_type_for_category(cat) != st.as_str() {
                return Err(Error::Invalid("scope_type_category_mismatch"));
            }
        }
    }
    if input.include_tombstones_since_ms.is_some_and(|v| v < 0) {
        return Err(Error::Invalid("invalid_tombstone_cursor"));
    }

    let want_home = input.scope_type.as_deref().is_none_or(|s| s == "home");
    let want_user = p.security_tier.allows_user_memories()
        && input.scope_type.as_deref().is_none_or(|s| s == "user");

    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<PublicMemoryItem> {
        let uid: String = r.get(0)?;
        let id: String = r.get(1)?;
        let memory_id = if uid.is_empty() { id.clone() } else { uid };
        let val_raw: String = r.get(5)?;
        let value = serde_json::from_str(&val_raw).unwrap_or(Value::Null);
        Ok(PublicMemoryItem {
            memory_id,
            id,
            category: r.get(2)?,
            scope_type: r.get(3)?,
            memory_key: r.get(4)?,
            value,
            create_time: r.get(6)?,
            revision: r.get(7)?,
            updated_at_ms: r.get(8)?,
            source_agent_id: r.get(9)?,
            source_turn_id: r.get(10)?,
        })
    };

    let mut memories = Vec::new();
    if want_home {
        let mut stmt = tx.prepare(
            "SELECT memory_uid,id,category,scope_type,memory_key,value_json,create_time,revision,updated_at_ms,source_agent_id,source_turn_id
             FROM shared_memories
             WHERE owner_id=?1 AND home_id=?2 AND scope_type='home' AND deleted_at_ms IS NULL
               AND category IN ('device_aliases','clarification_defaults')
               AND (?3 IS NULL OR category=?3)
             ORDER BY updated_at_ms DESC, category ASC, id ASC
             LIMIT ?4",
        )?;
        let rows = stmt
            .query_map(
                params![
                    HOME_SHARED_OWNER,
                    p.home_id,
                    input.category,
                    MAX_SHARED_ACTIVE_PER_PARTITION
                ],
                map_row,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        memories.extend(rows);
    }
    if want_user {
        let mut stmt = tx.prepare(
            "SELECT memory_uid,id,category,scope_type,memory_key,value_json,create_time,revision,updated_at_ms,source_agent_id,source_turn_id
             FROM shared_memories
             WHERE owner_id=?1 AND home_id=?2 AND scope_type='user' AND deleted_at_ms IS NULL
               AND category IN ('media_preferences','volume_preference','locale_preference','reply_preferences')
               AND (?3 IS NULL OR category=?3)
             ORDER BY updated_at_ms DESC, category ASC, id ASC
             LIMIT ?4",
        )?;
        let rows = stmt
            .query_map(
                params![
                    p.owner_id,
                    p.home_id,
                    input.category,
                    MAX_SHARED_ACTIVE_PER_PARTITION
                ],
                map_row,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        memories.extend(rows);
    }
    memories.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.category.cmp(&b.category))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut tombstones_raw: Vec<(i64, String, String, Value)> = Vec::new();
    let mut tombstones_truncated = false;
    let cursor_tuple = match input.tombstone_cursor.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(parse_tombstone_cursor(raw.trim())?),
        _ => None,
    };
    if input.include_tombstones_since_ms.is_some() || cursor_tuple.is_some() {
        let since_ms = input
            .include_tombstones_since_ms
            .unwrap_or_else(|| cursor_tuple.as_ref().map_or(0, |(ts, _, _)| *ts));
        let fetch_limit = (MAX_SHARED_TOMBSTONES_PAGE + 1) as i64;
        let map_tomb =
            |r: &rusqlite::Row<'_>| -> rusqlite::Result<(i64, String, String, Value)> {
                let uid: String = r.get(0)?;
                let id: String = r.get(1)?;
                let cat: String = r.get(2)?;
                let del_ts: i64 = r.get(6)?;
                let memory_id = if uid.is_empty() { id.clone() } else { uid };
                let val = json!({
                    "memory_id": memory_id,
                    "id": id,
                    "category": cat,
                    "scope_type": r.get::<_, String>(3)?,
                    "memory_key": r.get::<_, String>(4)?,
                    "revision": r.get::<_, i64>(5)?,
                    "deleted_at_ms": del_ts,
                });
                Ok((del_ts, cat, id, val))
            };
        if want_home {
            let mut stmt = tx.prepare(
                "SELECT memory_uid,id,category,scope_type,memory_key,revision,deleted_at_ms
                 FROM shared_memories
                 WHERE owner_id=?1 AND home_id=?2 AND scope_type='home'
                   AND deleted_at_ms IS NOT NULL AND deleted_at_ms >= ?3
                   AND (?4 IS NULL OR category=?4)
                   AND (?6 IS NULL OR deleted_at_ms > ?6 OR (deleted_at_ms = ?6 AND (category > ?7 OR (category = ?7 AND id > ?8))))
                 ORDER BY deleted_at_ms ASC, category ASC, id ASC
                 LIMIT ?5",
            )?;
            let (c_ts, c_cat, c_id) = match &cursor_tuple {
                Some((t, c, i)) => (Some(*t), Some(c.as_str()), Some(i.as_str())),
                None => (None, None, None),
            };
            let rows = stmt
                .query_map(
                    params![HOME_SHARED_OWNER, p.home_id, since_ms, input.category, fetch_limit, c_ts, c_cat, c_id],
                    map_tomb,
                )?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            tombstones_raw.extend(rows);
        }
        if want_user {
            let mut stmt = tx.prepare(
                "SELECT memory_uid,id,category,scope_type,memory_key,revision,deleted_at_ms
                 FROM shared_memories
                 WHERE owner_id=?1 AND home_id=?2 AND scope_type='user'
                   AND deleted_at_ms IS NOT NULL AND deleted_at_ms >= ?3
                   AND (?4 IS NULL OR category=?4)
                   AND (?6 IS NULL OR deleted_at_ms > ?6 OR (deleted_at_ms = ?6 AND (category > ?7 OR (category = ?7 AND id > ?8))))
                 ORDER BY deleted_at_ms ASC, category ASC, id ASC
                 LIMIT ?5",
            )?;
            let (c_ts, c_cat, c_id) = match &cursor_tuple {
                Some((t, c, i)) => (Some(*t), Some(c.as_str()), Some(i.as_str())),
                None => (None, None, None),
            };
            let rows = stmt
                .query_map(
                    params![p.owner_id, p.home_id, since_ms, input.category, fetch_limit, c_ts, c_cat, c_id],
                    map_tomb,
                )?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            tombstones_raw.extend(rows);
        }
        tombstones_raw.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        if tombstones_raw.len() > MAX_SHARED_TOMBSTONES_PAGE {
            tombstones_raw.truncate(MAX_SHARED_TOMBSTONES_PAGE);
            tombstones_truncated = true;
        }
    }
    let next_tombstone_cursor = if tombstones_truncated {
        tombstones_raw
            .last()
            .map(|(del_ts, cat, id, _)| format!("{del_ts}|{cat}|{id}"))
    } else {
        None
    };
    let tombstones: Vec<Value> = tombstones_raw.iter().map(|(_, _, _, v)| v.clone()).collect();

    let mut cursor_ms = 0_i64;
    if want_home {
        let h_mem: i64 = tx.query_row(
            "SELECT coalesce(max(max(updated_at_ms, coalesce(deleted_at_ms, 0))), 0)
             FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND scope_type='home'",
            params![HOME_SHARED_OWNER, p.home_id],
            |r| r.get(0),
        )?;
        let h_cat: i64 = tx.query_row(
            "SELECT coalesce(max(updated_at_ms), 0)
             FROM shared_category_state WHERE owner_id=?1 AND home_id=?2",
            params![HOME_SHARED_OWNER, p.home_id],
            |r| r.get(0),
        )?;
        cursor_ms = cursor_ms.max(h_mem).max(h_cat);
    }
    if want_user {
        let u_mem: i64 = tx.query_row(
            "SELECT coalesce(max(max(updated_at_ms, coalesce(deleted_at_ms, 0))), 0)
             FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND scope_type='user'",
            params![p.owner_id, p.home_id],
            |r| r.get(0),
        )?;
        let u_cat: i64 = tx.query_row(
            "SELECT coalesce(max(updated_at_ms), 0)
             FROM shared_category_state WHERE owner_id=?1 AND home_id=?2",
            params![p.owner_id, p.home_id],
            |r| r.get(0),
        )?;
        cursor_ms = cursor_ms.max(u_mem).max(u_cat);
    }
    if tombstones_truncated {
        if let Some((last_del_ts, _, _, _)) = tombstones_raw.last() {
            cursor_ms = cursor_ms.min(*last_del_ts);
        }
    }

    let mut categories = queries::shared_for_tier(tx, &p.to_scope("_".into()), p.security_tier)?;
    if let Some(ref cat) = input.category {
        categories.retain(|c| c.category == *cat);
    }
    if let Some(ref st) = input.scope_type {
        categories.retain(|c| scope_type_for_category(&c.category) == st.as_str());
    }

    Ok(json!({
        "memories": memories,
        "categories": categories,
        "tombstones": tombstones,
        "tombstones_truncated": tombstones_truncated,
        "next_tombstone_cursor": next_tombstone_cursor,
        "shared_memory_cursor_ms": cursor_ms
    }))
}

pub(super) fn upsert_public_memory(
    c: &mut Connection,
    p: &CallerPrincipal,
    public_writer: bool,
    input: &UpsertPublicMemoryInput,
) -> Result<Value> {
    if !public_writer || !p.security_tier.allows_memory_writes() {
        return Err(Error::Forbidden);
    }
    if !is_supported_public_category(&input.category) {
        return Err(Error::Invalid("unsupported_public_category"));
    }
    let scope_type = scope_type_for_category(&input.category);
    if let Some(ref st) = input.scope_type {
        if st != scope_type {
            return Err(Error::Invalid("scope_type_category_mismatch"));
        }
    }
    if input.expected_revision.is_some_and(|v| v < 0) {
        return Err(Error::Invalid("invalid_expected_revision"));
    }
    if let Some(ref turn_id) = input.source_turn_id {
        validate_turn_id(turn_id)?;
    }
    if let Some(ref mid) = input.memory_id {
        validate_memory_uid(mid)?;
    }
    let value_json = validate_public_value(&input.category, &input.value)?;
    let memory_key = resolve_public_memory_key(
        &input.category,
        input.memory_key.as_deref(),
        &input.value,
    )?;
    let storage_owner = storage_owner_for_category(&p.owner_id, &input.category);
    let is_singleton = matches!(
        input.category.as_str(),
        "volume_preference" | "locale_preference"
    );

    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let shared_ts = super::migrate::next_shared_ts(&tx, &p.home_id, now_ms())?;
    let today_create_time = date_string_from_ms(shared_ts);

    let existing: Option<(String, String, i64, String, Option<i64>, String)> =
        if let Some(ref mid) = input.memory_id {
            tx.query_row(
                "SELECT id, memory_uid, revision, create_time, deleted_at_ms, memory_key
                 FROM shared_memories
                 WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND (memory_uid=?4 OR id=?4)
                 LIMIT 1",
                params![storage_owner, p.home_id, input.category, mid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?
        } else if !memory_key.is_empty() {
            tx.query_row(
                "SELECT id, memory_uid, revision, create_time, deleted_at_ms, memory_key
                 FROM shared_memories
                 WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND memory_key=?4
                 ORDER BY CASE WHEN deleted_at_ms IS NULL THEN 0 ELSE 1 END ASC, revision DESC
                 LIMIT 1",
                params![storage_owner, p.home_id, input.category, memory_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?
        } else {
            None
        };

    let (stored_id, stored_uid, next_rev, stored_create_time, stored_key) = match existing {
        Some((_old_id, _old_uid, cur_rev, _old_ct, Some(_deleted_at), old_key)) => {
            if let Some(exp) = input.expected_revision {
                if exp == 0 {
                    return Err(Error::Conflict("tombstone_conflict"));
                }
                if exp != cur_rev {
                    return Err(Error::Conflict("revision_conflict"));
                }
            }
            if is_singleton {
                tx.execute(
                    "UPDATE shared_memories
                     SET deleted_at_ms=?1, revision=revision+1, updated_at_ms=?1
                     WHERE owner_id=?2 AND home_id=?3 AND category=?4 AND deleted_at_ms IS NULL",
                    params![shared_ts, storage_owner, p.home_id, input.category],
                )?;
            }
            let active_count: i64 = tx.query_row(
                "SELECT count(*) FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND deleted_at_ms IS NULL",
                params![storage_owner, p.home_id],
                |r| r.get(0),
            )?;
            if active_count >= MAX_SHARED_ACTIVE_PER_PARTITION {
                return Err(Error::Capacity);
            }
            let eff_key = if memory_key.is_empty() { old_key } else { memory_key.clone() };
            if !eff_key.is_empty() {
                let conflict: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND memory_key=?4 AND deleted_at_ms IS NULL)",
                    params![storage_owner, p.home_id, input.category, eff_key],
                    |r| r.get(0),
                )?;
                if conflict {
                    return Err(Error::Conflict("already_exists"));
                }
            }
            let new_uid = super::migrate::next_shared_uid();
            let rev = cur_rev + 1;
            tx.execute(
                "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms,scope_type,memory_key,memory_uid,source_agent_id,source_turn_id,deleted_at_ms)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,NULL)",
                params![
                    storage_owner,
                    p.home_id,
                    new_uid,
                    input.category,
                    value_json,
                    today_create_time,
                    rev,
                    shared_ts,
                    scope_type,
                    eff_key,
                    new_uid,
                    p.agent_id,
                    input.source_turn_id
                ],
            )?;
            (new_uid.clone(), new_uid, rev, today_create_time, eff_key)
        }
        Some((id, old_uid, cur_rev, _old_ct, None, old_key)) => {
            if let Some(exp) = input.expected_revision {
                if exp != cur_rev {
                    return Err(Error::Conflict("revision_conflict"));
                }
            }
            let uid = if old_uid.is_empty() {
                super::migrate::next_shared_uid()
            } else {
                old_uid
            };
            let eff_key = if memory_key.is_empty() { old_key } else { memory_key.clone() };
            if !eff_key.is_empty() {
                let conflict: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND memory_key=?4 AND id!=?5 AND deleted_at_ms IS NULL)",
                    params![storage_owner, p.home_id, input.category, eff_key, id],
                    |r| r.get(0),
                )?;
                if conflict {
                    return Err(Error::Conflict("already_exists"));
                }
            }
            let rev = cur_rev + 1;
            tx.execute(
                "UPDATE shared_memories
                 SET value_json=?1, revision=?2, updated_at_ms=?3, memory_uid=?4, memory_key=?5,
                     source_agent_id=?6, source_turn_id=?7, create_time=?8
                 WHERE owner_id=?9 AND home_id=?10 AND category=?11 AND id=?12",
                params![
                    value_json,
                    rev,
                    shared_ts,
                    uid,
                    eff_key,
                    p.agent_id,
                    input.source_turn_id,
                    today_create_time,
                    storage_owner,
                    p.home_id,
                    input.category,
                    id
                ],
            )?;
            (id, uid, rev, today_create_time, eff_key)
        }
        None => {
            if input.memory_id.is_some() {
                return Err(Error::NotFound);
            }
            if let Some(exp) = input.expected_revision {
                if exp != 0 {
                    return Err(Error::Conflict("revision_conflict"));
                }
            }
            if is_singleton {
                tx.execute(
                    "UPDATE shared_memories
                     SET deleted_at_ms=?1, revision=revision+1, updated_at_ms=?1
                     WHERE owner_id=?2 AND home_id=?3 AND category=?4 AND deleted_at_ms IS NULL",
                    params![shared_ts, storage_owner, p.home_id, input.category],
                )?;
            }
            let active_count: i64 = tx.query_row(
                "SELECT count(*) FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND deleted_at_ms IS NULL",
                params![storage_owner, p.home_id],
                |r| r.get(0),
            )?;
            if active_count >= MAX_SHARED_ACTIVE_PER_PARTITION {
                return Err(Error::Capacity);
            }
            if !memory_key.is_empty() {
                let conflict: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM shared_memories WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND memory_key=?4 AND deleted_at_ms IS NULL)",
                    params![storage_owner, p.home_id, input.category, memory_key],
                    |r| r.get(0),
                )?;
                if conflict {
                    return Err(Error::Conflict("already_exists"));
                }
            }
            let uid = super::migrate::next_shared_uid();
            tx.execute(
                "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms,scope_type,memory_key,memory_uid,source_agent_id,source_turn_id,deleted_at_ms)
                 VALUES(?1,?2,?3,?4,?5,?6,1,?7,?8,?9,?10,?11,?12,NULL)",
                params![
                    storage_owner,
                    p.home_id,
                    uid,
                    input.category,
                    value_json,
                    today_create_time,
                    shared_ts,
                    scope_type,
                    memory_key,
                    uid,
                    p.agent_id,
                    input.source_turn_id
                ],
            )?;
            (uid.clone(), uid, 1, today_create_time, memory_key.clone())
        }
    };

    if is_singleton {
        tx.execute(
            "UPDATE shared_memories
             SET deleted_at_ms=?1, revision=revision+1, updated_at_ms=?1
             WHERE owner_id=?2 AND home_id=?3 AND category=?4 AND id!=?5 AND deleted_at_ms IS NULL",
            params![shared_ts, storage_owner, p.home_id, input.category, stored_id],
        )?;
    }

    tx.execute(
        "INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms)
         VALUES(?1,?2,?3,1,?4)
         ON CONFLICT(owner_id,home_id,category) DO UPDATE SET
           revision=shared_category_state.revision+1,
           updated_at_ms=excluded.updated_at_ms",
        params![storage_owner, p.home_id, input.category, shared_ts],
    )?;

    tx.commit()?;
    Ok(json!({
        "memory": {
            "memory_id": stored_uid,
            "id": stored_id,
            "category": input.category,
            "scope_type": scope_type,
            "memory_key": stored_key,
            "value": input.value,
            "create_time": stored_create_time,
            "revision": next_rev,
            "updated_at_ms": shared_ts,
            "source_agent_id": p.agent_id,
            "source_turn_id": input.source_turn_id,
        }
    }))
}

pub(super) fn delete_public_memory(
    c: &mut Connection,
    p: &CallerPrincipal,
    public_writer: bool,
    memory_id: &str,
    input: &DeletePublicMemoryInput,
) -> Result<Value> {
    if !public_writer || !p.security_tier.allows_memory_writes() {
        return Err(Error::Forbidden);
    }
    validate_memory_uid(memory_id)?;
    if input.expected_revision.is_some_and(|v| v <= 0) {
        return Err(Error::Invalid("invalid_expected_revision"));
    }
    if let Some(ref cat) = input.category {
        if !is_supported_public_category(cat) {
            return Err(Error::Invalid("unsupported_public_category"));
        }
    }

    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    type SharedDeleteRow = (String, String, String, String, i64, Option<i64>, String);
    let row: Option<SharedDeleteRow> = tx
        .query_row(
            "SELECT owner_id, home_id, category, id, revision, deleted_at_ms, scope_type
             FROM shared_memories
             WHERE memory_uid=?1
             LIMIT 1",
            params![memory_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let row = match row {
        Some(r) => Some(r),
        None => {
            if let Some(ref cat) = input.category {
                let st_owner = storage_owner_for_category(&p.owner_id, cat);
                tx.query_row(
                    "SELECT owner_id, home_id, category, id, revision, deleted_at_ms, scope_type
                     FROM shared_memories
                     WHERE owner_id=?1 AND home_id=?2 AND category=?3 AND id=?4
                     LIMIT 1",
                    params![st_owner, p.home_id, cat, memory_id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                        ))
                    },
                )
                .optional()?
            } else {
                None
            }
        }
    };
    let Some((owner_id, home_id, category, id, cur_rev, deleted_at, scope_type)) = row else {
        tx.commit()?;
        return Ok(json!({
            "memory_id": memory_id,
            "deleted": false,
            "already_deleted": true
        }));
    };
    if home_id != p.home_id || (owner_id != HOME_SHARED_OWNER && owner_id != p.owner_id) {
        tx.commit()?;
        return Ok(json!({
            "memory_id": memory_id,
            "deleted": false,
            "already_deleted": true
        }));
    }
    if input.category.as_deref().is_some_and(|c| c != category)
        || input.scope_type.as_deref().is_some_and(|st| st != scope_type)
    {
        return Err(Error::Invalid("delete_filter_mismatch"));
    }
    if let Some(del_ts) = deleted_at {
        if input.expected_revision.is_some_and(|exp| exp != cur_rev) {
            return Err(Error::Conflict("revision_conflict"));
        }
        tx.commit()?;
        return Ok(json!({
            "memory_id": memory_id,
            "deleted": false,
            "already_deleted": true,
            "deleted_at_ms": del_ts,
            "revision": cur_rev
        }));
    }
    if input.expected_revision.is_some_and(|exp| exp != cur_rev) {
        return Err(Error::Conflict("revision_conflict"));
    }

    let shared_ts = super::migrate::next_shared_ts(&tx, &p.home_id, now_ms())?;
    let next_rev = cur_rev + 1;
    tx.execute(
        "UPDATE shared_memories
         SET deleted_at_ms=?1, revision=?2, updated_at_ms=?1, source_agent_id=?3
         WHERE owner_id=?4 AND home_id=?5 AND category=?6 AND id=?7",
        params![shared_ts, next_rev, p.agent_id, owner_id, home_id, category, id],
    )?;
    tx.execute(
        "INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms)
         VALUES(?1,?2,?3,1,?4)
         ON CONFLICT(owner_id,home_id,category) DO UPDATE SET
           revision=shared_category_state.revision+1,
           updated_at_ms=excluded.updated_at_ms",
        params![owner_id, home_id, category, shared_ts],
    )?;
    tx.commit()?;
    Ok(json!({
        "memory_id": memory_id,
        "deleted": true,
        "already_deleted": false,
        "deleted_at_ms": shared_ts,
        "revision": next_rev
    }))
}

pub(super) fn list_private_memories(
    tx: &rusqlite::Transaction<'_>,
    p: &CallerPrincipal,
    input: &ListPrivateMemoriesInput,
) -> Result<Value> {
    if !p.security_tier.allows_private_memories() {
        return Err(Error::Forbidden);
    }
    let limit = input.limit.unwrap_or(100);
    let offset = input.offset.unwrap_or(0);
    if limit == 0 || limit > MAX_PRIVATE_LIST_LIMIT {
        return Err(Error::Invalid("invalid_limit"));
    }
    if offset > 1_000_000 {
        return Err(Error::Invalid("invalid_offset"));
    }
    if let Some(ref ns) = input.namespace {
        validate_kv_segment(ns)?;
    }
    if let Some(ref key) = input.memory_key {
        validate_kv_segment(key)?;
    }
    if let Some(ref id) = input.id {
        validate_private_memory_id(id)?;
    }
    let effective_ns = if input.memory_key.is_some() && input.namespace.is_none() {
        Some("default".to_owned())
    } else {
        input.namespace.clone()
    };
    let rev: i64 = tx
        .query_row(
            "SELECT revision FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![p.owner_id, p.home_id, p.agent_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let today_ymd = date_string_from_ms(now_ms());

    let mut where_sql = String::from("owner_id=?1 AND home_id=?2 AND agent_id=?3");
    let mut base_params: Vec<rusqlite::types::Value> = vec![
        p.owner_id.clone().into(),
        p.home_id.clone().into(),
        p.agent_id.clone().into(),
    ];
    if let Some(ref id) = input.id {
        base_params.push(id.clone().into());
        where_sql.push_str(&format!(" AND id=?{}", base_params.len()));
    } else if let Some(ref key) = input.memory_key {
        let ns = effective_ns.as_deref().unwrap_or("default");
        base_params.push(ns.to_owned().into());
        let ns_idx = base_params.len();
        base_params.push(key.clone().into());
        let key_idx = base_params.len();
        where_sql.push_str(&format!(" AND namespace=?{ns_idx} AND memory_key=?{key_idx}"));
    } else if let Some(ref ns) = effective_ns {
        base_params.push(ns.clone().into());
        where_sql.push_str(&format!(" AND namespace=?{}", base_params.len()));
    }
    if !input.include_expired {
        base_params.push(today_ymd.clone().into());
        where_sql.push_str(&format!(
            " AND (validity_date = '' OR validity_date >= ?{})",
            base_params.len()
        ));
    }
    let agg_sql = format!(
        "SELECT count(*), coalesce(sum(length(CAST(text AS BLOB))), 0) FROM private_memories WHERE {where_sql}"
    );
    let (total_i64, content_bytes_i64): (i64, i64) = tx.query_row(
        &agg_sql,
        rusqlite::params_from_iter(base_params.iter()),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let total = total_i64.max(0) as usize;
    let content_bytes = content_bytes_i64.max(0) as usize;
    let mut page_params = base_params;
    page_params.push((limit as i64).into());
    let limit_idx = page_params.len();
    page_params.push((offset as i64).into());
    let offset_idx = page_params.len();
    let page_sql = format!(
        "SELECT id,text,namespace,memory_key,recall_triggers_json,validity_date,create_time,created_at_ms,updated_at_ms,last_accessed_at_ms,row_revision,source_thread_id,source_turn_id,usage_json,user_asserted
         FROM private_memories
         WHERE {where_sql}
         ORDER BY updated_at_ms DESC, id ASC
         LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
    );
    let mut stmt = tx.prepare(&page_sql)?;
    let sliced = stmt
        .query_map(rusqlite::params_from_iter(page_params.iter()), row_private_record)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let has_more = offset.saturating_add(sliced.len()) < total;
    Ok(json!({
        "revision": rev,
        "memories": sliced,
        "content_bytes": content_bytes,
        "has_more": has_more,
        "limits": {
            "new_memory_text_bytes": MEMORY_TEXT_BYTES,
            "explicit_text_bytes": EXPLICIT_PRIVATE_TEXT_BYTES
        }
    }))
}

pub(super) fn upsert_private_memory(
    c: &mut Connection,
    p: &CallerPrincipal,
    input: &UpsertPrivateMemoryInput,
    max_private_memories: usize,
) -> Result<(Value, Vec<String>)> {
    if !p.security_tier.allows_private_memories() {
        return Err(Error::Forbidden);
    }
    if let Some(ref l) = input.lang {
        if !l.trim().is_empty() && crate::lang::Lang::parse(l).is_none() {
            return Err(Error::Invalid("invalid_lang"));
        }
    }
    if input.expected_revision.is_some_and(|v| v < 0) {
        return Err(Error::Invalid("invalid_expected_revision"));
    }
    let text = validate_plain_text(&input.text)?;
    let (namespace, memory_key) =
        validate_private_ns_key(input.namespace.as_deref(), input.memory_key.as_deref())?;
    if let Some(ref id) = input.id {
        validate_private_memory_id(id)?;
    }
    let triggers_opt = match input.recall_triggers.as_deref() {
        Some(t) => Some(validate_triggers(&text, Some(t))?),
        None => None,
    };
    let validity_opt = match input.validity_date.as_deref() {
        Some(v) => Some(validate_validity_date(Some(v))?),
        None => None,
    };
    let source_thread_id =
        validate_opt_short(input.source_thread_id.as_deref(), 256, "invalid_thread_id")?;
    let source_turn_id = if let Some(ref tid) = input.source_turn_id {
        if tid.is_empty() {
            String::new()
        } else {
            validate_turn_id(tid)?;
            tid.clone()
        }
    } else {
        String::new()
    };

    let now = now_ms();
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if !source_thread_id.is_empty() {
        let src_tt: Option<String> = tx
            .query_row(
                "SELECT thread_type FROM public_threads WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
                params![p.owner_id, p.home_id, source_thread_id],
                |r| r.get(0),
            )
            .optional()?;
        if src_tt.as_deref().is_some_and(|tt| matches!(tt, "voice" | "audio")) {
            return Err(Error::Forbidden);
        }
    }
    let existing: Option<(String, i64, String, String, String, String, String)> =
        if let Some(ref id) = input.id {
            tx.query_row(
                "SELECT id, row_revision, recall_triggers_json, validity_date, usage_json, namespace, memory_key
                 FROM private_memories
                 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id=?4",
                params![p.owner_id, p.home_id, p.agent_id, id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?
        } else if !memory_key.is_empty() {
            tx.query_row(
                "SELECT id, row_revision, recall_triggers_json, validity_date, usage_json, namespace, memory_key
                 FROM private_memories
                 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND namespace=?4 AND memory_key=?5",
                params![p.owner_id, p.home_id, p.agent_id, namespace, memory_key],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?
        } else {
            None
        };

    let (ev_start, ev_end, ev_kind) = crate::dates::extract_event_time_metadata(&text);
    let (target_id, is_kv_write) = match existing {
        Some((id, cur_rev, old_triggers, old_validity, old_usage_raw, old_ns, old_key)) => {
            if let Some(exp) = input.expected_revision {
                if exp != cur_rev {
                    return Err(Error::Conflict("revision_conflict"));
                }
            }
            let next_triggers = match triggers_opt {
                Some(t) => serde_json::to_string(&t).map_err(|_| Error::Storage)?,
                None => {
                    let prev: Vec<String> = serde_json::from_str(&old_triggers).unwrap_or_default();
                    let cleaned = crate::retrieval::sanitize_triggers(&text, &prev);
                    serde_json::to_string(&cleaned).map_err(|_| Error::Storage)?
                }
            };
            let next_validity = validity_opt.unwrap_or(old_validity);
            let mut usage: MemoryUsage = serde_json::from_str(&old_usage_raw).unwrap_or_default();
            usage.last_confirmed_at_ms = Some(now);
            let next_usage = serde_json::to_string(&usage).map_err(|_| Error::Storage)?;
            let eff_ns = if namespace.is_empty() { old_ns } else { namespace };
            let eff_key = if memory_key.is_empty() { old_key } else { memory_key };
            if !eff_ns.is_empty() && !eff_key.is_empty() {
                let key_conflict: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND namespace=?4 AND memory_key=?5 AND id!=?6)",
                    params![p.owner_id, p.home_id, p.agent_id, eff_ns, eff_key, id],
                    |r| r.get(0),
                )?;
                if key_conflict {
                    return Err(Error::Conflict("already_exists"));
                }
            }
            tx.execute(
                "UPDATE private_memories
                 SET text=?1, recall_triggers_json=?2, validity_date=?3,
                     updated_at_ms=max(created_at_ms, max(updated_at_ms, ?4)),
                     last_accessed_at_ms=max(last_accessed_at_ms, ?4),
                     usage_json=?5, namespace=?6, memory_key=?7,
                     row_revision=row_revision+1, user_asserted=1,
                     event_start_ymd=?12, event_end_ymd=?13, temporal_kind=?14
                 WHERE owner_id=?8 AND home_id=?9 AND agent_id=?10 AND id=?11",
                params![
                    text,
                    next_triggers,
                    next_validity,
                    now,
                    next_usage,
                    eff_ns,
                    eff_key,
                    p.owner_id,
                    p.home_id,
                    p.agent_id,
                    id,
                    ev_start,
                    ev_end,
                    ev_kind
                ],
            )?;
            (id, !eff_ns.is_empty() || !eff_key.is_empty())
        }
        None => {
            if let Some(exp) = input.expected_revision {
                if exp != 0 {
                    return Err(Error::Conflict("revision_conflict"));
                }
            }
            if !namespace.is_empty() && !memory_key.is_empty() {
                let key_exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND namespace=?4 AND memory_key=?5)",
                    params![p.owner_id, p.home_id, p.agent_id, namespace, memory_key],
                    |r| r.get(0),
                )?;
                if key_exists {
                    return Err(Error::Conflict("already_exists"));
                }
            }
            let new_id = input
                .id
                .clone()
                .unwrap_or_else(|| format!("pm_{}", uuid::Uuid::new_v4().simple()));
            let create_time = date_string_from_ms(now);
            let triggers_json = serde_json::to_string(&triggers_opt.unwrap_or_default())
                .map_err(|_| Error::Storage)?;
            let usage = MemoryUsage {
                access_count: 1,
                last_recalled_at_ms: None,
                recall_count: 0,
                last_confirmed_at_ms: None,
                last_reviewed_at_ms: None,
                retention_protected: false,
            };
            let usage_json = serde_json::to_string(&usage).map_err(|_| Error::Storage)?;
            tx.execute(
                "INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json,namespace,memory_key,row_revision,event_start_ymd,event_end_ymd,temporal_kind)
                 VALUES(?1,?2,?3,?4,?5,'memory',?6,?7,?8,?6,?6,?9,?10,1,'',?11,?12,?13,?14,1,?15,?16,?17)",
                params![
                    p.owner_id,
                    p.home_id,
                    p.agent_id,
                    new_id,
                    text,
                    now,
                    create_time,
                    validity_opt.unwrap_or_default(),
                    source_thread_id,
                    source_turn_id,
                    triggers_json,
                    usage_json,
                    namespace,
                    memory_key,
                    ev_start,
                    ev_end,
                    ev_kind
                ],
            )?;
            (new_id, !namespace.is_empty() || !memory_key.is_empty())
        }
    };

    tx.execute(
        "INSERT OR IGNORE INTO private_state(owner_id,home_id,agent_id) VALUES(?1,?2,?3)",
        params![p.owner_id, p.home_id, p.agent_id],
    )?;
    let changes_inc: i64 = i64::from(!is_kv_write);
    tx.execute(
        "UPDATE private_state SET revision=revision+1, changes=changes+?4 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
        params![p.owner_id, p.home_id, p.agent_id, changes_inc],
    )?;
    let stored_rowid: i64 = tx.query_row(
        "SELECT rowid FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id=?4",
        params![p.owner_id, p.home_id, p.agent_id, target_id],
        |r| r.get(0),
    )?;
    let stored = tx.query_row(
        "SELECT id,text,namespace,memory_key,recall_triggers_json,validity_date,create_time,created_at_ms,updated_at_ms,last_accessed_at_ms,row_revision,source_thread_id,source_turn_id,usage_json,user_asserted
         FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id=?4",
        params![p.owner_id, p.home_id, p.agent_id, target_id],
        row_private_record,
    )?;
    super::fts::upsert_private_memory_full(
        &tx,
        stored_rowid,
        &p.owner_id,
        &p.home_id,
        &p.agent_id,
        &stored.text,
        &stored.recall_triggers,
        &stored.memory_key,
        &ev_start,
        &ev_end,
    )?;
    let evicted = super::maintenance::enforce_private_partition_cap_tx(
        &tx,
        &p.owner_id,
        &p.home_id,
        &p.agent_id,
        max_private_memories,
        now,
    )?;
    let state_rev: i64 = tx.query_row(
        "SELECT revision FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
        params![p.owner_id, p.home_id, p.agent_id],
        |r| r.get(0),
    )?;
    tx.commit()?;
    Ok((
        json!({
            "revision": state_rev,
            "memory": stored
        }),
        evicted,
    ))
}

pub(super) fn delete_private_memory_by_id(
    c: &mut Connection,
    p: &CallerPrincipal,
    memory_id: &str,
    input: &DeletePrivateMemoryInput,
) -> Result<Value> {
    if !p.security_tier.allows_private_memories() {
        return Err(Error::Forbidden);
    }
    validate_private_memory_id(memory_id)?;
    if input.expected_revision.is_some_and(|v| v <= 0) {
        return Err(Error::Invalid("invalid_expected_revision"));
    }
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let existing_rev: Option<i64> = tx
        .query_row(
            "SELECT row_revision FROM private_memories
             WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id=?4",
            params![p.owner_id, p.home_id, p.agent_id, memory_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(cur_rev) = existing_rev else {
        tx.commit()?;
        return Ok(json!({
            "id": memory_id,
            "deleted": false
        }));
    };
    if input.expected_revision.is_some_and(|exp| exp != cur_rev) {
        return Err(Error::Conflict("revision_conflict"));
    }
    tx.execute(
        "DELETE FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id=?4",
        params![p.owner_id, p.home_id, p.agent_id, memory_id],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO private_state(owner_id,home_id,agent_id) VALUES(?1,?2,?3)",
        params![p.owner_id, p.home_id, p.agent_id],
    )?;
    tx.execute(
        "UPDATE private_state SET revision=revision+1 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
        params![p.owner_id, p.home_id, p.agent_id],
    )?;
    tx.commit()?;
    Ok(json!({
        "id": memory_id,
        "deleted": true
    }))
}

pub(super) fn delete_private_memory_by_key(
    c: &mut Connection,
    p: &CallerPrincipal,
    namespace: &str,
    memory_key: &str,
    input: &DeletePrivateMemoryInput,
) -> Result<Value> {
    if !p.security_tier.allows_private_memories() {
        return Err(Error::Forbidden);
    }
    validate_kv_segment(namespace)?;
    validate_kv_segment(memory_key)?;
    if input.expected_revision.is_some_and(|v| v <= 0) {
        return Err(Error::Invalid("invalid_expected_revision"));
    }
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let existing: Option<(String, i64)> = tx
        .query_row(
            "SELECT id, row_revision FROM private_memories
             WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND namespace=?4 AND memory_key=?5",
            params![p.owner_id, p.home_id, p.agent_id, namespace, memory_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((id, cur_rev)) = existing else {
        tx.commit()?;
        return Ok(json!({
            "namespace": namespace,
            "memory_key": memory_key,
            "deleted": false
        }));
    };
    if input.expected_revision.is_some_and(|exp| exp != cur_rev) {
        return Err(Error::Conflict("revision_conflict"));
    }
    tx.execute(
        "DELETE FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id=?4",
        params![p.owner_id, p.home_id, p.agent_id, id],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO private_state(owner_id,home_id,agent_id) VALUES(?1,?2,?3)",
        params![p.owner_id, p.home_id, p.agent_id],
    )?;
    tx.execute(
        "UPDATE private_state SET revision=revision+1 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
        params![p.owner_id, p.home_id, p.agent_id],
    )?;
    tx.commit()?;
    Ok(json!({
        "id": id,
        "namespace": namespace,
        "memory_key": memory_key,
        "deleted": true
    }))
}
