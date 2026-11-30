//! Read projections and bounded semantic recall. Model failures are explicit in
//! the result; historical text is never fabricated or interpreted as authority.
use crate::contract::{now_ms, MemoryEntry, MemoryTier, Scope, SearchPlan, Turn};
use crate::dates::Calendar;
use crate::error::{Error, Result};
use crate::model::Model;
use crate::store::Store;
use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecallConfig {
    pub timeout_ms: u64,
    pub timezone: String,
    pub model_context_bytes: usize,
    pub media_terms: Vec<String>,
    pub context_attributes: Vec<String>,
}
impl Default for RecallConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 2000,
            context_attributes: [
                "预算",
                "地点",
                "时间",
                "日期",
                "负责人",
                "截止日",
                "安装位置",
                "会议",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            timezone: "Asia/Shanghai".into(),
            model_context_bytes: 8192,
            media_terms: [
                "播放",
                "降低",
                "音量",
                "歌曲",
                "音乐",
                "电影",
                "影片",
                "推荐",
                "音响",
                "静音",
                "暂停",
                "下一首",
                "声音",
                "play",
                "volume",
                "music",
                "movie",
                "film",
                "song",
                "speaker",
                "mute",
                "pause",
                "video",
                "recommend",
                "abspielen",
                "lauter",
                "leiser",
                "musik",
                "lautstärke",
                "empfehlen",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        }
    }
}
impl RecallConfig {
    pub fn validate(&self) -> Result<()> {
        if !(50..=10000).contains(&self.timeout_ms)
            || self.timezone.parse::<chrono_tz::Tz>().is_err()
            || !(1024..=16384).contains(&self.model_context_bytes)
            || self.context_attributes.is_empty()
            || self.context_attributes.len() > 32
            || self.context_attributes.iter().any(|s| {
                s.chars().count() < 2
                    || s.len() > 64
                    || s.trim() != s
                    || s.chars().any(char::is_control)
            })
            || self.media_terms.is_empty()
            || self.media_terms.len() > 128
            || self
                .media_terms
                .iter()
                .any(|v| v.trim().is_empty() || v.len() > 128 || v.chars().any(char::is_control))
        {
            return Err(Error::Invalid("invalid_recall_config"));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Recall {
    store: Store,
    model: Arc<dyn Model>,
    config: RecallConfig,
    calendar: Calendar,
    timezone: chrono_tz::Tz,
}
impl Recall {
    pub fn new(store: Store, model: Arc<dyn Model>, config: RecallConfig) -> Result<Self> {
        config.validate()?;
        let timezone = config
            .timezone
            .parse()
            .map_err(|_| Error::Invalid("invalid_timezone"))?;
        Ok(Self {
            store,
            model,
            config,
            calendar: Calendar::new()?,
            timezone,
        })
    }

    pub async fn public_context(&self, scope: Scope) -> Result<Value> {
        scope.validate()?;
        let started = Instant::now();
        let deadline = self.deadline(started);
        let (summary, recent_turns) = before(deadline, self.store.public_context(scope)).await?;
        let summary_pending = recent_turns
            .iter()
            .flat_map(|turn| &turn.messages)
            .any(|message| message.seq > summary.through_seq);
        Ok(json!({
            "summary_bytes":summary.text.len(),"summary":summary,
            "summary_pending":summary_pending,"summary_max_bytes":crate::contract::NOTE_STORAGE_BYTES,
            "summary_compression_threshold_bytes":crate::contract::WINDOW_BYTES,
            "recent_turns":recent_turns,"degraded":false,"elapsed_ms":elapsed(started)
        }))
    }

    pub async fn private_recent(&self, scope: Scope, turn_count: usize) -> Result<Value> {
        scope.validate()?;
        let started = Instant::now();
        let recent_turns = before(
            self.deadline(started),
            self.store.recent(scope, false, turn_count),
        )
        .await?;
        Ok(json!({"recent_turns":recent_turns,"degraded":false,"elapsed_ms":elapsed(started)}))
    }

    pub async fn shared_memory(&self, scope: Scope, query: &str) -> Result<Value> {
        scope.validate()?;
        validate_query(query)?;
        let started = Instant::now();
        let categories = before(self.deadline(started), self.store.shared(scope)).await?;
        let media = self
            .config
            .media_terms
            .iter()
            .any(|term| contains_term(query, term));
        let mut memories = Map::new();
        let mut revisions = Map::new();
        for category in categories {
            if category.value.is_null() {
                continue;
            }
            let value = match category.category.as_str() {
                "device_aliases" => filter_entries(&category.value, |entry| {
                    ["alias", "map"].iter().any(|key| {
                        entry[*key]
                            .as_str()
                            .is_some_and(|term| contains_phrase(query, term))
                    })
                }),
                "clarification_defaults" => filter_entries(&category.value, |entry| {
                    entry["command"]
                        .as_str()
                        .is_some_and(|term| command_match(query, term))
                }),
                "media_preferences" | "volume_preference" if media => Some(category.value),
                "locale_preference" | "reply_preferences" => Some(category.value),
                _ => None,
            };
            if let Some(value) = value {
                revisions.insert(category.category.clone(), category.revision.into());
                memories.insert(category.category, value);
            }
        }
        Ok(
            json!({"memories":memories,"revisions":revisions,"media_matched":media,
            "degraded":false,"elapsed_ms":elapsed(started)}),
        )
    }

    pub async fn search_private_context(
        &self,
        scope: Scope,
        query: &str,
        max_turns: usize,
        max_bytes: usize,
    ) -> Result<Value> {
        scope.validate()?;
        if !(1..=100).contains(&max_turns) || !(1..=1048576).contains(&max_bytes) {
            return Err(Error::Invalid("invalid_search_limits"));
        }
        validate_query(query)?;
        let started = Instant::now();
        let deadline = self.deadline(started);
        if crate::private_policy::rules()?.skip_context_recall(query) {
            return Ok(search_not_required(
                started,
                SearchPlan {
                    date_term: vec![],
                    keywords: vec![],
                },
                max_turns,
                max_bytes,
            ));
        }
        let recent_turns = before(deadline, self.store.recent(scope.clone(), false, 3)).await?;
        let request_time = now_ms();
        let model_result = before(deadline, self.model.complete("search_plan", json!({
            "query":query,"recent_turns":search_context(&recent_turns,self.config.model_context_bytes),
            "timezone":self.config.timezone,"now_ms":request_time,
        }), remaining(deadline))).await;
        let mut plan = match model_result.and_then(parse_plan) {
            Ok(plan) => plan,
            Err(error) => return Ok(search_degraded(started, error, max_turns, max_bytes)),
        };
        if plan.date_term.is_empty() && plan.keywords.is_empty() {
            return Ok(search_not_required(started, plan, max_turns, max_bytes));
        }
        let today = Utc
            .timestamp_millis_opt(request_time)
            .single()
            .ok_or(Error::Invalid("invalid_clock"))?
            .with_timezone(&self.timezone)
            .date_naive();
        let windows = match self.calendar.resolve(query, &plan.date_term, today) {
            Ok(windows) => windows,
            Err(error) => return Ok(search_degraded(started, error, max_turns, max_bytes)),
        };
        if !plan.keywords.is_empty() && windows.iter().all(|w| w.start == today && w.end == today) {
            plan.date_term.clear();
        }
        let converted = windows
            .into_iter()
            .map(|window| {
                window
                    .millis(self.timezone)
                    .map(|(since, until)| (Some(since), Some(until)))
            })
            .collect::<Result<Vec<_>>>();
        let ranges = match converted {
            Ok(ranges) => ranges,
            Err(error) => return Ok(search_degraded(started, error, max_turns, max_bytes)),
        };
        let mut keyword_groups = plan
            .keywords
            .iter()
            .map(|keyword| {
                let suffix = self
                    .config
                    .context_attributes
                    .iter()
                    .filter(|suffix| {
                        keyword.ends_with(suffix.as_str())
                            && keyword[..keyword.len() - suffix.len()].chars().count() >= 2
                    })
                    .max_by_key(|suffix| suffix.len());
                match suffix {
                    Some(suffix) => vec![
                        keyword[..keyword.len() - suffix.len()].to_owned(),
                        suffix.clone(),
                    ],
                    None => vec![keyword.clone()],
                }
            })
            .collect::<Vec<_>>();
        // Attribute-only alternatives must not turn a named-entity query into
        // a global budget/date search. Pair standalone attributes with entities;
        // different entities or requested attributes remain OR alternatives.
        let attributes = keyword_groups
            .iter()
            .filter(|g| g.len() == 1 && self.config.context_attributes.contains(&g[0]))
            .map(|g| g[0].clone())
            .collect::<Vec<_>>();
        if !attributes.is_empty() {
            let entities = keyword_groups
                .iter()
                .filter(|g| !(g.len() == 1 && attributes.contains(&g[0])))
                .collect::<Vec<_>>();
            if !entities.is_empty() {
                let mut scoped = Vec::new();
                for group in entities {
                    if group.len() > 1 {
                        scoped.push(group.clone());
                    }
                    let subject = group
                        .iter()
                        .filter(|word| !self.config.context_attributes.contains(word))
                        .cloned()
                        .collect::<Vec<_>>();
                    for attribute in &attributes {
                        let mut conjunct = subject.clone();
                        conjunct.push(attribute.clone());
                        scoped.push(conjunct);
                    }
                }
                scoped.sort();
                scoped.dedup();
                keyword_groups = scoped;
            }
        }
        let turns = before(
            deadline,
            self.store
                .search_turns(scope, ranges, keyword_groups.clone(), max_turns + 1),
        )
        .await?;
        let mut selected = Vec::new();
        let mut bytes = 0;
        let mut limit_reason = None;
        for turn in turns {
            if selected.len() >= max_turns {
                limit_reason = Some("max_turns");
                break;
            }
            let size: usize = turn.messages.iter().map(|m| m.input.content.len()).sum();
            if bytes + size > max_bytes {
                limit_reason = Some("max_bytes");
                break;
            }
            bytes += size;
            selected.push(turn);
        }
        let turn_count = selected.len();
        let mut messages = selected
            .into_iter()
            .flat_map(|t| t.messages)
            .collect::<Vec<_>>();
        messages.sort_by_key(|m| (m.created_at_ms, m.seq));
        let mut result = Vec::new();
        for message in messages {
            let mut value = serde_json::to_value(&message)?;
            if let Some(timestamp) = Utc.timestamp_millis_opt(message.created_at_ms).single() {
                value["created_at"] = timestamp.with_timezone(&self.timezone).to_rfc3339().into();
            }
            result.push(value);
        }
        Ok(
            json!({"plan":plan,"keyword_groups":keyword_groups,"messages":result,"retrieval_required":true,"turn_count":turn_count,
            "content_bytes":bytes,"max_turns":max_turns,"max_bytes":max_bytes,"limit_reason":limit_reason,
            "truncated":limit_reason.is_some(),"degraded":false,"elapsed_ms":elapsed(started)}),
        )
    }

    pub async fn private_memory(&self, scope: Scope, query: &str) -> Result<Value> {
        scope.validate()?;
        validate_query(query)?;
        let started = Instant::now();
        let deadline = started + Duration::from_millis(self.config.timeout_ms.min(2000) + 100);
        if crate::private_policy::rules()?.skip_recall(query) {
            return Ok(
                json!({"profile":[],"memories":[],"retrieval_required":false,"degraded":false,"elapsed_ms":elapsed(started)}),
            );
        }
        let snapshot = before(deadline, self.store.private(scope.clone())).await?;
        let profile = snapshot
            .entries
            .iter()
            .filter(|m| m.tier == MemoryTier::Profile)
            .cloned()
            .collect::<Vec<_>>();
        let mut candidates = snapshot
            .entries
            .iter()
            .filter(|m| m.tier == MemoryTier::Active)
            .cloned()
            .collect::<Vec<_>>();
        let recent = before(deadline, self.store.recent(scope.clone(), false, 3)).await;
        let cold = snapshot
            .entries
            .iter()
            .filter(|m| m.tier == MemoryTier::Outdated && m.superseded_by.is_none())
            .cloned()
            .collect::<Vec<_>>();
        let cold_query = match &recent {
            Ok(turns) => format!(
                "{} {}",
                query,
                turns
                    .iter()
                    .flat_map(|t| &t.messages)
                    .filter(|m| m.input.role == crate::contract::Role::User)
                    .rev()
                    .take(3)
                    .map(|m| m.input.content.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
            Err(_) => query.to_owned(),
        };
        let cold = crate::retrieval::rank(&cold_query, &cold, false, now_ms(), 5);
        candidates.extend(cold);
        if candidates.is_empty() {
            return Ok(
                json!({"profile":profile,"memories":[],"revision":snapshot.revision,
                "degraded":false,"elapsed_ms":elapsed(started)}),
            );
        }
        // Exactly all active + BM25 top five cold. Storage already bounds the
        // texts to at most 2KiB + 10KiB; never prune active for model speed.
        let model_deadline = (Instant::now()
            + Duration::from_millis(self.config.timeout_ms.min(2000)))
        .min(deadline - Duration::from_millis(50));
        let selected = match recent {
            Ok(recent_turns) => before(model_deadline,self.model.complete("select_memory",json!({
                "query":query,"recent_turns":search_context(&recent_turns,self.config.model_context_bytes),
                "candidates":candidates.iter().enumerate().map(|(index,m)|(format!("c{index}"),Value::String(m.text.clone()))).collect::<Map<_,_>>()
            }),remaining(model_deadline))).await.and_then(|output| select_ids(output,&candidates)),
            Err(error) => Err(error),
        };
        let (mut memories, mut degraded, mut reason) = match selected {
            Ok(memories) => (memories, false, None),
            Err(error) => (
                crate::retrieval::rank(
                    query,
                    &snapshot
                        .entries
                        .iter()
                        .filter(|m| m.tier != MemoryTier::Profile)
                        .cloned()
                        .collect::<Vec<_>>(),
                    true,
                    now_ms(),
                    5,
                ),
                true,
                Some(error.to_string()),
            ),
        };
        crate::retrieval::disambiguate(query, &mut memories, &candidates);
        let current = before(deadline, self.store.private(scope.clone())).await?;
        if current.revision != snapshot.revision {
            let current_candidates = current
                .entries
                .iter()
                .filter(|m| m.tier != MemoryTier::Profile && m.superseded_by.is_none())
                .cloned()
                .collect::<Vec<_>>();
            memories = crate::retrieval::rank(query, &current_candidates, true, now_ms(), 5);
            degraded = true;
            reason = Some("memory_changed_during_recall".to_owned());
        }
        let ids = memories.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        let access_recorded = if ids.is_empty() {
            true
        } else {
            // No detached write after the response. A slow touch never exceeds the
            // request deadline; callers can distinguish an unrecorded memory access.
            before(deadline, self.store.touch(scope.clone(), ids))
                .await
                .is_ok()
        };
        let after = before(deadline, self.store.private(scope.clone())).await?;
        let profile = after
            .entries
            .iter()
            .filter(|m| m.tier == MemoryTier::Profile)
            .cloned()
            .collect::<Vec<_>>();
        memories.retain_mut(|m| {
            if let Some(live) = after
                .entries
                .iter()
                .find(|e| e.id == m.id && e.superseded_by.is_none())
            {
                *m = live.clone();
                true
            } else {
                false
            }
        });
        Ok(
            json!({"profile":profile,"memories":memories,"revision":after.revision,
            "degraded":degraded,"reason":reason,"access_recorded":access_recorded,
            "retrieval_method":if degraded {"bm25_decay_fallback"} else {"model"},
            "model_candidate_count":candidates.len(),"model_candidate_content_bytes":candidates.iter().map(|m|m.text.len()).sum::<usize>(),
            "elapsed_ms":elapsed(started)}),
        )
    }

    fn deadline(&self, started: Instant) -> Instant {
        started + Duration::from_millis(self.config.timeout_ms)
    }
}

async fn before<T>(deadline: Instant, operation: impl Future<Output = Result<T>>) -> Result<T> {
    timeout_at(deadline, operation)
        .await
        .map_err(|_| Error::Deadline)?
}
fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}
fn elapsed(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}
fn validate_query(query: &str) -> Result<()> {
    if query.trim().is_empty() || query.len() > 8192 || query.chars().any(|c| c == '\0') {
        return Err(Error::Invalid("invalid_query"));
    }
    Ok(())
}
fn parse_plan(value: Value) -> Result<SearchPlan> {
    let mut plan: SearchPlan = serde_json::from_value(value)?;
    if plan.date_term.len() > 4 || plan.keywords.len() > 8 {
        return Err(Error::ModelOutput);
    }
    let mut seen = BTreeSet::new();
    for keyword in &plan.keywords {
        if keyword.trim().is_empty() || keyword.len() > 128 || keyword.chars().any(char::is_control)
        {
            return Err(Error::ModelOutput);
        }
    }
    plan.keywords
        .retain(|keyword| seen.insert(keyword.trim().to_lowercase()));
    for keyword in &mut plan.keywords {
        *keyword = keyword.trim().to_owned();
    }
    Ok(plan)
}
fn search_degraded(started: Instant, error: Error, max_turns: usize, max_bytes: usize) -> Value {
    json!({"messages":[],"turn_count":0,"content_bytes":0,"max_turns":max_turns,"max_bytes":max_bytes,"limit_reason":null,
        "retrieval_required":null,"truncated":false,"degraded":true,"reason":error.to_string(),
        "elapsed_ms":elapsed(started)})
}
fn select_ids(value: Value, candidates: &[MemoryEntry]) -> Result<Vec<MemoryEntry>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Selection {
        ids: Vec<String>,
    }
    let selection: Selection = serde_json::from_value(value)?;
    if selection.ids.len() > 5 {
        return Err(Error::ModelOutput);
    }
    let mut seen = HashSet::new();
    selection
        .ids
        .into_iter()
        .map(|id| {
            if !seen.insert(id.clone()) {
                return Err(Error::ModelOutput);
            }
            // Labels are scoped to this one bounded snapshot. Long persistent
            // identifiers never consume the model's small selection budget.
            candidates
                .iter()
                .enumerate()
                .find(|(index, _)| format!("c{index}") == id)
                .map(|(_, entry)| entry.clone())
                .ok_or(Error::ModelOutput)
        })
        .collect()
}
fn filter_entries(value: &Value, predicate: impl Fn(&Value) -> bool) -> Option<Value> {
    let entries = value
        .as_array()?
        .iter()
        .filter(|entry| predicate(entry))
        .cloned()
        .collect::<Vec<_>>();
    (!entries.is_empty()).then_some(Value::Array(entries))
}
fn normalized(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn contains_phrase(query: &str, phrase: &str) -> bool {
    let phrase = normalized(phrase);
    !phrase.is_empty() && normalized(query).contains(&phrase)
}
fn contains_term(query: &str, term: &str) -> bool {
    let query = query.to_lowercase();
    let term = term.trim().to_lowercase();
    if term.is_ascii() {
        query.match_indices(&term).any(|(index, _)| {
            let before = query[..index].chars().next_back();
            let after = query[index + term.len()..].chars().next();
            !before.is_some_and(|c| c.is_ascii_alphanumeric())
                && !after.is_some_and(|c| c.is_ascii_alphanumeric())
        })
    } else {
        query.contains(&term)
    }
}
fn grams(text: &str) -> BTreeSet<String> {
    let normalized = normalized(text);
    let chars = normalized.chars().collect::<Vec<_>>();
    chars
        .windows(2)
        .map(|pair| pair.iter().collect::<String>())
        .collect()
}
fn command_match(query: &str, command: &str) -> bool {
    if contains_phrase(query, command) {
        return true;
    }
    let command = grams(command);
    let query = grams(query);
    !command.is_empty()
        && query.intersection(&command).count() >= 3
        && query.intersection(&command).count() * 10 >= command.len() * 8
}
/// Short recent context is input to a model, not the complete evidence response.
/// UTF-8 is preserved and truncation is declared for each message and the view.
fn model_context(turns: &[Turn], budget: usize) -> Value {
    let mut bytes = 0;
    let mut messages = Vec::new();
    let mut truncated = false;
    for (index, turn) in turns.iter().enumerate().rev() {
        for message in turn.messages.iter().rev() {
            if bytes >= budget || messages.len() >= 16 {
                truncated = true;
                break;
            }
            let limit = (budget - bytes).min(2048);
            let mut end = message.input.content.len().min(limit);
            while !message.input.content.is_char_boundary(end) {
                end -= 1;
            }
            let content = &message.input.content[..end];
            bytes += content.len();
            let clipped = end < message.input.content.len();
            truncated |= clipped;
            // A local label preserves turn grouping without repeating opaque
            // persistent identifiers in every model message.
            messages.push(
                json!({"turn_id":format!("t{index}"),"role":message.input.role,
                "content":content,"created_at_ms":message.created_at_ms,"truncated":clipped}),
            );
        }
    }
    messages.reverse();
    json!({"messages":messages,"truncated":truncated})
}

fn search_not_required(
    started: Instant,
    plan: SearchPlan,
    max_turns: usize,
    max_bytes: usize,
) -> Value {
    json!({"plan":plan,"messages":[],"retrieval_required":false,
        "truncated":false,"turn_count":0,"content_bytes":0,"max_turns":max_turns,
        "max_bytes":max_bytes,"limit_reason":null,"degraded":false,"elapsed_ms":elapsed(started)})
}

// Date resolution belongs to Calendar. Timestamps and redundant per-message
// truncation flags do not help the model resolve an entity reference.
fn search_context(turns: &[Turn], budget: usize) -> Value {
    let mut context = model_context(turns, budget);
    if let Some(messages) = context["messages"].as_array_mut() {
        for message in messages {
            if let Some(fields) = message.as_object_mut() {
                fields.remove("created_at_ms");
                fields.remove("truncated");
            }
        }
    }
    context
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_is_strict_bounded_and_literal() {
        assert!(parse_plan(json!({"date_term":[],"keywords":[],"path":"/etc"})).is_err());
        assert!(parse_plan(json!({"date_term":[],"keywords":["x".repeat(129)]})).is_err());
        let plan =
            parse_plan(json!({"date_term":[],"keywords":[" %_ ","%_","' OR 1=1 --"]})).unwrap();
        assert_eq!(plan.keywords, vec!["%_", "' OR 1=1 --"]);
    }
    #[test]
    fn matching_does_not_treat_embedded_english_as_media_command() {
        assert!(contains_term("Please PLAY music", "play"));
        assert!(!contains_term("display a table", "play"));
        assert!(!contains_term("explain the playground", "play"));
        assert!(contains_term("音量降低", "音量"));
        assert!(command_match("帮我打开卧室灯光吧", "打开卧室灯光"));
        assert!(!command_match("打开厨房灯光", "打开卧室灯光"));
    }
    #[test]
    fn config_rejects_unbounded_work_and_invalid_timezone() {
        let mut config = RecallConfig {
            timeout_ms: 0,
            ..RecallConfig::default()
        };
        assert!(config.validate().is_err());
        config = RecallConfig {
            timezone: "Mars".into(),
            ..RecallConfig::default()
        };
        assert!(config.validate().is_err());
    }
    #[test]
    fn semantic_selection_never_accepts_duplicate_unknown_or_more_than_five_ids() {
        let candidates = (0..6)
            .map(|n| MemoryEntry {
                id: format!("m{n}"),
                text: "测试记忆".into(),
                tier: MemoryTier::Active,
                created_at_ms: 1,
                updated_at_ms: 1,
                last_accessed_at_ms: 0,
                source_thread_id: "thread".into(),
                source_turn_id: "turn".into(),
                user_asserted: true,
                evidence: "测试记忆".into(),
                superseded_by: None,
                usage: Default::default(),
            })
            .collect::<Vec<_>>();
        for value in [
            json!({"ids":["c0","c0"]}),
            json!({"ids":["unknown"]}),
            json!({"ids":["c0","c1","c2","c3","c4","c5"]}),
            json!({"ids":["c0"],"extra":"x"}),
            json!({"ids":["m0"]}),
        ] {
            assert!(select_ids(value, &candidates).is_err());
        }
        assert_eq!(
            select_ids(json!({"ids":["c4","c0"]}), &candidates)
                .unwrap()
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["m4", "m0"]
        );
    }
    #[test]
    fn model_context_preserves_recent_evidence_and_grouping_with_short_identifiers() {
        use crate::contract::{Message, MessageInput, Role};
        let mut turns = Vec::new();
        for index in 0..3 {
            let turn_id = format!("opaque-{}-{index}", "a".repeat(100));
            turns.push(Turn {
                turn_id: turn_id.clone(),
                completed_at_ms: index,
                messages: vec![Message {
                    memory_extracted: false,
                    seq: index,
                    input: MessageInput {
                        message_id: format!("message-{index}"),
                        turn_id,
                        ordinal: 0,
                        role: Role::User,
                        content: format!("{index}{}。", "中文".repeat(400)),
                        final_message: false,
                    },
                    created_at_ms: index,
                }],
            });
        }
        let value = model_context(&turns, 3071);
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["turn_id"], "t1");
        assert_eq!(messages[1]["turn_id"], "t2");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["created_at_ms"], 2);
        assert!(messages[1]["content"]
            .as_str()
            .unwrap()
            .starts_with("2中文"));
        assert!(
            messages
                .iter()
                .map(|m| m["content"].as_str().unwrap().len())
                .sum::<usize>()
                <= 3071
        );
        assert_eq!(value["truncated"], true);
        assert!(!value.to_string().contains("opaque"));
    }
}
