use crate::error::{Error, Result};
use chrono::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const WINDOW_BYTES: usize = 4096;
pub const NOTE_REFINED_BYTES: usize = 320;
pub const NOTE_STORAGE_BYTES: usize = WINDOW_BYTES + NOTE_REFINED_BYTES + 1;
pub const DREAM_CHANGE_THRESHOLD: u32 = 5;
pub const DREAM_MIN_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;
pub const MEMORY_TEXT_BYTES: usize = 512;
pub const MEMORY_TEXT_SOFT_BYTES: usize = 320;
pub const EXPLICIT_PRIVATE_TEXT_BYTES: usize = 16 * 1024;
pub const RECALL_TRIGGER_ITEMS: usize = 10;
pub const RECALL_TRIGGER_BYTES: usize = 512;
pub const RECALL_TRIGGER_TEXT_BYTES: usize = 64;
pub const DEFAULT_PUBLIC_AGENT: &str = "master-agent";
pub const MAX_TURN_ID_BYTES: usize = 128;
pub const MAX_MEMORY_ID_BYTES: usize = 128;
pub const MAX_MESSAGE_ID_BYTES: usize = 256;
pub const HOME_SHARED_OWNER: &str = "__home__";
pub const MAX_BLOCKS_JSON_BYTES: usize = 256 * 1024;
pub const MAX_PAYLOAD_JSON_BYTES: usize = 256 * 1024;
pub const MAX_INPUT_SNAPSHOT_BYTES: usize = 64 * 1024;
pub const MAX_EPHEMERAL_TTL_MS: i64 = 30 * 60 * 1000;
pub const THREAD_PRIVATE_ENTRY_LIMIT: usize = 256;
pub const EPHEMERAL_PRIVATE_ENTRY_LIMIT: usize = 32;
pub const EPHEMERAL_ACTIVE_SESSIONS_LIMIT: usize = 64;
pub const SHARED_TOMBSTONE_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub const SUPERSEDED_ENTRY_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;
pub const DEFAULT_MAX_PRIVATE_MEMORIES: usize = 200;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SubjectKind {
    User,
    DevicePublic,
}

impl SubjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::DevicePublic => "device_public",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "user" => Some(Self::User),
            "device_public" => Some(Self::DevicePublic),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SecurityTier {
    Verified,
    UnverifiedVoice,
    DevicePublic,
}

impl SecurityTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::UnverifiedVoice => "unverified_voice",
            Self::DevicePublic => "device_public",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "verified" => Some(Self::Verified),
            "unverified_voice" => Some(Self::UnverifiedVoice),
            "device_public" => Some(Self::DevicePublic),
            _ => None,
        }
    }

    pub fn is_verified(self) -> bool {
        matches!(self, Self::Verified)
    }

    pub fn allows_user_memories(self) -> bool {
        matches!(self, Self::Verified)
    }

    pub fn allows_private_memories(self) -> bool {
        matches!(self, Self::Verified)
    }

    pub fn allows_memory_writes(self) -> bool {
        matches!(self, Self::Verified)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerPrincipal {
    pub owner_id: String,
    pub home_id: String,
    pub agent_id: String,
    pub subject_kind: SubjectKind,
    pub security_tier: SecurityTier,
}

impl CallerPrincipal {
    pub fn to_scope(&self, thread_id: String) -> Scope {
        Scope {
            owner_id: self.owner_id.clone(),
            home_id: self.home_id.clone(),
            thread_id,
            agent_id: self.agent_id.clone(),
        }
    }
}

pub fn is_home_shared_category(category: &str) -> bool {
    matches!(category, "device_aliases" | "clarification_defaults")
}

pub fn scope_type_for_category(category: &str) -> &'static str {
    if is_home_shared_category(category) {
        "home"
    } else {
        "user"
    }
}

pub fn storage_owner_for_category<'a>(owner_id: &'a str, category: &str) -> &'a str {
    if is_home_shared_category(category) {
        HOME_SHARED_OWNER
    } else {
        owner_id
    }
}

pub fn validate_device_principal(raw: &str) -> Result<(String, String)> {
    if raw.len() > 256 || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(Error::Forbidden);
    }
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() != 3 || parts[0] != "dev" {
        return Err(Error::Forbidden);
    }
    let home = parts[1];
    let sn = parts[2];
    if home.is_empty() || home.len() > 128 || sn.is_empty() || sn.len() > 128 {
        return Err(Error::Forbidden);
    }
    Ok((home.to_owned(), sn.to_owned()))
}

