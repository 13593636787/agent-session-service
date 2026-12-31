use super::*;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

pub const MAX_THREAD_TITLE_BYTES: usize = 512;
pub const MAX_PREFERENCES_JSON_BYTES: usize = 64 * 1024;
pub const MAX_THREAD_LIST_LIMIT: usize = 100;
pub const MAX_MESSAGE_LIST_LIMIT: usize = 200;
pub const MAX_MESSAGE_OFFSET: usize = 100_000;

pub fn deserialize_nullable_opt<'de, D, T>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicThread {
    pub thread_id: String,
    pub owner_id: String,
    pub home_id: String,
    pub subject_kind: String,
    pub security_tier: String,
    pub thread_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device_id: String,
    pub title: Option<String>,
    pub pinned_expert_id: Option<String>,
    pub preferences: Value,
    pub content_revision: i64,
    pub mutation_revision: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub last_activated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicThreadMessage {
    pub message_seq: i64,
    pub message_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub role: String,
    pub message_kind: String,
    pub ordinal: i64,
    pub source_user_message_id: Option<String>,
    pub producer_agent_id: String,
    pub executed_agents: Vec<String>,
    pub content_text: String,
    pub blocks: Value,
    pub public_refs: Value,
    pub input_snapshot: Option<Value>,
    pub row_revision: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpsertThreadInput {
    pub thread_id: Option<String>,
    pub home_id: Option<String>,
    pub thread_type: Option<String>,
    #[serde(default, alias = "device_id", deserialize_with = "deserialize_nullable_opt")]
    pub device_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable_opt")]
    pub title: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable_opt")]
    pub pinned_expert_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable_opt")]
    pub preferences: Option<Option<Value>>,
    pub touch_activated: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListThreadsInput {
    pub home_id: Option<String>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub thread_type: Option<String>,
    #[serde(default, alias = "exclude_voice")]
    pub exclude_voice: Option<bool>,
    #[serde(default, alias = "device_id")]
    pub device_id: Option<String>,
    #[serde(alias = "deleted_since_seq")]
    pub deleted_since_seq: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadDeletionRecord {
    pub deletion_seq: i64,
    pub thread_id: String,
    pub deleted_at_ms: i64,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListThreadsResult {
    pub threads: Vec<PublicThread>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_threads: Option<Vec<ThreadDeletionRecord>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_deletion_seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_more_deletions: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListThreadMessagesInput {
    pub home_id: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub order: Option<String>,
    pub before_message_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListThreadMessagesResult {
    pub thread_id: String,
    pub content_revision: i64,
    pub mutation_revision: i64,
    pub messages: Vec<PublicThreadMessage>,
    pub total: i64,
    pub limit: usize,
    pub offset: usize,
    pub has_more: bool,
}

pub(crate) fn validate_thread_id(raw: &str) -> Result<()> {
    if raw.is_empty()
        || raw.len() > 256
        || raw.trim() != raw
        || raw.chars().any(|c| c.is_control() || c == '/')
        || raw.ends_with(":delete")
        || raw.ends_with(":read")
        || raw.ends_with(":prepare-regenerate")
        || raw == "delete"
        || raw == "status"
    {
        return Err(Error::Invalid("invalid_thread_id"));
    }
    Ok(())
}

fn validate_message_id(raw: &str) -> Result<()> {
    if raw.is_empty()
        || raw.len() > 256
        || raw.trim() != raw
        || raw.chars().any(char::is_control)
    {
        return Err(Error::Invalid("invalid_message_id"));
    }
    Ok(())
}

fn validate_thread_type(raw: &str) -> Result<()> {
    if matches!(raw, "default" | "voice" | "agent" | "audio") {
        Ok(())
    } else {
        Err(Error::Invalid("invalid_thread_type"))
    }
}

fn validate_short_id(raw: &str, max_len: usize, err: &'static str) -> Result<()> {
    if raw.is_empty()
        || raw.len() > max_len
        || raw.trim() != raw
        || raw.chars().any(char::is_control)
    {
        return Err(Error::Invalid(err));
    }
    Ok(())
}

fn validate_title(raw: &str) -> Result<()> {
    if raw.len() > MAX_THREAD_TITLE_BYTES || raw.chars().any(char::is_control) {
        return Err(Error::Invalid("invalid_title"));
    }
    Ok(())
}

fn validate_preferences(val: &Value) -> Result<String> {
    if !val.is_object() {
        return Err(Error::Invalid("invalid_preferences"));
    }
    let s = serde_json::to_string(val).map_err(|_| Error::Invalid("invalid_preferences"))?;
    if s.len() > MAX_PREFERENCES_JSON_BYTES {
        return Err(Error::Invalid("preferences_too_large"));
    }
    Ok(s)
}

pub(crate) fn has_implicit_legacy_thread(
    c: &Connection,
    owner_id: &str,
    home_id: &str,
    thread_id: &str,
) -> Result<bool> {
    let scope_key = format!("thread:{thread_id}");
    let exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3)
             OR EXISTS(SELECT 1 FROM summaries WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3)
             OR EXISTS(SELECT 1 FROM agent_private_entries WHERE owner_id=?1 AND home_id=?2 AND (thread_id=?3 OR scope_key=?4))",
        params![owner_id, home_id, thread_id, scope_key],
        |r| r.get(0),
    )?;
    Ok(exists)
}

fn row_public_thread(r: &rusqlite::Row<'_>) -> rusqlite::Result<PublicThread> {
    let prefs_raw: String = r.get(8)?;
    let preferences: Value = serde_json::from_str(&prefs_raw).unwrap_or_else(|_| json!({}));
    Ok(PublicThread {
        owner_id: r.get(0)?,
        home_id: r.get(1)?,
        thread_id: r.get(2)?,
        subject_kind: r.get(3)?,
        security_tier: r.get(4)?,
        thread_type: r.get(5)?,
        title: r.get(6)?,
        pinned_expert_id: r.get(7)?,
        preferences,
        content_revision: r.get(9)?,
        mutation_revision: r.get(10)?,
        created_at_ms: r.get(11)?,
        updated_at_ms: r.get(12)?,
        last_activated_at_ms: r.get(13)?,
        device_id: r.get(14)?,
    })
}

pub(crate) fn load_public_thread_raw(
    c: &Connection,
    owner_id: &str,
    home_id: &str,
    thread_id: &str,
) -> Result<Option<PublicThread>> {
    c.query_row(
        "SELECT owner_id,home_id,thread_id,subject_kind,security_tier,thread_type,title,pinned_expert_id,preferences_json,content_revision,mutation_revision,created_at_ms,updated_at_ms,last_activated_at_ms,device_id
         FROM public_threads
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
        params![owner_id, home_id, thread_id],
        row_public_thread,
    )
    .optional()
    .map_err(Into::into)
}

pub(crate) fn require_thread_access(
    c: &Connection,
    p: &CallerPrincipal,
    thread_id: &str,
) -> Result<PublicThread> {
    validate_thread_id(thread_id)?;
    if let Some(thread) = load_public_thread_raw(c, &p.owner_id, &p.home_id, thread_id)? {
        if thread.security_tier != p.security_tier.as_str() {
            return Err(Error::Forbidden);
        }
        return Ok(thread);
    }
    if !p.security_tier.is_verified()
        && has_implicit_legacy_thread(c, &p.owner_id, &p.home_id, thread_id)?
    {
        return Err(Error::Forbidden);
    }
    Err(Error::NotFound)
}

const MAX_PUBLIC_REFS_ITEMS: usize = 16;
const MAX_PUBLIC_REFS_BYTES: usize = 16 * 1024;
const MAX_THREAD_DELETION_PAGE: usize = 200;

fn contains_raw_physical_path(val: &Value) -> bool {
    const FORBIDDEN_KEYS: &[&str] = &[
        "file_path",
        "filepath",
        "physical_path",
        "local_path",
        "abs_path",
        "host_path",
        "realpath",
        "fs_path",
    ];
    match val {
        Value::String(s) => {
            let t = s.trim();
            let lower = t.to_ascii_lowercase();
            if lower.starts_with("file://")
                || lower.starts_with("/mnt/")
                || lower.starts_with("/volume")
                || lower.starts_with("/data/")
                || lower.starts_with("/home/")
                || lower.starts_with("/var/")
                || lower.starts_with("/etc/")
                || lower.starts_with("/root/")
                || lower.starts_with("\\\\")
            {
                return true;
            }
            let bytes = t.as_bytes();
            bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'\\' || bytes[2] == b'/')
        }
        Value::Array(arr) => arr.iter().any(contains_raw_physical_path),
        Value::Object(map) => map.iter().any(|(k, v)| {
            FORBIDDEN_KEYS.contains(&k.to_ascii_lowercase().as_str())
                || contains_raw_physical_path(v)
        }),
        _ => false,
    }
}

pub(super) fn validate_public_refs(
    value: Option<&Value>,
    tier: SecurityTier,
) -> Result<String> {
    let Some(val) = value else {
        return Ok("[]".to_owned());
    };
    let arr = val
        .as_array()
        .ok_or(Error::Invalid("invalid_public_refs"))?;
    if arr.len() > MAX_PUBLIC_REFS_ITEMS {
        return Err(Error::Invalid("invalid_public_refs"));
    }
    let mut seen_ids = std::collections::BTreeSet::new();
    for item in arr {
        let obj = item
            .as_object()
            .ok_or(Error::Invalid("invalid_public_refs"))?;
        let ref_id = obj
            .get("ref_id")
            .and_then(Value::as_str)
            .ok_or(Error::Invalid("invalid_public_refs"))?;
        if ref_id.is_empty()
            || ref_id.len() > 128
            || ref_id.trim() != ref_id
            || ref_id.chars().any(char::is_control)
            || !seen_ids.insert(ref_id)
        {
            return Err(Error::Invalid("invalid_public_refs"));
        }
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .ok_or(Error::Invalid("invalid_public_refs"))?;
        if kind.is_empty()
            || kind.len() > 64
            || kind.trim() != kind
            || kind.chars().any(char::is_control)
        {
            return Err(Error::Invalid("invalid_public_refs"));
        }
        if let Some(scope_v) = obj.get("scope") {
            let scope_s = scope_v
                .as_str()
                .ok_or(Error::Invalid("invalid_public_refs"))?;
            if !matches!(scope_s, "home_public" | "user_private" | "device_public") {
                return Err(Error::Invalid("invalid_public_refs"));
            }
            if !tier.is_verified() && scope_s == "user_private" {
                return Err(Error::Forbidden);
            }
        }
        if let Some(exp_v) = obj.get("expires_at_ms") {
            let exp = exp_v
                .as_i64()
                .ok_or(Error::Invalid("invalid_public_refs"))?;
            if exp < 0 {
                return Err(Error::Invalid("invalid_public_refs"));
            }
        }
        if contains_raw_physical_path(item) {
            return Err(Error::Invalid("public_ref_raw_path_forbidden"));
        }
    }
    let serialized = serde_json::to_string(val).map_err(|_| Error::Storage)?;
    if serialized.len() > MAX_PUBLIC_REFS_BYTES || serialized.contains('\0') {
        return Err(Error::Invalid("invalid_public_refs"));
    }
    Ok(serialized)
}

pub(super) fn filter_active_public_refs(raw_json: &str, now: i64) -> Vec<Value> {
    let parsed: Value = serde_json::from_str(raw_json).unwrap_or_else(|_| json!([]));
    let Some(arr) = parsed.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter(|item| {
            item.get("expires_at_ms")
                .and_then(Value::as_i64)
                .is_none_or(|exp| exp > now)
        })
        .cloned()
        .collect()
}

pub(super) fn active_public_refs_for_thread(
    c: &Connection,
    owner_id: &str,
    home_id: &str,
    thread_id: &str,
    limit: usize,
) -> Result<Vec<Value>> {
    let now = now_ms();
    let cap = limit.clamp(1, MAX_PUBLIC_REFS_ITEMS);
    let mut stmt = c.prepare(
        "SELECT public_refs_json FROM public_thread_messages
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND public_refs_json != '[]'
         ORDER BY message_seq DESC
         LIMIT 32",
    )?;
    let raw_rows = stmt
        .query_map(params![owner_id, home_id, thread_id], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out = Vec::with_capacity(cap);
    let mut seen = std::collections::BTreeSet::new();
    for raw in raw_rows {
        for item in filter_active_public_refs(&raw, now) {
            let dedup_key = item
                .get("ref_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if let Some(ref key) = dedup_key {
                if !seen.insert(key.clone()) {
                    continue;
                }
            }
            out.push(item);
            if out.len() >= cap {
                return Ok(out);
            }
        }
    }
    Ok(out)
}

pub(super) fn record_thread_deletion(
    tx: &Connection,
    owner_id: &str,
    home_id: &str,
    security_tier: &str,
    thread_id: &str,
    now: i64,
    reason: &str,
) -> Result<i64> {
    tx.execute(
        "INSERT INTO thread_deletions(owner_id,home_id,security_tier,thread_id,deleted_at_ms,reason)
         VALUES(?1,?2,?3,?4,?5,?6)",
        params![owner_id, home_id, security_tier, thread_id, now, reason],
    )?;
    Ok(tx.last_insert_rowid())
}

pub(crate) fn row_public_thread_message(
    r: &rusqlite::Row<'_>,
) -> rusqlite::Result<PublicThreadMessage> {
    let executed_raw: String = r.get(9)?;
    let blocks_raw: String = r.get(11)?;
    let refs_raw: String = r.get(12)?;
    let snap_raw: Option<String> = r.get(13)?;
    let active_refs = filter_active_public_refs(&refs_raw, now_ms());
    Ok(PublicThreadMessage {
        message_seq: r.get(0)?,
        message_id: r.get(1)?,
        thread_id: r.get(2)?,
        turn_id: r.get(3)?,
        role: r.get(4)?,
        message_kind: r.get(5)?,
        ordinal: r.get(6)?,
        source_user_message_id: r.get(7)?,
        producer_agent_id: r.get(8)?,
        executed_agents: serde_json::from_str(&executed_raw).unwrap_or_default(),
        content_text: r.get(10)?,
        blocks: serde_json::from_str(&blocks_raw).unwrap_or_else(|_| json!([])),
        public_refs: Value::Array(active_refs),
        input_snapshot: snap_raw.and_then(|s| serde_json::from_str(&s).ok()),
        row_revision: r.get(14)?,
        created_at_ms: r.get(15)?,
        updated_at_ms: r.get(16)?,
    })
}

fn delete_legacy_thread_in_tx(
    tx: &Connection,
    owner_id: &str,
    home_id: &str,
    thread_id: &str,
) -> Result<()> {
    let now = now_ms();
    tx.execute(
        "DELETE FROM summaries WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
        params![owner_id, home_id, thread_id],
    )?;
    tx.execute(
        "DELETE FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
        params![owner_id, home_id, thread_id],
    )?;
    tx.execute(
        "DELETE FROM shared_sources WHERE owner_id IN (?1, ?2) AND home_id=?3 AND thread_id=?4",
        params![owner_id, HOME_SHARED_OWNER, home_id, thread_id],
    )?;
    let thread_scope_key = format!("thread:{thread_id}");
    tx.execute(
        "DELETE FROM agent_private_entries WHERE owner_id=?1 AND home_id=?2 AND (thread_id=?3 OR scope_key=?4)",
        params![owner_id, home_id, thread_id, thread_scope_key],
    )?;
    tx.execute(
        "UPDATE jobs SET state='canceled',lease_until_ms=0,updated_at_ms=?4
         WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND state IN ('pending','running','dead')",
        params![owner_id, home_id, thread_id, now],
    )?;
    tx.execute(
        "DELETE FROM private_sources WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
        params![owner_id, home_id, thread_id],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn mirror_legacy_append_to_public_thread(
    tx: &mut rusqlite::Transaction<'_>,
    s: &Scope,
    m: &MessageInput,
    stored_ordinal: u32,
    now: i64,
    public_refs_json: &str,
    voice_session: bool,
    device_id: Option<&str>,
) -> Result<()> {
    if m.role == Role::Tool {
        return Ok(());
    }
    let init_type = if voice_session { "voice" } else { "default" };
    let init_dev = device_id.unwrap_or("");
    let sp = tx.savepoint()?;
    sp.execute(
        "INSERT OR IGNORE INTO public_threads(owner_id,home_id,thread_id,subject_kind,security_tier,thread_type,device_id,created_at_ms,updated_at_ms,last_activated_at_ms)
         VALUES(?1,?2,?3,'user','verified',?4,?5,?6,?6,?6)",
        params![s.owner_id, s.home_id, s.thread_id, init_type, init_dev, now],
    )?;
    if !init_dev.is_empty() {
        sp.execute(
            "UPDATE public_threads SET device_id=?1 WHERE owner_id=?2 AND home_id=?3 AND thread_id=?4 AND device_id='' AND thread_type IN ('voice','audio')",
            params![init_dev, s.owner_id, s.home_id, s.thread_id],
        )?;
    }
    let tier: Option<String> = sp
        .query_row(
            "SELECT security_tier FROM public_threads WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
            params![s.owner_id, s.home_id, s.thread_id],
            |r| r.get(0),
        )
        .optional()?;
    if tier.as_deref() != Some("verified") {
        return Err(Error::Forbidden);
    }
    let source_user_message_id: Option<String> = if m.role == Role::Assistant {
        sp.query_row(
            "SELECT message_id FROM public_thread_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND turn_id=?4 AND role='user'
             ORDER BY message_seq DESC LIMIT 1",
            params![s.owner_id, s.home_id, s.thread_id, m.turn_id],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    let idem = format!("legacy:{}:{}", s.agent_id, m.message_id);
    let n = sp.execute(
        "INSERT OR IGNORE INTO public_thread_messages(owner_id,home_id,thread_id,message_id,turn_id,role,message_kind,ordinal,source_user_message_id,producer_agent_id,executed_agents_json,content_text,blocks_json,public_refs_json,input_snapshot_json,idempotency_key,row_revision,created_at_ms,updated_at_ms)
         VALUES(?1,?2,?3,?4,?5,?6,'turn',?7,?8,?9,'[]',?10,'[]',?11,NULL,?12,1,?13,?13)",
        params![
            s.owner_id,
            s.home_id,
            s.thread_id,
            m.message_id,
            m.turn_id,
            role_str(&m.role),
            i64::from(stored_ordinal),
            source_user_message_id,
            s.agent_id,
            m.content,
            public_refs_json,
            idem,
            now
        ],
    )?;
    if n > 0 {
        sp.execute(
            "UPDATE public_threads SET content_revision=content_revision+1, updated_at_ms=?1, last_activated_at_ms=max(last_activated_at_ms,?1) WHERE owner_id=?2 AND home_id=?3 AND thread_id=?4",
            params![now, s.owner_id, s.home_id, s.thread_id],
        )?;
    }
    sp.commit()?;
    Ok(())
}

pub(super) fn append_non_verified_public_batch(
    c: &mut Connection,
    p: &CallerPrincipal,
    thread_id: &str,
    messages: &[MessageInput],
    public_refs: Option<&Value>,
    voice_session: bool,
    device_id: Option<&str>,
) -> Result<Value> {
    if messages.is_empty() || messages.len() > 64 {
        return Err(Error::Invalid("invalid_messages"));
    }
    validate_thread_id(thread_id)?;
    for m in messages {
        m.validate()?;
        if m.role == Role::Tool {
            return Err(Error::Invalid("invalid_role"));
        }
    }
    let refs_target_idx = public_refs.map(|_| messages.len() - 1);
    let target_refs_json = validate_public_refs(public_refs, p.security_tier)?;
    let init_type = if voice_session || matches!(p.security_tier, SecurityTier::UnverifiedVoice) {
        "voice"
    } else {
        "default"
    };
    let init_dev = device_id.unwrap_or("");
    let tx = c.transaction()?;
    let now = now_ms();
    if let Some(existing) = load_public_thread_raw(&tx, &p.owner_id, &p.home_id, thread_id)? {
        if existing.security_tier != p.security_tier.as_str() {
            return Err(Error::Forbidden);
        }
        if voice_session && !matches!(existing.thread_type.as_str(), "voice" | "audio") {
            return Err(Error::Invalid("immutable_thread_type"));
        }
        if !init_dev.is_empty() && existing.device_id.is_empty() {
            tx.execute(
                "UPDATE public_threads SET device_id=?1 WHERE owner_id=?2 AND home_id=?3 AND thread_id=?4",
                params![init_dev, p.owner_id, p.home_id, thread_id],
            )?;
        }
    } else {
        if has_implicit_legacy_thread(&tx, &p.owner_id, &p.home_id, thread_id)? {
            return Err(Error::Forbidden);
        }
        tx.execute(
            "INSERT INTO public_threads(owner_id,home_id,thread_id,subject_kind,security_tier,thread_type,device_id,created_at_ms,updated_at_ms,last_activated_at_ms)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8,?8)",
            params![
                p.owner_id,
                p.home_id,
                thread_id,
                p.subject_kind.as_str(),
                p.security_tier.as_str(),
                init_type,
                init_dev,
                now
            ],
        )?;
    }
    let mut results = Vec::with_capacity(messages.len());
    let mut last_seq = 0_i64;
    let mut all_dup = true;
    let mut last_completed = false;
    for (idx, m) in messages.iter().enumerate() {
        let item_refs_json = if refs_target_idx == Some(idx) {
            target_refs_json.as_str()
        } else {
            "[]"
        };
        let dup: Option<(i64, String, String, String, String)> = tx
            .query_row(
                "SELECT message_seq, turn_id, role, content_text, public_refs_json
                 FROM public_thread_messages
                 WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND message_id=?4",
                params![p.owner_id, p.home_id, thread_id, m.message_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        if let Some((seq, old_turn, old_role, old_content, old_refs)) = dup {
            if old_turn == m.turn_id
                && old_role == role_str(&m.role)
                && old_content == m.content
                && old_refs == item_refs_json
            {
                last_seq = seq;
                last_completed = m.role == Role::Assistant;
                results.push(json!({
                    "message_seq": seq,
                    "duplicate": true,
                    "completed": last_completed,
                    "memory_extracted": false
                }));
                continue;
            }
            return Err(Error::Conflict("idempotency_conflict"));
        }
        all_dup = false;
        let has_user: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM public_thread_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND turn_id=?4 AND role='user')",
            params![p.owner_id, p.home_id, thread_id, m.turn_id],
            |r| r.get(0),
        )?;
        if m.role == Role::Assistant && !has_user {
            return Err(Error::Conflict("turn_must_start_with_user"));
        }
        let turn_bytes: i64 = tx.query_row(
            "SELECT coalesce(sum(length(CAST(content_text AS BLOB))),0) FROM public_thread_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND turn_id=?4",
            params![p.owner_id, p.home_id, thread_id, m.turn_id],
            |r| r.get(0),
        )?;
        if turn_bytes + m.content.len() as i64 > 65536 {
            return Err(Error::Capacity);
        }
        let next_ordinal: i64 = tx.query_row(
            "SELECT coalesce(max(ordinal) + 1, 0) FROM public_thread_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND turn_id=?4",
            params![p.owner_id, p.home_id, thread_id, m.turn_id],
            |r| r.get(0),
        )?;
        let source_user_message_id: Option<String> = if m.role == Role::Assistant {
            tx.query_row(
                "SELECT message_id FROM public_thread_messages
                 WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND turn_id=?4 AND role='user'
                 ORDER BY message_seq DESC LIMIT 1",
                params![p.owner_id, p.home_id, thread_id, m.turn_id],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };
        let idem = format!("{}:{}:{}", m.turn_id, role_str(&m.role), next_ordinal);
        let item_now = now_ms();
        tx.execute(
            "INSERT INTO public_thread_messages(owner_id,home_id,thread_id,message_id,turn_id,role,message_kind,ordinal,source_user_message_id,producer_agent_id,executed_agents_json,content_text,blocks_json,public_refs_json,input_snapshot_json,idempotency_key,row_revision,created_at_ms,updated_at_ms)
             VALUES(?1,?2,?3,?4,?5,?6,'turn',?7,?8,?9,'[]',?10,'[]',?11,NULL,?12,1,?13,?13)",
            params![
                p.owner_id,
                p.home_id,
                thread_id,
                m.message_id,
                m.turn_id,
                role_str(&m.role),
                next_ordinal,
                source_user_message_id,
                p.agent_id,
                m.content,
                item_refs_json,
                idem,
                item_now
            ],
        )?;
        let seq = tx.last_insert_rowid();
        tx.execute(
            "UPDATE public_threads SET content_revision=content_revision+1, updated_at_ms=?1, last_activated_at_ms=max(last_activated_at_ms,?1)
             WHERE owner_id=?2 AND home_id=?3 AND thread_id=?4",
            params![item_now, p.owner_id, p.home_id, thread_id],
        )?;
        last_seq = seq;
        last_completed = m.role == Role::Assistant;
        results.push(json!({
            "message_seq": seq,
            "duplicate": false,
            "completed": last_completed,
            "memory_extracted": false
        }));
    }
    tx.commit()?;
    Ok(json!({
        "count": results.len(),
        "message_seq": last_seq,
        "duplicate": all_dup,
        "completed": last_completed,
        "memory_extracted": false,
        "results": results
    }))
}

pub(super) fn upsert_thread(
    c: &mut Connection,
    p: &CallerPrincipal,
    input: &UpsertThreadInput,
    voice_session: bool,
) -> Result<PublicThread> {
    let thread_id = match input.thread_id.as_deref() {
        Some(id) => {
            validate_thread_id(id)?;
            id.to_owned()
        }
        None => format!("thr_{}", uuid::Uuid::new_v4().simple()),
    };
    let tx = c.transaction()?;
    if let Some(existing) = load_public_thread_raw(&tx, &p.owner_id, &p.home_id, &thread_id)? {
        if existing.security_tier != p.security_tier.as_str() {
            return Err(Error::Forbidden);
        }
        let next_title = match &input.title {
            None => existing.title,
            Some(None) => None,
            Some(Some(t)) => {
                validate_title(t)?;
                Some(t.clone())
            }
        };
        let next_expert = match &input.pinned_expert_id {
            None => existing.pinned_expert_id,
            Some(None) => None,
            Some(Some(e)) => {
                validate_short_id(e, 128, "invalid_pinned_expert_id")?;
                Some(e.clone())
            }
        };
        let next_prefs = match &input.preferences {
            None => serde_json::to_string(&existing.preferences).unwrap_or_else(|_| "{}".to_owned()),
            Some(None) => "{}".to_owned(),
            Some(Some(v)) => validate_preferences(v)?,
        };
        let next_type = match &input.thread_type {
            None => {
                if voice_session && !matches!(existing.thread_type.as_str(), "voice" | "audio") {
                    return Err(Error::Invalid("immutable_thread_type"));
                }
                existing.thread_type.clone()
            }
            Some(tt) => {
                validate_thread_type(tt)?;
                if voice_session && !matches!(tt.as_str(), "voice" | "audio") {
                    return Err(Error::Invalid("invalid_thread_type"));
                }
                if (matches!(existing.thread_type.as_str(), "voice" | "audio")
                    || matches!(tt.as_str(), "voice" | "audio"))
                    && tt != &existing.thread_type
                {
                    return Err(Error::Invalid("immutable_thread_type"));
                }
                tt.clone()
            }
        };
        let next_device_id = match &input.device_id {
            None => existing.device_id.clone(),
            Some(None) => String::new(),
            Some(Some(d)) => {
                if !d.is_empty() {
                    validate_short_id(d, 128, "invalid_device_id")?;
                }
                d.clone()
            }
        };
        let now = now_ms();
        let next_activated = if input.touch_activated.unwrap_or(false) {
            existing.last_activated_at_ms.max(now)
        } else {
            existing.last_activated_at_ms
        };
        tx.execute(
            "UPDATE public_threads
             SET title=?1, pinned_expert_id=?2, preferences_json=?3, thread_type=?4,
                 device_id=?5, updated_at_ms=?6, last_activated_at_ms=?7
             WHERE owner_id=?8 AND home_id=?9 AND thread_id=?10",
            params![
                next_title,
                next_expert,
                next_prefs,
                next_type,
                next_device_id,
                now,
                next_activated,
                p.owner_id,
                p.home_id,
                thread_id
            ],
        )?;
        let updated = load_public_thread_raw(&tx, &p.owner_id, &p.home_id, &thread_id)?
            .ok_or(Error::Storage)?;
        tx.commit()?;
        return Ok(updated);
    }

    if !p.security_tier.is_verified()
        && has_implicit_legacy_thread(&tx, &p.owner_id, &p.home_id, &thread_id)?
    {
        return Err(Error::Forbidden);
    }
    let default_type = if voice_session { "voice" } else { "default" };
    let thread_type = input.thread_type.as_deref().unwrap_or(default_type);
    validate_thread_type(thread_type)?;
    if voice_session && !matches!(thread_type, "voice" | "audio") {
        return Err(Error::Invalid("invalid_thread_type"));
    }
    let device_id = match &input.device_id {
        Some(Some(d)) if !d.is_empty() => {
            validate_short_id(d, 128, "invalid_device_id")?;
            d.clone()
        }
        _ => String::new(),
    };
    let title = match &input.title {
        Some(Some(t)) => {
            validate_title(t)?;
            Some(t.clone())
        }
        _ => None,
    };
    let pinned_expert_id = match &input.pinned_expert_id {
        Some(Some(e)) => {
            validate_short_id(e, 128, "invalid_pinned_expert_id")?;
            Some(e.clone())
        }
        _ => None,
    };
    let prefs_json = match &input.preferences {
        Some(Some(v)) => validate_preferences(v)?,
        _ => "{}".to_owned(),
    };
    let now = now_ms();
    tx.execute(
        "INSERT INTO public_threads(owner_id,home_id,thread_id,subject_kind,security_tier,thread_type,device_id,title,pinned_expert_id,preferences_json,content_revision,mutation_revision,created_at_ms,updated_at_ms,last_activated_at_ms)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,1,0,?11,?11,?11)",
        params![
            p.owner_id,
            p.home_id,
            thread_id,
            p.subject_kind.as_str(),
            p.security_tier.as_str(),
            thread_type,
            device_id,
            title,
            pinned_expert_id,
            prefs_json,
            now
        ],
    )?;
    let created = load_public_thread_raw(&tx, &p.owner_id, &p.home_id, &thread_id)?
        .ok_or(Error::Storage)?;
    tx.commit()?;
    Ok(created)
}

pub(super) fn list_threads(
    c: &Connection,
    p: &CallerPrincipal,
    input: &ListThreadsInput,
) -> Result<ListThreadsResult> {
    let limit = input.limit.unwrap_or(20);
    if limit == 0 || limit > MAX_THREAD_LIST_LIMIT {
        return Err(Error::Invalid("invalid_limit"));
    }
    if let Some(ref tt) = input.thread_type {
        validate_thread_type(tt)?;
    }
    if let Some(ref dev) = input.device_id {
        validate_short_id(dev, 128, "invalid_device_id")?;
    }
    if input.deleted_since_seq.is_some_and(|v| v < 0) {
        return Err(Error::Invalid("invalid_deleted_since_seq"));
    }
    let exclude_voice = i32::from(input.exclude_voice.unwrap_or(false));
    let cursor = match input.cursor.as_deref() {
        None => None,
        Some(raw) => {
            let (ts_s, tid) = raw
                .split_once(':')
                .ok_or(Error::Invalid("invalid_cursor"))?;
            let ts: i64 = ts_s.parse().map_err(|_| Error::Invalid("invalid_cursor"))?;
            if tid.is_empty() || tid.len() > 256 || tid.chars().any(char::is_control) {
                return Err(Error::Invalid("invalid_cursor"));
            }
            Some((ts, tid.to_owned()))
        }
    };
    let mut stmt = c.prepare(
        "SELECT owner_id,home_id,thread_id,subject_kind,security_tier,thread_type,title,pinned_expert_id,preferences_json,content_revision,mutation_revision,created_at_ms,updated_at_ms,last_activated_at_ms,device_id
         FROM public_threads
         WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3
           AND (?4 IS NULL OR thread_type=?4)
           AND (?5 IS NULL OR last_activated_at_ms < ?5 OR (last_activated_at_ms = ?5 AND thread_id < ?6))
           AND (?8 = 0 OR thread_type NOT IN ('voice','audio'))
           AND (?9 IS NULL OR device_id = ?9)
         ORDER BY last_activated_at_ms DESC, thread_id DESC
         LIMIT ?7",
    )?;
    let (c_ts, c_tid) = match cursor {
        Some((ts, tid)) => (Some(ts), Some(tid)),
        None => (None, None),
    };
    let mut rows = stmt
        .query_map(
            params![
                p.owner_id,
                p.home_id,
                p.security_tier.as_str(),
                input.thread_type,
                c_ts,
                c_tid,
                (limit + 1) as i64,
                exclude_voice,
                input.device_id
            ],
            row_public_thread,
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let has_more = rows.len() > limit;
    if has_more {
        rows.truncate(limit);
    }
    let next_cursor = if has_more {
        rows.last()
            .map(|t| format!("{}:{}", t.last_activated_at_ms, t.thread_id))
    } else {
        None
    };
    let (deleted_threads, latest_deletion_seq, has_more_deletions) = match input.deleted_since_seq {
        None => (None, None, None),
        Some(since) => {
            let mut d_stmt = c.prepare(
                "SELECT deletion_seq, thread_id, deleted_at_ms, reason
                 FROM thread_deletions
                 WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND deletion_seq > ?4
                 ORDER BY deletion_seq ASC
                 LIMIT ?5",
            )?;
            let mut del_rows = d_stmt
                .query_map(
                    params![
                        p.owner_id,
                        p.home_id,
                        p.security_tier.as_str(),
                        since,
                        (MAX_THREAD_DELETION_PAGE + 1) as i64
                    ],
                    |r| {
                        Ok(ThreadDeletionRecord {
                            deletion_seq: r.get(0)?,
                            thread_id: r.get(1)?,
                            deleted_at_ms: r.get(2)?,
                            reason: r.get(3)?,
                        })
                    },
                )?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let more = del_rows.len() > MAX_THREAD_DELETION_PAGE;
            if more {
                del_rows.truncate(MAX_THREAD_DELETION_PAGE);
            }
            let latest = del_rows.last().map_or(since, |r| r.deletion_seq);
            (Some(del_rows), Some(latest), Some(more))
        }
    };
    Ok(ListThreadsResult {
        threads: rows,
        next_cursor,
        has_more,
        deleted_threads,
        latest_deletion_seq,
        has_more_deletions,
    })
}

pub(super) fn delete_single_thread(
    c: &mut Connection,
    p: &CallerPrincipal,
    thread_id: &str,
) -> Result<Value> {
    validate_thread_id(thread_id)?;
    let tx = c.transaction()?;
    if let Some(existing) = load_public_thread_raw(&tx, &p.owner_id, &p.home_id, thread_id)? {
        if existing.security_tier != p.security_tier.as_str() {
            return Err(Error::Forbidden);
        }
        let thread_scope_key = format!("thread:{thread_id}");
        tx.execute(
            "DELETE FROM agent_private_entries WHERE owner_id=?1 AND home_id=?2 AND security_tier=?3 AND (thread_id=?4 OR scope_key=?5)",
            params![p.owner_id, p.home_id, p.security_tier.as_str(), thread_id, thread_scope_key],
        )?;
        tx.execute(
            "DELETE FROM public_threads WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
            params![p.owner_id, p.home_id, thread_id],
        )?;
        if p.security_tier.is_verified() {
            delete_legacy_thread_in_tx(&tx, &p.owner_id, &p.home_id, thread_id)?;
            maintenance::prune(&tx)?;
        }
        let deletion_seq = record_thread_deletion(
            &tx,
            &p.owner_id,
            &p.home_id,
            p.security_tier.as_str(),
            thread_id,
            now_ms(),
            "thread_deleted",
        )?;
        tx.commit()?;
        return Ok(json!({"threadId": thread_id, "deleted": true, "deletion_seq": deletion_seq}));
    }
    if has_implicit_legacy_thread(&tx, &p.owner_id, &p.home_id, thread_id)? {
        if !p.security_tier.is_verified() {
            return Err(Error::Forbidden);
        }
        delete_legacy_thread_in_tx(&tx, &p.owner_id, &p.home_id, thread_id)?;
        maintenance::prune(&tx)?;
        let deletion_seq = record_thread_deletion(
            &tx,
            &p.owner_id,
            &p.home_id,
            p.security_tier.as_str(),
            thread_id,
            now_ms(),
            "thread_deleted",
        )?;
        tx.commit()?;
        return Ok(json!({"threadId": thread_id, "deleted": true, "deletion_seq": deletion_seq}));
    }
    tx.commit()?;
    Ok(json!({"threadId": thread_id, "deleted": false}))
}

pub(super) fn list_thread_messages(
    c: &Connection,
    p: &CallerPrincipal,
    thread_id: &str,
    input: &ListThreadMessagesInput,
) -> Result<ListThreadMessagesResult> {
    let limit = input.limit.unwrap_or(50);
    let offset = input.offset.unwrap_or(0);
    if limit == 0 || limit > MAX_MESSAGE_LIST_LIMIT {
        return Err(Error::Invalid("invalid_limit"));
    }
    if offset > MAX_MESSAGE_OFFSET {
        return Err(Error::Invalid("invalid_offset"));
    }
    if offset > 0 && input.before_message_id.is_some() {
        return Err(Error::Invalid("offset_and_before_mutually_exclusive"));
    }
    let order = input.order.as_deref().unwrap_or("asc");
    if !matches!(order, "asc" | "desc") {
        return Err(Error::Invalid("invalid_order"));
    }
    let thread = require_thread_access(c, p, thread_id)?;
    let total: i64 = c.query_row(
        "SELECT count(*) FROM public_thread_messages WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
        params![p.owner_id, p.home_id, thread_id],
        |r| r.get(0),
    )?;
    let anchor_seq = if let Some(ref before_id) = input.before_message_id {
        validate_message_id(before_id)?;
        let seq: i64 = c
            .query_row(
                "SELECT message_seq
                 FROM public_thread_messages
                 WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND message_id=?4",
                params![p.owner_id, p.home_id, thread_id, before_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        Some(seq)
    } else {
        None
    };

    let fetch_limit = (limit as i64).saturating_add(1);
    let (messages, has_more) = if let Some(a_seq) = anchor_seq {
        let sql = "SELECT message_seq,message_id,thread_id,turn_id,role,message_kind,ordinal,source_user_message_id,producer_agent_id,executed_agents_json,content_text,blocks_json,public_refs_json,input_snapshot_json,row_revision,created_at_ms,updated_at_ms
             FROM public_thread_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3 AND message_seq < ?4
             ORDER BY message_seq DESC
             LIMIT ?5";
        let mut stmt = c.prepare(sql)?;
        let mut rows = stmt
            .query_map(
                params![p.owner_id, p.home_id, thread_id, a_seq, fetch_limit],
                row_public_thread_message,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let has_more = rows.len() > limit;
        if has_more {
            rows.truncate(limit);
        }
        if order == "asc" {
            rows.reverse();
        }
        (rows, has_more)
    } else {
        let sql = if order == "desc" {
            "SELECT message_seq,message_id,thread_id,turn_id,role,message_kind,ordinal,source_user_message_id,producer_agent_id,executed_agents_json,content_text,blocks_json,public_refs_json,input_snapshot_json,row_revision,created_at_ms,updated_at_ms
             FROM public_thread_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3
             ORDER BY message_seq DESC
             LIMIT ?4 OFFSET ?5"
        } else {
            "SELECT message_seq,message_id,thread_id,turn_id,role,message_kind,ordinal,source_user_message_id,producer_agent_id,executed_agents_json,content_text,blocks_json,public_refs_json,input_snapshot_json,row_revision,created_at_ms,updated_at_ms
             FROM public_thread_messages
             WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3
             ORDER BY message_seq ASC
             LIMIT ?4 OFFSET ?5"
        };
        let mut stmt = c.prepare(sql)?;
        let mut rows = stmt
            .query_map(
                params![p.owner_id, p.home_id, thread_id, fetch_limit, offset as i64],
                row_public_thread_message,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let has_more = rows.len() > limit;
        if has_more {
            rows.truncate(limit);
        }
        (rows, has_more)
    };

    Ok(ListThreadMessagesResult {
        thread_id: thread.thread_id,
        content_revision: thread.content_revision,
        mutation_revision: thread.mutation_revision,
        messages,
        total,
        limit,
        offset,
        has_more,
    })
}
