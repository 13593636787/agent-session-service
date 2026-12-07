use crate::error::{Error, Result};
use chrono::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const WINDOW_BYTES: usize = 4096;
pub const NOTE_REFINED_BYTES: usize = 200;
// A maintenance pass checks the existing note before appending one line.
pub const NOTE_STORAGE_BYTES: usize = WINDOW_BYTES + NOTE_REFINED_BYTES + 1;
pub const MEMORY_ITEMS: usize = 200;
pub const DREAM_CHANGE_THRESHOLD: u32 = 5;
pub const MEMORY_TEXT_BYTES: usize = 512;
pub const RECALL_TRIGGER_ITEMS: usize = 8;
pub const RECALL_TRIGGER_BYTES: usize = 512;
pub const RECALL_TRIGGER_TEXT_BYTES: usize = 64;
/// Synthetic-test default only; production public ownership comes from `[[agents]].public_writer`.
pub const DEFAULT_PUBLIC_AGENT: &str = "master-agent";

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
    #[serde(default)]
    pub ordinal: u32,
    pub role: Role,
    pub content: String,
    /// Product language tag used to constrain every maintenance/recall model response.
    #[serde(default = "default_lang")]
    pub lang: String,
    #[serde(default)]
    pub final_message: bool,
}
fn default_lang() -> String {
    "zh-Hans".to_owned()
}
impl MessageInput {
    pub fn validate(&self) -> Result<()> {
        for id in [&self.message_id, &self.turn_id] {
            if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
                return Err(Error::Invalid("invalid_message_id"));
            }
        }
        if self.content.trim().is_empty()
            || self.content.len() > 16384
            || !matches!(self.lang.as_str(), "zh-Hans" | "en" | "de")
            || self.lang.len() > 16
            || (self.final_message && self.role != Role::Assistant)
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
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Memory,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryEntry {
    #[serde(default)]
    pub usage: MemoryUsage,
    pub id: String,
    pub text: String,
    pub kind: MemoryKind,
    pub created_at_ms: i64,
    /// Calendar date at which the memory was first persisted, formatted as YYYY/MM/DD.
    #[serde(default)]
    pub create_time: String,
    /// Inclusive last valid calendar date, formatted as YYYY/MM/DD. Empty means no expiry.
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
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryUsage {
    #[serde(default = "initial_access_count")]
    pub access_count: u64,
    pub last_recalled_at_ms: Option<i64>,
    pub recall_count: u64,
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
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, Default)]
pub struct MemorySnapshot {
    pub revision: i64,
    pub changes_since_review: u32,
    pub entries: Vec<MemoryEntry>,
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
    pub job: Job,
    pub turn: Turn,
    pub recent_turns: Vec<Turn>,
    pub summary: Summary,
    pub shared: Vec<SharedCategory>,
    pub private: MemorySnapshot,
}
/// A bounded page of shared and this agent's private raw dialogue.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct DreamDialoguePage {
    pub after_seq: i64,
    pub end_seq: i64,
    pub through_seq: i64,
    pub messages: Vec<DreamDialogueMessage>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DreamDialogueMessage {
    pub seq: i64,
    pub thread_id: String,
    pub turn_id: String,
    pub role: Role,
    pub content: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SharedUpdate {
    /// Item-level storage operation. Public model output uses insert/update;
    /// both are mapped to upsert here. Empty id allocates an item id and delete
    /// removes the item identified by `id`. Older upsert callers remain valid.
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
    /// Commit this fully processed page with the memory changes, or retry it.
    #[serde(default)]
    pub dream_cursor: Option<i64>,
    /// Set by admitted extraction, never by usage/temperature maintenance alone.
    #[serde(default)]
    pub memory_extracted: bool,
    pub shared: Vec<SharedUpdate>,
    pub private: Option<MemorySnapshot>,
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

/// Use the caller supplied message language for model constraints. Legacy
/// clients omit it and are normalized to the product default at the boundary.
pub fn turn_lang(turn: &Turn) -> &str {
    turn.messages
        .iter()
        .find(|m| m.input.role == Role::User)
        .map_or("zh-Hans", |m| m.input.lang.as_str())
}