pub fn validate_ephemeral_session_id(raw: &str) -> Result<()> {
    if raw.is_empty()
        || raw.len() > 128
        || raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == ':')
    {
        return Err(Error::Invalid("invalid_ephemeral_session_id"));
    }
    Ok(())
}

pub fn validate_kv_segment(raw: &str) -> Result<()> {
    if raw.is_empty()
        || raw.len() > 128
        || raw == "."
        || raw == ".."
        || raw.chars().any(|c| c.is_control() || c == '/')
        || raw.trim() != raw
    {
        return Err(Error::Invalid("invalid_memory_key"));
    }
    Ok(())
}

pub fn validate_subject_owner_id(raw: &str) -> Result<()> {
    if raw.is_empty()
        || raw.len() > 256
        || raw == HOME_SHARED_OWNER
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::Invalid("invalid_owner_id"));
    }
    if let Some(rest) = raw.strip_prefix("usr:") {
        if rest.is_empty() || rest.contains(':') {
            return Err(Error::Invalid("invalid_owner_id"));
        }
        return Ok(());
    }
    if raw.starts_with("dev:") {
        validate_device_principal(raw).map_err(|_| Error::Invalid("invalid_owner_id"))?;
        return Ok(());
    }
    Err(Error::Invalid("invalid_owner_id"))
}

