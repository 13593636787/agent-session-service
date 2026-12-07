//! Read projections and bounded semantic recall. Model failures are explicit in
//! the result; historical text is never fabricated or interpreted as authority.
use crate::contract::{now_ms, MemoryEntry, Scope, SearchPlan, Turn};
use crate::dates::Calendar;
use crate::error::{Error, Result};
use crate::model::Model;
use crate::store::Store;
use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};

pub const DEFAULT_PRIVATE_RECALL_MODEL_TIMEOUT_MS: u64 = 3000;
pub const MIN_PRIVATE_RECALL_MODEL_TIMEOUT_MS: u64 = 1;
pub const MAX_PRIVATE_RECALL_MODEL_TIMEOUT_MS: u64 = 180_000;
pub const DEFAULT_BM25_CANDIDATES: usize = crate::retrieval::DEFAULT_BM25_CANDIDATES;
pub const DEFAULT_SCORE_CANDIDATES: usize = crate::retrieval::DEFAULT_SCORE_CANDIDATES;
pub const MAX_RECALL_CANDIDATES: usize = crate::contract::MEMORY_ITEMS;
const PRIVATE_RECALL_IO_HEADROOM_MS: u64 = 500;

/// Parse an optional caller-supplied model timeout in milliseconds:
/// - `<= 0` integer -> `Some(0)` (bypass LLM completely and execute fallback directly)
/// - `1..=180_000` integer -> `Some(ms)` (use explicit model timeout)
/// - omitted or invalid (null, non-integer, out-of-range, non-number) -> `None` (default 3s)
pub fn parse_model_timeout_ms(value: Option<&Value>) -> Option<u64> {
    let signed = value?.as_i64()?;
    if signed <= 0 {
        return Some(0);
    }
    let ms = signed as u64;
    (MIN_PRIVATE_RECALL_MODEL_TIMEOUT_MS..=MAX_PRIVATE_RECALL_MODEL_TIMEOUT_MS)
        .contains(&ms)
        .then_some(ms)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecallConfig {
    pub timeout_ms: u64,
    pub timezone: String,
    pub model_context_bytes: usize,
    pub bm25_candidates: usize,
    pub score_candidates: usize,
    pub media_terms: Vec<String>,
    pub context_attributes: Vec<String>,
}
impl Default for RecallConfig {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_PRIVATE_RECALL_MODEL_TIMEOUT_MS,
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
            bm25_candidates: DEFAULT_BM25_CANDIDATES,
            score_candidates: DEFAULT_SCORE_CANDIDATES,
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
        let total_candidates = self.bm25_candidates.saturating_add(self.score_candidates);
        if !(50..=180000).contains(&self.timeout_ms)
            || self.timezone.parse::<chrono_tz::Tz>().is_err()
            || !(1024..=16384).contains(&self.model_context_bytes)
            || !(1..=MAX_RECALL_CANDIDATES).contains(&total_candidates)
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
        let mut memories = Map::from_iter([
            ("device_aliases".to_owned(), json!([])),
            ("clarification_defaults".to_owned(), json!([])),
            (
                "media_preferences".to_owned(),
                json!({"music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[]}),
            ),
            ("volume_preference".to_owned(), json!([])),
            ("locale_preference".to_owned(), json!([])),
            ("reply_preferences".to_owned(), json!([])),
        ]);
        let mut revisions = Map::new();
        for category in categories {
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
                memories.insert(
                    category.category.clone(),
                    merge_shared_category(&category.category, value),
                );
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
        self.search_private_context_with_timeout(scope, query, max_turns, max_bytes, None)
            .await
    }

    pub async fn search_private_context_with_timeout(
        &self,
        scope: Scope,
        query: &str,
        max_turns: usize,
        max_bytes: usize,
        model_timeout_ms: Option<u64>,
    ) -> Result<Value> {
        scope.validate()?;
        if !(1..=100).contains(&max_turns) || !(1..=1048576).contains(&max_bytes) {
            return Err(Error::Invalid("invalid_search_limits"));
        }
        validate_query(query)?;
        let started = Instant::now();
        let bypass_model = model_timeout_ms == Some(0);
        let effective_timeout_ms = model_timeout_ms
            .filter(|ms| {
                (MIN_PRIVATE_RECALL_MODEL_TIMEOUT_MS..=MAX_PRIVATE_RECALL_MODEL_TIMEOUT_MS)
                    .contains(ms)
            })
            .unwrap_or(self.config.timeout_ms);
        let io_deadline = started
            + Duration::from_millis(
                effective_timeout_ms.saturating_add(PRIVATE_RECALL_IO_HEADROOM_MS),
            );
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
        let request_time = now_ms();
        let today = Utc
            .timestamp_millis_opt(request_time)
            .single()
            .ok_or(Error::Invalid("invalid_clock"))?
            .with_timezone(&self.timezone)
            .date_naive();
        if bypass_model {
            return self
                .search_private_context_fallback(
                    scope,
                    query,
                    today,
                    max_turns,
                    max_bytes,
                    started,
                    io_deadline,
                    "model_bypassed",
                )
                .await;
        }
        let recent_turns = before(io_deadline, self.store.recent(scope.clone(), false, 3)).await?;
        let model_deadline = Instant::now() + Duration::from_millis(effective_timeout_ms);
        let model_result = before(model_deadline, self.model.complete("search_plan", json!({
            "lang": recent_turns.iter().flat_map(|t| t.messages.iter()).find(|m| m.input.role == crate::contract::Role::User).map_or("zh-Hans", |m| m.input.lang.as_str()),
            "query":query,"recent_turns":search_context(&recent_turns,self.config.model_context_bytes),
            "timezone":self.config.timezone,"now_ms":request_time,
        }), remaining(model_deadline))).await;
        if matches!(model_result, Err(Error::Deadline)) {
            let fallback_deadline =
                Instant::now() + Duration::from_millis(PRIVATE_RECALL_IO_HEADROOM_MS);
            return self
                .search_private_context_fallback(
                    scope,
                    query,
                    today,
                    max_turns,
                    max_bytes,
                    started,
                    fallback_deadline,
                    "deadline_exceeded",
                )
                .await;
        }
        let plan = match model_result.and_then(parse_plan) {
            Ok(plan) => plan,
            Err(error) => return Ok(search_degraded(started, error, max_turns, max_bytes)),
        };
        if plan.date_term.is_empty() && plan.keywords.is_empty() {
            return Ok(search_not_required(started, plan, max_turns, max_bytes));
        }
        let windows = match self.calendar.resolve(query, &plan.date_term, today) {
            Ok(windows) => windows,
            Err(error) => return Ok(search_degraded(started, error, max_turns, max_bytes)),
        };
        let ranges = if windows.is_empty() {
            vec![(None, None)]
        } else {
            let converted = windows
                .into_iter()
                .map(|window| {
                    window
                        .millis(self.timezone)
                        .map(|(since, until)| (Some(since), Some(until)))
                })
                .collect::<Result<Vec<_>>>();
            match converted {
                Ok(ranges) => ranges,
                Err(error) => return Ok(search_degraded(started, error, max_turns, max_bytes)),
            }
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
            io_deadline,
            self.store
                .search_turns(scope, ranges, keyword_groups.clone(), max_turns + 1),
        )
        .await?;
        self.format_search_result(
            turns,
            plan,
            keyword_groups,
            max_turns,
            max_bytes,
            started,
            false,
            None,
            "model",
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn search_private_context_fallback(
        &self,
        scope: Scope,
        query: &str,
        today: chrono::NaiveDate,
        max_turns: usize,
        max_bytes: usize,
        started: Instant,
        deadline: Instant,
        reason: &str,
    ) -> Result<Value> {
        let extracted = self.calendar.extract_fallback_dates(query, today);
        let ranges = if extracted.windows.is_empty() {
            vec![(None, None)]
        } else {
            let mut converted = Vec::with_capacity(extracted.windows.len());
            for window in extracted.windows {
                if let Ok((since, until)) = window.millis(self.timezone) {
                    converted.push((Some(since), Some(until)));
                }
            }
            if converted.is_empty() {
                vec![(None, None)]
            } else {
                converted
            }
        };
        let terms = tokenize_fallback_query(&extracted.stripped_query);
        let plan = SearchPlan {
            date_term: extracted.date_terms,
            keywords: terms.clone(),
        };
        let keyword_groups = terms.iter().map(|t| vec![t.clone()]).collect::<Vec<_>>();
        let turns = before(
            deadline,
            self.store
                .search_turns_fallback(scope, ranges, terms, max_turns + 1),
        )
        .await?;
        self.format_search_result(
            turns,
            plan,
            keyword_groups,
            max_turns,
            max_bytes,
            started,
            true,
            Some(reason),
            "fts5_bm25_fallback",
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn format_search_result(
        &self,
        turns: Vec<Turn>,
        plan: SearchPlan,
        keyword_groups: Vec<Vec<String>>,
        max_turns: usize,
        max_bytes: usize,
        started: Instant,
        degraded: bool,
        reason: Option<&str>,
        retrieval_method: &str,
    ) -> Result<Value> {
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
        for turn in &mut selected {
            turn.messages.sort_by_key(|m| (m.created_at_ms, m.seq));
        }
        selected.sort_by_key(|t| {
            t.messages
                .first()
                .map_or((t.completed_at_ms, 0), |m| (m.created_at_ms, m.seq))
        });
        let format_rfc3339 = |ms: i64| {
            Utc.timestamp_millis_opt(ms)
                .single()
                .map(|timestamp| timestamp.with_timezone(&self.timezone).to_rfc3339())
        };
        let mut turns_json = Vec::with_capacity(selected.len());
        let mut messages = Vec::new();
        for turn in selected {
            let turn_created_ms = turn
                .messages
                .first()
                .map_or(turn.completed_at_ms, |m| m.created_at_ms);
            let create_time = format_rfc3339(turn_created_ms);
            let mut turn_messages = Vec::with_capacity(turn.messages.len());
            for message in turn.messages {
                let mut value = serde_json::to_value(&message)?;
                if let Some(ts) = format_rfc3339(message.created_at_ms) {
                    value["created_at"] = ts.into();
                }
                turn_messages.push(value);
                messages.push(message);
            }
            turns_json.push(json!({
                "turn_id": turn.turn_id,
                "create_time": create_time,
                "messages": turn_messages,
            }));
        }
        messages.sort_by_key(|m| (m.created_at_ms, m.seq));
        let mut result = Vec::with_capacity(messages.len());
        for message in messages {
            let mut value = serde_json::to_value(&message)?;
            if let Some(ts) = format_rfc3339(message.created_at_ms) {
                value["created_at"] = ts.into();
            }
            result.push(value);
        }
        let mut body = json!({
            "plan": plan,
            "keyword_groups": keyword_groups,
            "turns": turns_json,
            "messages": result,
            "retrieval_required": true,
            "turn_count": turn_count,
            "content_bytes": bytes,
            "max_turns": max_turns,
            "max_bytes": max_bytes,
            "limit_reason": limit_reason,
            "truncated": limit_reason.is_some(),
            "degraded": degraded,
            "retrieval_method": retrieval_method,
            "elapsed_ms": elapsed(started)
        });
        if let Some(reason) = reason {
            body["reason"] = json!(reason);
        }
        Ok(body)
    }

    pub async fn private_memory(&self, scope: Scope, query: &str) -> Result<Value> {
        self.private_memory_with_timeout(scope, query, None).await
    }

    pub async fn private_memory_with_timeout(
        &self,
        scope: Scope,
        query: &str,
        model_timeout_ms: Option<u64>,
    ) -> Result<Value> {
        scope.validate()?;
        validate_query(query)?;
        let started = Instant::now();
        let bypass_model = model_timeout_ms == Some(0);
        let effective_timeout_ms = model_timeout_ms
            .filter(|ms| {
                (MIN_PRIVATE_RECALL_MODEL_TIMEOUT_MS..=MAX_PRIVATE_RECALL_MODEL_TIMEOUT_MS)
                    .contains(ms)
            })
            .unwrap_or(self.config.timeout_ms);
        let io_deadline = started
            + Duration::from_millis(
                effective_timeout_ms.saturating_add(PRIVATE_RECALL_IO_HEADROOM_MS),
            );
        if crate::private_policy::rules()?.skip_recall(query) {
            return Ok(
                json!({"memories":[],"retrieval_required":false,"degraded":false,"elapsed_ms":elapsed(started)}),
            );
        }
        let snapshot = before(io_deadline, self.store.private(scope.clone())).await?;
        let local_now = chrono::Utc::now().with_timezone(&self.timezone);
        let today = local_now.date_naive();
        let valid_entries = snapshot
            .entries
            .iter()
            .filter(|entry| {
                crate::dates::validity_expired(&entry.validity_date, today)
                    .is_ok_and(|expired| !expired)
            })
            .cloned()
            .collect::<Vec<_>>();
        let candidates = crate::retrieval::candidates_with_limits(
            query,
            &valid_entries,
            now_ms(),
            self.config.bm25_candidates,
            self.config.score_candidates,
        );
        if candidates.is_empty() {
            return Ok(json!({"memories":[],"revision":snapshot.revision,
                "degraded":false,"elapsed_ms":elapsed(started)}));
        }
        let (mut memories, mut degraded, mut reason) = if bypass_model {
            (
                crate::retrieval::rank(query, &valid_entries, true, now_ms(), 5),
                true,
                Some("model_bypassed".to_owned()),
            )
        } else {
            let recent = before(io_deadline, self.store.recent(scope.clone(), false, 3)).await;
            let model_deadline = Instant::now() + Duration::from_millis(effective_timeout_ms);
            let selected = match recent {
                Ok(recent_turns) => before(model_deadline,self.model.complete("select_memory",json!({
                    "lang": recent_turns.iter().flat_map(|t| t.messages.iter()).find(|m| m.input.role == crate::contract::Role::User).map_or("zh-Hans", |m| m.input.lang.as_str()),
                    "current_time": {
                        "date": today.format("%Y/%m/%d").to_string(),
                    },
                    "query":query,"recent_turns":search_context(&recent_turns,self.config.model_context_bytes),
                    "candidates":candidates.iter().enumerate().map(|(index,m)|{
                        let value = json!({
                            "text": m.text,
                            "create_time": m.create_time,
                        });
                        (format!("c{index}"), value)
                    }).collect::<Map<_,_>>()
                }),remaining(model_deadline))).await.and_then(|output| select_ids(output,&candidates)),
                Err(error) => Err(error),
            };
            match selected {
                Ok(memories) => (memories, false, None),
                Err(error) => (
                    crate::retrieval::rank(query, &valid_entries, true, now_ms(), 5),
                    true,
                    Some(error.to_string()),
                ),
            }
        };
        crate::retrieval::disambiguate(query, &mut memories, &candidates);
        let finalize_deadline =
            Instant::now() + Duration::from_millis(PRIVATE_RECALL_IO_HEADROOM_MS);
        let current = before(finalize_deadline, self.store.private(scope.clone())).await?;
        if current.revision != snapshot.revision {
            let current_candidates = current
                .entries
                .into_iter()
                .filter(|entry| {
                    crate::dates::validity_expired(&entry.validity_date, today)
                        .is_ok_and(|expired| !expired)
                })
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
            before(finalize_deadline, self.store.touch(scope.clone(), ids))
                .await
                .is_ok()
        };
        let after = before(finalize_deadline, self.store.private(scope.clone())).await?;
        memories.retain_mut(|m| {
            if let Some(live) = after.entries.iter().find(|e| e.id == m.id) {
                *m = live.clone();
                true
            } else {
                false
            }
        });
        Ok(json!({"memories":memories,"revision":after.revision,
            "degraded":degraded,"reason":reason,"access_recorded":access_recorded,
            "retrieval_method":if degraded {"bm25_decay_fallback"} else {"model"},
            "model_candidate_count":candidates.len(),"model_candidate_content_bytes":candidates.iter().map(|m|m.text.len()).sum::<usize>(),
            "elapsed_ms":elapsed(started)}))
    }

    fn deadline(&self, started: Instant) -> Instant {
        started + Duration::from_millis(self.config.timeout_ms)
    }
}

fn merge_shared_category(category: &str, value: Value) -> Value {
    let mut entries = value.as_array().cloned().unwrap_or_default();
    let newest = |left: &Value, right: &Value| {
        left.get("create_time")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(
                right
                    .get("create_time")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
            .then_with(|| {
                left.get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .cmp(right.get("id").and_then(Value::as_str).unwrap_or_default())
            })
    };
    match category {
        "device_aliases" => {
            let mut selected = BTreeMap::<String, Value>::new();
            for entry in entries.drain(..) {
                let key = entry
                    .get("alias")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                if key.is_empty() {
                    continue;
                }
                if selected
                    .get(&key)
                    .is_none_or(|old| newest(&entry, old).is_gt())
                {
                    selected.insert(key, entry);
                }
            }
            Value::Array(selected.into_values().collect())
        }
        "clarification_defaults" => {
            let mut selected = BTreeMap::<String, Value>::new();
            for entry in entries.drain(..) {
                let key = entry
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                if key.is_empty() {
                    continue;
                }
                if selected
                    .get(&key)
                    .is_none_or(|old| newest(&entry, old).is_gt())
                {
                    selected.insert(key, entry);
                }
            }
            Value::Array(selected.into_values().collect())
        }
        "volume_preference" => entries
            .into_iter()
            .max_by(|a, b| newest(a, b))
            .map_or_else(|| json!([]), |entry| json!([entry])),
        "locale_preference" => entries
            .into_iter()
            .max_by(|a, b| newest(a, b))
            .map_or_else(|| json!([]), |entry| json!([entry])),
        "media_preferences" => {
            let mut result =
                json!({"music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[]});
            for entry in entries {
                for key in ["music_like", "music_dislike", "video_like", "video_dislike"] {
                    let Some(values) = entry.get(key).and_then(Value::as_array) else {
                        continue;
                    };
                    let Some(target) = result.get_mut(key).and_then(Value::as_array_mut) else {
                        continue;
                    };
                    for item in values {
                        if !target.iter().any(|old| old == item) {
                            target.push(item.clone());
                        }
                    }
                }
            }
            result
        }
        "reply_preferences" => {
            let mut result = Vec::new();
            for entry in entries {
                let Some(text) = entry.get("text") else {
                    continue;
                };
                if !result
                    .iter()
                    .any(|old: &Value| old.get("text") == Some(text))
                {
                    result.push(entry);
                }
            }
            Value::Array(result)
        }
        _ => Value::Array(entries),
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
    let mut plan: SearchPlan =
        serde_json::from_value(crate::model::normalize_output("search_plan", value))?;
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
    json!({"turns":[],"messages":[],"turn_count":0,"content_bytes":0,"max_turns":max_turns,"max_bytes":max_bytes,"limit_reason":null,
        "retrieval_required":null,"truncated":false,"degraded":true,"reason":error.to_string(),
        "elapsed_ms":elapsed(started)})
}

/// Tokenize a date-stripped query into content terms for FTS5 + BM25 fallback search,
/// removing punctuation and common Chinese/English/German question framing stop words.
fn tokenize_fallback_query(stripped: &str) -> Vec<String> {
    const PHRASE_STOPS: &[&str] = &[
        "什么时候", "什么地方", "什么内容", "哪些内容", "什么事", "哪些事", "多少钱", "是多少",
        "有哪些", "是什么", "叫什么", "在哪个", "在哪里", "在哪儿", "在哪", "什么", "多少",
        "怎么", "怎样", "为何", "为什么", "几个", "几点", "几号", "哪几天", "哪个", "哪些",
        "哪里", "哪儿", "请问", "帮我", "查一下", "查下", "查查", "看看", "告诉我", "我们",
        "你们", "都聊了", "都说了", "聊了", "说了", "谈了", "讨论了", "之前", "以前", "刚才",
        "刚刚", "说过", "聊过", "提过", "写过", "记过", "查过", "聊的", "说的", "记的",
        "记录的", "写的", "问的", "查的", "查到的", "核对的", "归档的", "整理的", "导出的",
        "生成的", "配置的", "约定的", "设定的", "写入", "以及", "还有", "分别", "一共", "总共",
        "一下", "关于",
    ];
    const EN_DE_STOPS: &[&str] = &[
        "what", "where", "when", "who", "why", "how", "which", "the", "a", "an", "is", "are",
        "was", "were", "did", "do", "does", "about", "from", "with", "for", "of", "in", "on",
        "at", "to", "and", "or", "my", "me", "i", "was", "wer", "wo", "wann", "wie", "der",
        "die", "das", "und", "oder", "mit", "von", "für", "ist", "war",
    ];
    let mut text = stripped.to_lowercase();
    for phrase in PHRASE_STOPS {
        if text.contains(phrase) {
            text = text.replace(phrase, " ");
        }
    }
    let mut cleaned = String::with_capacity(text.len());
    for ch in text.chars() {
        let is_cjk = ('\u{3400}'..='\u{9fff}').contains(&ch);
        let is_particle = matches!(
            ch,
            '的' | '了' | '吗' | '呢' | '啊' | '吧' | '呀' | '哦' | '哈' | '么' | '是' | '在'
                | '有' | '和' | '与' | '及' | '把' | '被' | '给' | '让' | '向' | '从' | '到'
                | '对' | '我' | '你' | '他' | '她' | '它' | '谁' | '哪' | '几'
        );
        if is_particle {
            cleaned.push(' ');
        } else if is_cjk || ch.is_alphanumeric() {
            cleaned.push(ch);
        } else {
            cleaned.push(' ');
        }
    }
    let mut terms = Vec::new();
    let mut seen = BTreeSet::new();
    for part in cleaned.split_whitespace() {
        if part.is_empty() || part.len() > 128 {
            continue;
        }
        if part.is_ascii() && EN_DE_STOPS.contains(&part) {
            continue;
        }
        if seen.insert(part.to_owned()) {
            terms.push(part.to_owned());
            if terms.len() >= 64 {
                break;
            }
        }
    }
    terms
}
fn select_ids(value: Value, candidates: &[MemoryEntry]) -> Result<Vec<MemoryEntry>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Selection {
        ids: Vec<String>,
    }
    let selection: Selection =
        serde_json::from_value(crate::model::normalize_output("select_memory", value))?;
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
    json!({"plan":plan,"turns":[],"messages":[],"retrieval_required":false,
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
        assert!(parse_plan(json!({"date_term":[],"keywords":[],"path":"/etc"})).is_ok());
        assert!(parse_plan(json!({})).is_ok());
        assert!(parse_plan(json!({"date_term":[],"keywords":["x".repeat(129)]})).is_err());
        let plan =
            parse_plan(json!({"date_term":[],"keywords":[" %_ ","%_","' OR 1=1 --"]})).unwrap();
        assert_eq!(plan.keywords, vec!["%_", "' OR 1=1 --"]);
    }

    #[test]
    fn shared_projection_returns_all_categories_and_resolves_conflicts_by_create_time() {
        let aliases = merge_shared_category(
            "device_aliases",
            json!([
                {"id":"old","alias":"宝宝房","map":"次卧","create_time":"2026/11/01"},
                {"id":"new","alias":"宝宝房","map":"主卧","create_time":"2026/12/01"},
                {"id":"other","alias":"工作间","map":"书房","create_time":"2026/11/15"}
            ]),
        );
        assert_eq!(aliases.as_array().unwrap().len(), 2);
        assert!(aliases
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["map"] == "主卧"));

        let media = merge_shared_category(
            "media_preferences",
            json!([
                {"music_like":["民谣"],"music_dislike":[],"video_like":[],"video_dislike":[]},
                {"music_like":[],"music_dislike":["周杰伦"],"video_like":["纪录片"],"video_dislike":[]}
            ]),
        );
        assert_eq!(media["music_like"], json!(["民谣"]));
        assert_eq!(media["music_dislike"], json!(["周杰伦"]));
        assert_eq!(media["video_like"], json!(["纪录片"]));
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
                kind: crate::contract::MemoryKind::Memory,
                created_at_ms: 1,
                create_time: "1970/01/01".into(),
                validity_date: String::new(),
                updated_at_ms: 1,
                last_accessed_at_ms: 0,
                source_thread_id: "thread".into(),
                source_turn_id: "turn".into(),
                user_asserted: true,
                evidence: "测试记忆".into(),
                recall_triggers: vec![],
                usage: Default::default(),
            })
            .collect::<Vec<_>>();
        for value in [
            json!({"ids":["c0","c0"]}),
            json!({"ids":["unknown"]}),
            json!({"ids":["c0","c1","c2","c3","c4","c5"]}),
            json!({"ids":["m0"]}),
        ] {
            assert!(select_ids(value, &candidates).is_err());
        }
        assert!(select_ids(json!({"ids":["c0"],"extra":"x"}), &candidates).is_ok());
        assert!(select_ids(json!({}), &candidates).unwrap().is_empty());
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
                        lang: "zh-Hans".into(),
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

    #[test]
    fn parse_model_timeout_ms_handles_valid_missing_and_invalid_values() {
        assert_eq!(
            RecallConfig::default().timeout_ms,
            DEFAULT_PRIVATE_RECALL_MODEL_TIMEOUT_MS
        );
        assert_eq!(DEFAULT_PRIVATE_RECALL_MODEL_TIMEOUT_MS, 3000);
        assert_eq!(parse_model_timeout_ms(None), None);
        for bypass in [json!(0), json!(-1), json!(-3000)] {
            assert_eq!(parse_model_timeout_ms(Some(&bypass)), Some(0));
        }
        for invalid in [
            Value::Null,
            json!(1.5),
            json!(3000.0),
            json!("3000"),
            json!("abc"),
            json!(true),
            json!([]),
            json!({}),
            json!(MAX_PRIVATE_RECALL_MODEL_TIMEOUT_MS + 1),
        ] {
            assert_eq!(parse_model_timeout_ms(Some(&invalid)), None);
        }
        assert_eq!(parse_model_timeout_ms(Some(&json!(1))), Some(1));
        assert_eq!(parse_model_timeout_ms(Some(&json!(500))), Some(500));
        assert_eq!(parse_model_timeout_ms(Some(&json!(3000))), Some(3000));
        assert_eq!(
            parse_model_timeout_ms(Some(&json!(MAX_PRIVATE_RECALL_MODEL_TIMEOUT_MS))),
            Some(MAX_PRIVATE_RECALL_MODEL_TIMEOUT_MS)
        );
    }

    struct StubRecallModel {
        delay: Duration,
        output: Value,
        budgets: std::sync::Mutex<Vec<Duration>>,
    }

    #[async_trait::async_trait]
    impl Model for StubRecallModel {
        async fn complete(&self, _task: &str, _input: Value, budget: Duration) -> Result<Value> {
            self.budgets.lock().unwrap().push(budget);
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            Ok(self.output.clone())
        }
    }

    async fn seed_private_memories(store: &Store, scope: &Scope, entries: Vec<MemoryEntry>) {
        use crate::contract::{MaintenanceUpdate, MemorySnapshot, MessageInput, Role};
        store
            .append(
                scope.clone(),
                MessageInput {
                    message_id: "seed-u0".into(),
                    turn_id: "seed-turn".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: "用于初始化私有记忆的对话".into(),
                    lang: "zh-Hans".into(),
                    final_message: false,
                },
            )
            .await
            .unwrap();
        let job = store.claim_job_kind("memory").await.unwrap().unwrap();
        store
            .finish_job(
                job,
                MaintenanceUpdate {
                    private: Some(MemorySnapshot {
                        entries,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    fn test_memory_entry(id: &str, text: &str) -> MemoryEntry {
        let now = now_ms();
        MemoryEntry {
            id: id.into(),
            text: text.into(),
            kind: crate::contract::MemoryKind::Memory,
            created_at_ms: now,
            create_time: "2026/01/01".into(),
            validity_date: String::new(),
            updated_at_ms: now,
            last_accessed_at_ms: now,
            source_thread_id: "thread".into(),
            source_turn_id: "seed-turn".into(),
            user_asserted: true,
            evidence: text.into(),
            recall_triggers: vec![],
            usage: Default::default(),
        }
    }

    #[tokio::test]
    async fn private_memory_timeout_override_degrades_to_five_bm25_entries_and_defaults_to_3s() {
        let store = Store::open(":memory:").await.unwrap();
        let scope = Scope {
            owner_id: "usr:timeout-test".into(),
            home_id: "home-1".into(),
            thread_id: "thread-1".into(),
            agent_id: "uclaw".into(),
        };
        let mut entries = (0..6)
            .map(|i| {
                test_memory_entry(
                    &format!("coffee-{i}"),
                    &format!("用户喜欢第{i}号耶加雪菲咖啡豆"),
                )
            })
            .collect::<Vec<_>>();
        for i in 0..8 {
            entries.push(test_memory_entry(
                &format!("other-{i}"),
                &format!("家庭维修工具箱编号{i}放在储藏室"),
            ));
        }
        seed_private_memories(&store, &scope, entries).await;

        let slow_model = Arc::new(StubRecallModel {
            delay: Duration::from_millis(250),
            output: json!({"ids": ["c0"]}),
            budgets: std::sync::Mutex::new(Vec::new()),
        });
        let recall = Recall::new(store.clone(), slow_model, RecallConfig::default()).unwrap();

        let degraded = recall
            .private_memory_with_timeout(scope.clone(), "我喜欢什么咖啡豆？", Some(40))
            .await
            .unwrap();
        assert_eq!(degraded["degraded"], true);
        assert_eq!(degraded["reason"], "deadline_exceeded");
        assert_eq!(degraded["retrieval_method"], "bm25_decay_fallback");
        assert_eq!(degraded["memories"].as_array().unwrap().len(), 5);

        let succeeded = recall
            .private_memory_with_timeout(scope.clone(), "我喜欢什么咖啡豆？", Some(600))
            .await
            .unwrap();
        assert_eq!(succeeded["degraded"], false);
        assert_eq!(succeeded["retrieval_method"], "model");
        assert_eq!(succeeded["memories"].as_array().unwrap().len(), 1);

        let fast_model = Arc::new(StubRecallModel {
            delay: Duration::ZERO,
            output: json!({"ids": ["c0"]}),
            budgets: std::sync::Mutex::new(Vec::new()),
        });
        let default_recall =
            Recall::new(store, fast_model.clone(), RecallConfig::default()).unwrap();
        default_recall
            .private_memory_with_timeout(scope.clone(), "我喜欢什么咖啡豆？", None)
            .await
            .unwrap();
        let bypassed = default_recall
            .private_memory_with_timeout(scope, "我喜欢什么咖啡豆？", Some(0))
            .await
            .unwrap();
        assert_eq!(bypassed["degraded"], true);
        assert_eq!(bypassed["reason"], "model_bypassed");
        assert_eq!(bypassed["retrieval_method"], "bm25_decay_fallback");
        assert_eq!(bypassed["memories"].as_array().unwrap().len(), 5);
        let budgets = fast_model.budgets.lock().unwrap();
        assert_eq!(budgets.len(), 1);
        assert!(budgets[0] >= Duration::from_millis(2500));
        assert!(budgets[0] <= Duration::from_millis(3000));
    }

    #[tokio::test]
    async fn private_memory_candidate_limits_are_configurable_and_validated() {
        let invalid_zero = RecallConfig {
            bm25_candidates: 0,
            score_candidates: 0,
            ..RecallConfig::default()
        };
        assert!(invalid_zero.validate().is_err());

        let invalid_large = RecallConfig {
            bm25_candidates: 150,
            score_candidates: 51,
            ..RecallConfig::default()
        };
        assert!(invalid_large.validate().is_err());

        let store = Store::open(":memory:").await.unwrap();
        let scope = Scope {
            owner_id: "usr:cand-limit".into(),
            home_id: "home-1".into(),
            thread_id: "thread-1".into(),
            agent_id: "uclaw".into(),
        };
        let mut entries = (0..15)
            .map(|i| {
                test_memory_entry(
                    &format!("coffee-{i}"),
                    &format!("用户喜欢第{i}号耶加雪菲咖啡豆"),
                )
            })
            .collect::<Vec<_>>();
        for i in 0..15 {
            entries.push(test_memory_entry(
                &format!("other-{i}"),
                &format!("家庭维修工具箱编号{i}放在储藏室"),
            ));
        }
        seed_private_memories(&store, &scope, entries).await;

        let model = Arc::new(StubRecallModel {
            delay: Duration::ZERO,
            output: json!({"ids": ["c0"]}),
            budgets: std::sync::Mutex::new(Vec::new()),
        });
        let custom = RecallConfig {
            bm25_candidates: 4,
            score_candidates: 3,
            ..RecallConfig::default()
        };
        let recall = Recall::new(store.clone(), model.clone(), custom).unwrap();
        let res = recall
            .private_memory(scope.clone(), "我喜欢什么咖啡豆？")
            .await
            .unwrap();
        assert_eq!(res["model_candidate_count"], 7);

        let bm25_only = RecallConfig {
            bm25_candidates: 6,
            score_candidates: 0,
            ..RecallConfig::default()
        };
        let recall_bm25_only = Recall::new(store, model, bm25_only).unwrap();
        let res_bm25_only = recall_bm25_only
            .private_memory(scope, "我喜欢什么咖啡豆？")
            .await
            .unwrap();
        assert_eq!(res_bm25_only["model_candidate_count"], 6);
    }
}