pub fn validate_turn_id(turn_id: &str) -> Result<()> {
    if turn_id.is_empty()
        || turn_id.len() > MAX_TURN_ID_BYTES
        || turn_id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::Invalid("invalid_turn_id"));
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub owner_id: String,
    pub home_id: String,
    pub thread_id: String,
    pub agent_id: String,
}
impl Scope {
    pub fn validate(&self) -> Result<()> {
        if self.agent_id == "master_agent" {
            return Err(Error::Invalid("retired_agent_identity"));
        }
        if self.owner_id == HOME_SHARED_OWNER {
            return Err(Error::Invalid("reserved_owner_id"));
        }
        for value in [
            &self.owner_id,
            &self.home_id,
            &self.thread_id,
            &self.agent_id,
        ] {
            if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
                return Err(Error::Invalid("invalid_scope"));
            }
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    Tool,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MessageInput {
    pub message_id: String,
    pub turn_id: String,
    pub role: Role,
    pub content: String,
    #[serde(default)]
    pub lang: String,
}
impl MessageInput {
    pub fn validate(&self) -> Result<()> {
        if self.message_id.is_empty()
            || self.message_id.len() > MAX_MESSAGE_ID_BYTES
            || self.message_id.chars().any(char::is_control)
        {
            return Err(Error::Invalid("invalid_message_id"));
        }
        validate_turn_id(&self.turn_id)?;
        if self.content.trim().is_empty()
            || self.content.len() > 16384
            || self.lang.len() > 16
            || (!self.lang.trim().is_empty() && crate::lang::Lang::parse(&self.lang).is_none())
        {
            return Err(Error::Invalid("invalid_message"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Message {
    pub seq: i64,
    #[serde(default)]
    pub memory_extracted: bool,
    #[serde(flatten)]
    pub input: MessageInput,
    pub created_at_ms: i64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Turn {
    pub turn_id: String,
    pub messages: Vec<Message>,
    pub completed_at_ms: i64,
}
#[derive(Clone, Debug, Deserialize, Serialize, Default)]
pub struct Summary {
    #[serde(default)]
    pub document: NoteDocument,
    pub text: String,
    pub through_seq: i64,
    pub revision: i64,
    pub updated_at_ms: i64,
}
#[derive(Clone, Debug, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct NoteDocument {
    pub has_sections: bool,
    pub version: u32,
    pub lang: String,
    pub summaries: Vec<NoteItem>,
    pub refined: Vec<NoteItem>,
    pub compression_count: u64,
    pub omitted_items: u64,
    pub recent_omissions: Vec<NoteOmission>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NoteOmission {
    pub first_seq: i64,
    pub last_seq: i64,
    pub compression: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NoteItem {
    pub text: String,
    pub anchors: Vec<String>,
    pub first_seq: i64,
    pub last_seq: i64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SharedCategory {
    pub category: String,
    pub value: Value,
    pub revision: i64,
    pub updated_at_ms: i64,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    #[default]
    Memory,
}
fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryEntry {
    #[serde(default)]
    pub usage: MemoryUsage,
    pub id: String,
    pub text: String,
    pub kind: MemoryKind,
    pub created_at_ms: i64,
    #[serde(default)]
    pub create_time: String,
    #[serde(default)]
    pub validity_date: String,
    pub updated_at_ms: i64,
    pub last_accessed_at_ms: i64,
    pub source_thread_id: String,
    pub source_turn_id: String,
    #[serde(default)]
    pub user_asserted: bool,
    #[serde(default)]
    pub evidence: String,
    #[serde(default, alias = "recall_trigger")]
    pub recall_triggers: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub namespace: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub memory_key: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub row_revision: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub event_start_ymd: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub event_end_ymd: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub temporal_kind: String,
}
impl MemoryEntry {
    pub fn is_kv_entry(&self) -> bool {
        !self.namespace.is_empty() || !self.memory_key.is_empty()
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryUsage {
    #[serde(default = "initial_access_count")]
    pub access_count: u64,
    pub last_recalled_at_ms: Option<i64>,
    pub recall_count: u64,
    #[serde(default)]
    pub last_confirmed_at_ms: Option<i64>,
    #[serde(default)]
    pub last_reviewed_at_ms: Option<i64>,
    #[serde(default)]
    pub retention_protected: bool,
}
fn initial_access_count() -> u64 {
    1
}
impl Default for MemoryUsage {
    fn default() -> Self {
        Self {
            access_count: 1,
            last_recalled_at_ms: None,
            recall_count: 0,
            last_confirmed_at_ms: None,
            last_reviewed_at_ms: None,
            retention_protected: false,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, Default)]
pub struct MemorySnapshot {
    pub revision: i64,
    pub changes_since_review: u32,
    pub entries: Vec<MemoryEntry>,
    #[serde(default)]
    pub partial: bool,
    #[serde(default)]
    pub total_entries: usize,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Job {
    pub id: i64,
    pub message_seq: i64,
    pub scope: Scope,
    pub turn_id: String,
    pub kind: String,
    pub generation: i64,
    pub attempts: u32,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct JobSnapshot {
    #[serde(default)]
    pub dream: DreamDialoguePage,
    #[serde(default)]
    pub turn_memory_done_seq: i64,
    pub job: Job,
    pub turn: Turn,
    pub recent_turns: Vec<Turn>,
    pub summary: Summary,
    pub shared: Vec<SharedCategory>,
    pub private: MemorySnapshot,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct DreamDialoguePage {
    pub after_seq: i64,
    pub end_seq: i64,
    pub through_seq: i64,
    #[serde(default)]
    pub last_dream_at_ms: i64,
    pub messages: Vec<DreamDialogueMessage>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DreamDialogueMessage {
    pub seq: i64,
    pub thread_id: String,
    pub turn_id: String,
    pub role: Role,
    pub content: String,
    #[serde(default)]
    pub created_at_ms: i64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SharedUpdate {
    #[serde(default = "default_shared_operation")]
    pub operation: crate::shared::Operation,
    pub category: String,
    #[serde(default)]
    pub id: String,
    pub value: Value,
    pub expected_revision: i64,
}
fn default_shared_operation() -> crate::shared::Operation {
    crate::shared::Operation::Upsert
}
#[derive(Clone, Debug, Deserialize, Serialize, Default)]
pub struct MaintenanceUpdate {
    #[serde(default)]
    pub dream_cursor: Option<i64>,
    #[serde(default)]
    pub memory_extracted: bool,
    pub shared: Vec<SharedUpdate>,
    pub private: Option<MemorySnapshot>,
    #[serde(default)]
    pub deleted_private_ids: Vec<String>,
    #[serde(default)]
    pub merged_private_sources: Vec<(String, String)>,
    pub summary: Option<Summary>,
}
#[derive(Clone, Debug, Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SearchPlan {
    pub date_term: Vec<String>,
    pub keywords: Vec<String>,
}
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn date_string_from_ms(timestamp_ms: i64) -> String {
    chrono::Local
        .timestamp_millis_opt(timestamp_ms)
        .single()
        .map(|value| value.format("%Y/%m/%d").to_string())
        .unwrap_or_default()
}
pub fn memory_bytes(entries: &[MemoryEntry]) -> usize {
    entries.iter().map(|m| m.text.len() + 1).sum()
}

pub fn memory_trigger_bytes(entry: &MemoryEntry) -> usize {
    entry.recall_triggers.iter().map(|t| t.len() + 1).sum()
}

pub fn turn_lang(turn: &Turn) -> &str {
    turn.messages
        .iter()
        .find(|m| m.input.role == Role::User)
        .map_or("zh-Hans", |m| m.input.lang.as_str())
}
