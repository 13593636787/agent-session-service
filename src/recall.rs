use crate::contract::{now_ms, MemoryEntry, Scope, SearchPlan, Turn};
use crate::dates::Calendar;
use crate::error::{Error, Result};
use crate::model::Model;
use crate::store::Store;
use chrono::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};

pub const DEFAULT_RECALL_TIMEOUT_MS: u64 = 3000;
pub const DEFAULT_PRIVATE_RECALL_MODEL_TIMEOUT_MS: u64 = 4000;
pub const MIN_PRIVATE_RECALL_MODEL_TIMEOUT_MS: u64 = 1;
pub const MAX_PRIVATE_RECALL_MODEL_TIMEOUT_MS: u64 = 180_000;
pub const DEFAULT_BM25_CANDIDATES: usize = crate::retrieval::DEFAULT_BM25_CANDIDATES;
pub const DEFAULT_CONTEXT_CANDIDATES: usize = crate::retrieval::DEFAULT_CONTEXT_CANDIDATES;
pub const DEFAULT_SCORE_CANDIDATES: usize = crate::retrieval::DEFAULT_SCORE_CANDIDATES;
pub const MAX_RECALL_CANDIDATES: usize = 200;
const PRIVATE_RECALL_IO_HEADROOM_MS: u64 = 500;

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
    pub private_memory_timeout_ms: u64,
    pub timezone: String,
    pub model_context_bytes: usize,
    pub bm25_candidates: usize,
    pub context_candidates: usize,
    pub score_candidates: usize,
    pub media_terms: Vec<String>,
    pub context_attributes: Vec<String>,
}
impl Default for RecallConfig {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_RECALL_TIMEOUT_MS,
            private_memory_timeout_ms: DEFAULT_PRIVATE_RECALL_MODEL_TIMEOUT_MS,
            context_attributes: [
                "预算",
                "地点",
                "时间",
                "日期",
                "负责人",
                "截止日",
                "安装位置",
                "会议",
                "budget",
                "location",
                "address",
                "time",
                "date",
                "deadline",
                "owner",
                "meeting",
                "price",
                "model",
                "filter",
                "standort",
                "adresse",
                "zeit",
                "datum",
                "frist",
                "verantwortlich",
                "termin",
                "preis",
                "modell",
                "posizione",
                "indirizzo",
                "orario",
                "data",
                "scadenza",
                "responsabile",
                "riunione",
                "prezzo",
                "modello",
                "filtro",
                "lieu",
                "heure",
                "echeance",
                "responsable",
                "reunion",
                "prix",
                "modele",
                "filtre",
                "presupuesto",
                "ubicacion",
                "direccion",
                "hora",
                "fecha",
                "plazo",
                "precio",
                "modelo",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            timezone: "local".into(),
            model_context_bytes: 8192,
            bm25_candidates: DEFAULT_BM25_CANDIDATES,
            context_candidates: DEFAULT_CONTEXT_CANDIDATES,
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
                "riproduci",
                "musica",
                "canzone",
                "canzoni",
                "altoparlante",
                "muto",
                "pausa",
                "consiglia",
                "audio",
                "joue",
                "jouer",
                "musique",
                "chanson",
                "chansons",
                "enceinte",
                "muet",
                "recommande",
                "son",
                "reproduce",
                "reproducir",
                "volumen",
                "cancion",
                "canciones",
                "pelicula",
                "peliculas",
                "altavoz",
                "silencio",
                "recomienda",
                "sonido",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        }
    }
}
impl RecallConfig {
    pub fn validate(&self) -> Result<()> {
        let primary_candidates = self.bm25_candidates.saturating_add(self.score_candidates);
        let total_candidates = primary_candidates.saturating_add(self.context_candidates);
        if !(50..=180000).contains(&self.timeout_ms)
            || !(50..=180000).contains(&self.private_memory_timeout_ms)
            || !(self.timezone.eq_ignore_ascii_case("local")
                || self.timezone.parse::<chrono_tz::Tz>().is_ok())
            || !(1024..=16384).contains(&self.model_context_bytes)
            || primary_candidates == 0
            || total_candidates > MAX_RECALL_CANDIDATES
            || self.context_attributes.is_empty()
            || self.context_attributes.len() > 128
            || self.context_attributes.iter().any(|s| {
                s.chars().count() < 2
                    || s.len() > 64
                    || s.trim() != s
                    || s.chars().any(char::is_control)
            })
            || self.media_terms.is_empty()
            || self.media_terms.len() > 256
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
    circuit: Arc<crate::model::ModelCircuitBreaker>,
    model_managed_circuit: bool,
    default_lang: crate::lang::Lang,
}
impl Recall {
    pub fn new(store: Store, model: Arc<dyn Model>, config: RecallConfig) -> Result<Self> {
        config.validate()?;
        let (circuit, model_managed_circuit) = match model.recall_circuit_breaker() {
            Some(shared) => (shared, true),
            None => (
                Arc::new(crate::model::ModelCircuitBreaker::default_recall()),
                false,
            ),
        };
        let default_lang = store.default_lang();
        Ok(Self {
            store,
            model,
            config,
            calendar: Calendar::new()?,
            circuit,
            model_managed_circuit,
            default_lang,
        })
    }

    pub fn with_default_lang(mut self, lang: crate::lang::Lang) -> Self {
        self.default_lang = lang;
        self
    }

    fn resolve_request_lang(
        &self,
        query: &str,
        explicit: Option<crate::lang::Lang>,
    ) -> crate::lang::Lang {
        crate::lang::resolve_api_lang_with_default(explicit, query, self.default_lang)
    }

    fn is_context_attribute(&self, term: &str) -> bool {
        let folded = crate::text_norm::fold_for_search(term.trim());
        !folded.is_empty()
            && self
                .config
                .context_attributes
                .iter()
                .any(|attr| crate::text_norm::fold_for_search(attr) == folded)
    }

    fn split_context_attribute(&self, keyword: &str) -> Option<(String, String)> {
        let trimmed = keyword.trim();
        let folded = crate::text_norm::fold_for_search(trimmed);
        let mut best: Option<(String, String, usize)> = None;
        for attr in &self.config.context_attributes {
            let attr_folded = crate::text_norm::fold_for_search(attr);
            if attr_folded.is_empty() || folded.len() <= attr_folded.len() {
                continue;
            }
            if crate::text_norm::contains_cjk(attr) {
                if trimmed.ends_with(attr.as_str()) {
                    let prefix = trimmed[..trimmed.len() - attr.len()].trim();
                    if prefix.chars().count() >= 2
                        && best.as_ref().is_none_or(|b| attr.len() > b.2)
                    {
                        best = Some((prefix.to_owned(), attr.clone(), attr.len()));
                    }
                }
            } else if let Some(prefix_raw) = folded.strip_suffix(attr_folded.as_str()) {
                if prefix_raw.ends_with(|c: char| !c.is_alphanumeric()) {
                    let prefix = prefix_raw
                        .trim_end_matches(|c: char| !c.is_alphanumeric())
                        .trim();
                    if prefix.chars().count() >= 2
                        && best.as_ref().is_none_or(|b| attr_folded.len() > b.2)
                    {
                        best = Some((prefix.to_owned(), attr.clone(), attr_folded.len()));
                    }
                }
            }
        }
        best.map(|(prefix, attr, _)| (prefix, attr))
    }

    pub fn with_circuit_breaker(
        mut self,
        circuit: Arc<crate::model::ModelCircuitBreaker>,
    ) -> Self {
        self.model_managed_circuit = self
            .model
            .recall_circuit_breaker()
            .is_some_and(|shared| Arc::ptr_eq(&shared, &circuit));
        self.circuit = circuit;
        self
    }

    pub async fn public_context(&self, scope: Scope) -> Result<Value> {
        scope.validate()?;
        let started = Instant::now();
        let deadline = self.deadline(started);
        let (summary, recent_turns) =
            before(deadline, self.store.public_context(scope.clone())).await?;
        let public_refs = before(deadline, self.store.active_public_refs(scope, 16))
            .await
            .unwrap_or_default();
        let summary_pending = self.store.summary_enabled()
            && recent_turns
                .iter()
                .flat_map(|turn| &turn.messages)
                .any(|message| message.seq > summary.through_seq);
        let summary_threshold = self.store.summary_max_bytes();
        Ok(json!({
            "summary_bytes":summary.text.len(),"summary":summary,
            "summary_pending":summary_pending,"summary_max_bytes":crate::notes::summary_storage_bytes(summary_threshold),
            "summary_compression_threshold_bytes":summary_threshold,
            "recent_turns":recent_turns,"public_refs":public_refs,"degraded":false,"elapsed_ms":elapsed(started)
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
        self.shared_memory_with_lang(scope, query, None).await
    }

    pub async fn shared_memory_with_lang(
        &self,
        scope: Scope,
        query: &str,
        explicit_lang: Option<crate::lang::Lang>,
    ) -> Result<Value> {
        self.shared_memory_with_tier_and_lang(
            scope,
            crate::contract::SecurityTier::Verified,
            query,
            explicit_lang,
        )
        .await
    }

    pub async fn shared_memory_with_tier_and_lang(
        &self,
        scope: Scope,
        tier: crate::contract::SecurityTier,
        query: &str,
        explicit_lang: Option<crate::lang::Lang>,
    ) -> Result<Value> {
        scope.validate()?;
        validate_query(query)?;
        let lang = self.resolve_request_lang(query, explicit_lang);
        let allow_user = tier.allows_user_memories();
        let started = Instant::now();
        let span_start = chrono::Utc::now();
        let categories = before(
            self.deadline(started),
            self.store.shared_for_tier(scope, tier),
        )
        .await?;
        let matched_media_terms = if allow_user {
            self.config
                .media_terms
                .iter()
                .filter(|term| contains_term(query, term))
                .cloned()
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let media = allow_user && !matched_media_terms.is_empty();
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
                "media_preferences" | "volume_preference" if allow_user && media => {
                    Some(category.value)
                }
                "locale_preference" | "reply_preferences" if allow_user => Some(category.value),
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
        if let Some(ctx) = crate::langfuse::current_trace() {
            if ctx.sampled && self.store.langfuse().is_enabled() {
                let category_counts = json!({
                    "device_aliases": memories.get("device_aliases").and_then(Value::as_array).map_or(0, Vec::len),
                    "clarification_defaults": memories.get("clarification_defaults").and_then(Value::as_array).map_or(0, Vec::len),
                    "volume_preference": memories.get("volume_preference").and_then(Value::as_array).map_or(0, Vec::len),
                    "locale_preference": memories.get("locale_preference").and_then(Value::as_array).map_or(0, Vec::len),
                    "reply_preferences": memories.get("reply_preferences").and_then(Value::as_array).map_or(0, Vec::len),
                });
                self.store.langfuse().record_span(crate::langfuse::SpanRecord {
                    id: None,
                    trace_id: ctx.trace_id,
                    parent_observation_id: ctx.parent_observation_id,
                    name: "recall.public_memory".into(),
                    start_time: span_start,
                    end_time: chrono::Utc::now(),
                    input: Some(json!({"query": query, "lang": lang.as_str(), "security_tier": tier.as_str()})),
                    output: Some(json!({
                        "media_matched": media,
                        "matched_media_terms": matched_media_terms,
                        "category_counts": category_counts,
                    })),
                    metadata: json!({"module": "public_recall", "lang": lang.as_str(), "media_matched": media, "security_tier": tier.as_str()}),
                    level: "DEFAULT",
                    status_message: None,
                });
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
        self.search_private_context_with_options(
            scope,
            query,
            max_turns,
            max_bytes,
            model_timeout_ms,
            None,
        )
        .await
    }

    pub async fn search_private_context_with_options(
        &self,
        scope: Scope,
        query: &str,
        max_turns: usize,
        max_bytes: usize,
        model_timeout_ms: Option<u64>,
        explicit_lang: Option<crate::lang::Lang>,
    ) -> Result<Value> {
        self.search_private_context_internal(
            scope,
            query,
            max_turns,
            max_bytes,
            model_timeout_ms,
            explicit_lang,
            None,
            None,
        )
        .await
        .map(|(value, _)| value)
    }

    #[allow(clippy::too_many_arguments)]
    async fn search_private_context_internal(
        &self,
        scope: Scope,
        query: &str,
        max_turns: usize,
        max_bytes: usize,
        model_timeout_ms: Option<u64>,
        explicit_lang: Option<crate::lang::Lang>,
        prefetched_recent: Option<&[Turn]>,
        exclude_recent_turns: Option<&[Turn]>,
    ) -> Result<(Value, usize)> {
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
            if let Some(ctx) = crate::langfuse::current_trace() {
                if ctx.sampled && self.store.langfuse().is_enabled() {
                    let now = chrono::Utc::now();
                    self.store.langfuse().record_span(crate::langfuse::SpanRecord {
                        id: None,
                        trace_id: ctx.trace_id,
                        parent_observation_id: ctx.parent_observation_id,
                        name: "prefilter.context_skip".into(),
                        start_time: now,
                        end_time: now,
                        input: Some(json!({"query": query})),
                        output: Some(json!({"decision": "intercept"})),
                        metadata: json!({"module": "prefilter", "filter": "private_context_skip", "decision": "intercept"}),
                        level: "DEFAULT",
                        status_message: Some("skipped_context_recall".into()),
                    });
                }
            }
            return Ok((
                search_not_required(
                    started,
                    SearchPlan {
                        date_term: vec![],
                        keywords: vec![],
                    },
                    max_turns,
                    max_bytes,
                ),
                0,
            ));
        }
        let request_time = now_ms();
        let local_now = chrono::Local
            .timestamp_millis_opt(request_time)
            .earliest()
            .ok_or(Error::Invalid("invalid_clock"))?;
        let today = local_now.date_naive();
        let lang = self.resolve_request_lang(query, explicit_lang);
        if bypass_model {
            let recent_turns = match prefetched_recent {
                Some(turns) => turns.to_vec(),
                None => before(io_deadline, self.store.recent(scope.clone(), false, 3))
                    .await
                    .ok()
                    .unwrap_or_default(),
            };
            return self
                .search_private_context_fallback_with_dedup(
                    scope,
                    query,
                    &recent_turns,
                    today,
                    max_turns,
                    max_bytes,
                    started,
                    io_deadline,
                    "model_bypassed",
                    lang,
                    exclude_recent_turns,
                )
                .await;
        }
        if self.circuit.is_open() {
            let fallback_deadline =
                Instant::now() + Duration::from_millis(PRIVATE_RECALL_IO_HEADROOM_MS);
            let recent_turns = match prefetched_recent {
                Some(turns) => turns.to_vec(),
                None => before(fallback_deadline, self.store.recent(scope.clone(), false, 3))
                    .await
                    .ok()
                    .unwrap_or_default(),
            };
            return self
                .search_private_context_fallback_with_dedup(
                    scope,
                    query,
                    &recent_turns,
                    today,
                    max_turns,
                    max_bytes,
                    started,
                    fallback_deadline,
                    "model_circuit_open",
                    lang,
                    exclude_recent_turns,
                )
                .await;
        }
        let recent_turns = match prefetched_recent {
            Some(turns) => turns.to_vec(),
            None => before(io_deadline, self.store.recent(scope.clone(), false, 3)).await?,
        };
        let circuit_permit = if self.model_managed_circuit {
            None
        } else {
            let Some(permit) = self.circuit.try_acquire() else {
                let fallback_deadline =
                    Instant::now() + Duration::from_millis(PRIVATE_RECALL_IO_HEADROOM_MS);
                return self
                    .search_private_context_fallback_with_dedup(
                        scope,
                        query,
                        &recent_turns,
                        today,
                        max_turns,
                        max_bytes,
                        started,
                        fallback_deadline,
                        "model_circuit_open",
                        lang,
                        exclude_recent_turns,
                    )
                    .await;
            };
            Some(permit)
        };
        let model_deadline = Instant::now() + Duration::from_millis(effective_timeout_ms);
        let plan_recent_turns = search_plan_context(&recent_turns, query, lang, 1536);
        let plan_budget = remaining(model_deadline);
        let plan_outer_deadline = if self.model_managed_circuit {
            model_deadline + Duration::from_millis(250)
        } else {
            model_deadline
        };
        let model_result = before(plan_outer_deadline, self.model.complete("search_plan", json!({
            "lang": lang.as_str(),
            "query":query,"recent_turns":plan_recent_turns,
            "timezone":local_now.offset().to_string(),"now_ms":request_time,
        }), plan_budget)).await;
        if let Some(permit) = circuit_permit {
            match &model_result {
                Ok(_) => permit.record_success(),
                Err(Error::CircuitOpen) => permit.disarm(),
                Err(Error::Deadline)
                    if effective_timeout_ms < 1000
                        && effective_timeout_ms < self.config.timeout_ms =>
                {
                    permit.disarm()
                }
                Err(Error::Deadline | Error::Model) => permit.record_infra_failure(),
                Err(_) => permit.record_non_infra_result(),
            }
        }
        let fallback_reason = |error: &Error| -> String {
            match error {
                Error::CircuitOpen => "model_circuit_open".to_owned(),
                Error::Deadline => "deadline_exceeded".to_owned(),
                Error::Model => "model_unavailable".to_owned(),
                other => other.to_string(),
            }
        };
        let mut plan = match model_result.and_then(parse_plan) {
            Ok(plan) => plan,
            Err(error) => {
                let fallback_deadline =
                    Instant::now() + Duration::from_millis(PRIVATE_RECALL_IO_HEADROOM_MS);
                let reason = fallback_reason(&error);
                return self
                    .search_private_context_fallback(
                        scope,
                        query,
                        &recent_turns,
                        today,
                        max_turns,
                        max_bytes,
                        started,
                        fallback_deadline,
                        &reason,
                        lang,
                    )
                    .await;
            }
        };
        let query_extracted = self
            .calendar
            .extract_fallback_dates_for_lang(query, today, Some(lang));
        let query_has_hist_date = !query_extracted.windows.is_empty();
        let (context_query, _, antecedent_turn_ids) = build_context_antecedent_query(
            &recent_turns,
            query,
            Some((&self.calendar, today)),
            lang,
        );
        if plan.date_term.is_empty() && plan.keywords.is_empty() {
            let cur_clean = crate::text_norm::strip_recall_followup_fillers(
                &query_extracted.stripped_query,
                Some(lang),
            );
            let cur_tok_count = if cur_clean.emptied {
                0
            } else {
                crate::text_norm::bm25_tokens(&cur_clean.cleaned_query, Some(lang))
                    .into_iter()
                    .collect::<BTreeSet<_>>()
                    .len()
            };
            let is_short_elliptical = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
                cur_tok_count > 0 && cur_tok_count <= 3
            } else {
                cur_tok_count == 1
            };
            let is_implicit_miss = !recent_turns.is_empty()
                && context_query.is_some()
                && !crate::private_policy::rules()?.noise_only(query)
                && (crate::text_norm::has_implicit_pronoun(query, Some(lang))
                    || is_short_elliptical
                    || (cur_clean.emptied && query.chars().any(|c| c == '?' || c == '？')));
            if is_implicit_miss {
                let fallback_deadline =
                    Instant::now() + Duration::from_millis(PRIVATE_RECALL_IO_HEADROOM_MS);
                return self
                    .search_private_context_fallback(
                        scope,
                        query,
                        &recent_turns,
                        today,
                        max_turns,
                        max_bytes,
                        started,
                        fallback_deadline,
                        "empty_implicit_plan",
                        lang,
                    )
                    .await;
            }
            return Ok((search_not_required(started, plan, max_turns, max_bytes), 0));
        }
        let mut dropped_date_terms = Vec::new();
        let windows = if query_has_hist_date {
            match self
                .calendar
                .resolve_for_lang(query, &plan.date_term, today, Some(lang))
            {
                Ok(windows) => windows,
                Err(error) => {
                    let fallback_deadline =
                        Instant::now() + Duration::from_millis(PRIVATE_RECALL_IO_HEADROOM_MS);
                    let reason = fallback_reason(&error);
                    return self
                        .search_private_context_fallback(
                            scope,
                            query,
                            &recent_turns,
                            today,
                            max_turns,
                            max_bytes,
                            started,
                            fallback_deadline,
                            &reason,
                            lang,
                        )
                        .await;
                }
            }
        } else {
            let mut kept_terms = Vec::new();
            let mut resolved_windows = Vec::new();
            for term in &plan.date_term {
                match self.calendar.resolve_for_lang(
                    query,
                    std::slice::from_ref(term),
                    today,
                    Some(lang),
                ) {
                    Ok(mut w) if !w.is_empty() => {
                        kept_terms.push(term.clone());
                        resolved_windows.append(&mut w);
                    }
                    _ => {
                        dropped_date_terms.push(term.clone());
                    }
                }
            }
            plan.date_term = kept_terms;
            if resolved_windows.is_empty() && plan.keywords.is_empty() {
                let fallback_deadline =
                    Instant::now() + Duration::from_millis(PRIVATE_RECALL_IO_HEADROOM_MS);
                return self
                    .search_private_context_fallback(
                        scope,
                        query,
                        &recent_turns,
                        today,
                        max_turns,
                        max_bytes,
                        started,
                        fallback_deadline,
                        "invalid_model_output",
                        lang,
                    )
                    .await;
            }
            resolved_windows
        };
        let has_date_windows = !windows.is_empty();
        let narrow_date_windows = !windows.is_empty()
            && windows
                .iter()
                .all(|w| (w.end - w.start).num_days() <= 14);
        let ranges = if windows.is_empty() {
            vec![(None, None)]
        } else {
            let converted = windows
                .into_iter()
                .map(|window| {
                    window
                        .millis_local()
                        .map(|(since, until)| (Some(since), Some(until)))
                })
                .collect::<Result<Vec<_>>>();
            match converted {
                Ok(ranges) => ranges,
                Err(error) => {
                    let fallback_deadline =
                        Instant::now() + Duration::from_millis(PRIVATE_RECALL_IO_HEADROOM_MS);
                    let reason = fallback_reason(&error);
                    return self
                        .search_private_context_fallback(
                            scope,
                            query,
                            &recent_turns,
                            today,
                            max_turns,
                            max_bytes,
                            started,
                            fallback_deadline,
                            &reason,
                            lang,
                        )
                        .await;
                }
            }
        };
        let mut keyword_groups = plan
            .keywords
            .iter()
            .map(|keyword| match self.split_context_attribute(keyword) {
                Some((prefix, attr)) => vec![prefix, attr],
                None => vec![keyword.clone()],
            })
            .collect::<Vec<_>>();
        let attributes = keyword_groups
            .iter()
            .filter(|g| g.len() == 1 && self.is_context_attribute(&g[0]))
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
                        .filter(|word| !self.is_context_attribute(word))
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
        let fts_start = chrono::Utc::now();
        let cand_limit = max_turns.saturating_mul(3).clamp(24, 64);
        let mut turns = before(
            io_deadline,
            self.store.search_turns_with_lang(
                scope.clone(),
                ranges.clone(),
                keyword_groups.clone(),
                cand_limit,
                Some(lang),
            ),
        )
        .await?;
        let mut retrieval_method = "model";
        let cur_clean_model = crate::text_norm::strip_recall_followup_fillers(
            &query_extracted.stripped_query,
            Some(lang),
        );
        let cur_tok_cnt_model = if cur_clean_model.emptied {
            0
        } else {
            crate::retrieval::tokens_for_lang(&cur_clean_model.cleaned_query, Some(lang))
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
        };
        let is_short_elliptical_model =
            if crate::text_norm::contains_cjk(&cur_clean_model.cleaned_query) {
                cur_tok_cnt_model <= 3
            } else {
                cur_tok_cnt_model <= 1
            };
        let is_implicit_model = crate::text_norm::has_implicit_pronoun(query, Some(lang))
            || cur_clean_model.emptied
            || is_short_elliptical_model;
        let only_antecedent_echo = is_implicit_model
            && !antecedent_turn_ids.is_empty()
            && !turns.is_empty()
            && turns
                .iter()
                .all(|t| antecedent_turn_ids.contains(&t.turn_id));
        if (turns.is_empty() || only_antecedent_echo) && !plan.keywords.is_empty() {
            let (entity_terms, attr_terms) =
                self.supplement_terms_from_keywords(&plan.keywords, lang);
            let search_terms = if !entity_terms.is_empty() {
                &entity_terms
            } else {
                &attr_terms
            };
            if !search_terms.is_empty() {
                let candidate_turns = before(
                    io_deadline,
                    self.store.search_turns_fallback_with_lang(
                        scope.clone(),
                        ranges.clone(),
                        search_terms.clone(),
                        cand_limit,
                        Some(lang),
                    ),
                )
                .await?;
                let filtered = filter_supplement_turns(
                    candidate_turns,
                    search_terms,
                    if !entity_terms.is_empty() {
                        &attr_terms
                    } else {
                        &[]
                    },
                    has_date_windows,
                    lang,
                );
                let has_useful_supplement = if only_antecedent_echo {
                    filtered
                        .iter()
                        .any(|t| !antecedent_turn_ids.contains(&t.turn_id))
                } else {
                    !filtered.is_empty()
                };
                if has_useful_supplement {
                    turns = filtered;
                    retrieval_method = "model_fts5_supplement";
                }
            }
        }
        let still_missing_history = turns.is_empty()
            || (is_implicit_model
                && !antecedent_turn_ids.is_empty()
                && turns
                    .iter()
                    .all(|t| antecedent_turn_ids.contains(&t.turn_id)));
        if still_missing_history && is_implicit_model && context_query.is_some() {
            let cur_terms_sup = if cur_clean_model.emptied {
                Vec::new()
            } else {
                tokenize_fallback_query(&cur_clean_model.cleaned_query, lang)
            };
            let ctx_terms_sup = context_query
                .as_deref()
                .map(|ctx| {
                    let clean = crate::text_norm::strip_recall_followup_fillers(ctx, Some(lang));
                    let source = if clean.emptied {
                        ctx
                    } else {
                        clean.cleaned_query.as_str()
                    };
                    tokenize_fallback_query(source, lang)
                })
                .unwrap_or_default();
            if !ctx_terms_sup.is_empty() {
                let (cur_cands, ctx_cands, thread_turn_count) = before(
                    io_deadline,
                    self.store.search_turns_fallback_dual_with_lang(
                        scope.clone(),
                        ranges.clone(),
                        cur_terms_sup,
                        ctx_terms_sup,
                        cand_limit,
                        max_turns.saturating_mul(2).clamp(16, 64),
                        Some(lang),
                    ),
                )
                .await?;
                let (sup_turns, _) = crate::retrieval::rank_context_turns_fallback_with_trace(
                    query,
                    &query_extracted.stripped_query,
                    context_query.as_deref(),
                    &antecedent_turn_ids,
                    cur_cands,
                    ctx_cands,
                    thread_turn_count,
                    max_turns + 1,
                    Some(lang),
                );
                if sup_turns
                    .iter()
                    .any(|t| !antecedent_turn_ids.contains(&t.turn_id))
                {
                    turns = sup_turns;
                    retrieval_method = "model_fts5_supplement";
                }
            }
        } else if !turns.is_empty() {
            let (reranked, needs_ctx_fb) = crate::retrieval::rerank_model_context_turns(
                query,
                &query_extracted.stripped_query,
                &plan.keywords,
                context_query.as_deref(),
                &antecedent_turn_ids,
                turns,
                max_turns + 1,
                Some(lang),
            );
            if needs_ctx_fb {
                let fallback_deadline =
                    Instant::now() + Duration::from_millis(PRIVATE_RECALL_IO_HEADROOM_MS);
                return self
                    .search_private_context_fallback(
                        scope,
                        query,
                        &recent_turns,
                        today,
                        max_turns,
                        max_bytes,
                        started,
                        fallback_deadline,
                        "model_pronoun_context_miss",
                        lang,
                    )
                    .await;
            }
            turns = reranked;
        }
        if turns.is_empty() && narrow_date_windows {
            let relaxed = before(
                io_deadline,
                self.store.search_turns_with_lang(
                    scope,
                    ranges,
                    Vec::new(),
                    max_turns + 1,
                    Some(lang),
                ),
            )
            .await?;
            if !relaxed.is_empty() {
                turns = relaxed;
                retrieval_method = "model_date_window_relax";
            }
        }
        if let Some(ctx) = crate::langfuse::current_trace() {
            if ctx.sampled && self.store.langfuse().is_enabled() {
                self.store.langfuse().record_span(crate::langfuse::SpanRecord {
                    id: None,
                    trace_id: ctx.trace_id,
                    parent_observation_id: ctx.parent_observation_id,
                    name: "context.fts5_search".into(),
                    start_time: fts_start,
                    end_time: chrono::Utc::now(),
                    input: Some(json!({"date_term": plan.date_term, "dropped_date_terms": dropped_date_terms, "keywords": plan.keywords, "lang": lang.as_str()})),
                    output: Some(json!({"turns_found": turns.len(), "retrieval_method": retrieval_method})),
                    metadata: json!({"module": "private_context", "narrow_date_windows": narrow_date_windows, "dropped_date_terms_count": dropped_date_terms.len(), "retrieval_method": retrieval_method}),
                    level: "DEFAULT",
                    status_message: None,
                });
            }
        }
        let (turns, dedup_dropped) = if let Some(exclude) = exclude_recent_turns {
            filter_recent_turns_preserving_relevance(turns, exclude, false)
        } else {
            (turns, 0)
        };
        let body = self.format_search_result(
            turns,
            plan,
            keyword_groups,
            max_turns,
            max_bytes,
            started,
            false,
            None,
            retrieval_method,
            None,
        )?;
        Ok((body, dedup_dropped))
    }

    fn supplement_terms_from_keywords(
        &self,
        keywords: &[String],
        lang: crate::lang::Lang,
    ) -> (Vec<String>, Vec<String>) {
        let mut entity_terms = Vec::new();
        let mut attr_terms = Vec::new();
        for kw in keywords {
            let trimmed = kw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if self.is_context_attribute(trimmed) {
                if !attr_terms.contains(&trimmed.to_owned()) {
                    attr_terms.push(trimmed.to_owned());
                }
                continue;
            }
            let base_owned;
            let base = if let Some((prefix, attr)) = self.split_context_attribute(trimmed) {
                if !attr_terms.contains(&attr) {
                    attr_terms.push(attr);
                }
                base_owned = prefix;
                base_owned.as_str()
            } else {
                trimmed
            };
            for token in tokenize_fallback_query(base, lang) {
                if self.is_context_attribute(&token) {
                    if !attr_terms.contains(&token) {
                        attr_terms.push(token);
                    }
                } else if !entity_terms.contains(&token) {
                    entity_terms.push(token);
                }
            }
        }
        (entity_terms, attr_terms)
    }

    #[allow(clippy::too_many_arguments)]
    async fn search_private_context_fallback(
        &self,
        scope: Scope,
        query: &str,
        recent_turns: &[Turn],
        today: chrono::NaiveDate,
        max_turns: usize,
        max_bytes: usize,
        started: Instant,
        deadline: Instant,
        reason: &str,
        lang: crate::lang::Lang,
    ) -> Result<(Value, usize)> {
        self.search_private_context_fallback_with_dedup(
            scope,
            query,
            recent_turns,
            today,
            max_turns,
            max_bytes,
            started,
            deadline,
            reason,
            lang,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn search_private_context_fallback_with_dedup(
        &self,
        scope: Scope,
        query: &str,
        recent_turns: &[Turn],
        today: chrono::NaiveDate,
        max_turns: usize,
        max_bytes: usize,
        started: Instant,
        deadline: Instant,
        reason: &str,
        lang: crate::lang::Lang,
        exclude_recent_turns: Option<&[Turn]>,
    ) -> Result<(Value, usize)> {
        let fb_start = chrono::Utc::now();
        let extracted = self
            .calendar
            .extract_fallback_dates_for_lang(query, today, Some(lang));
        let has_date_windows = !extracted.windows.is_empty();
        let narrow_date_windows = has_date_windows
            && extracted
                .windows
                .iter()
                .all(|w| (w.end - w.start).num_days() <= 14);
        let full_ranges = if extracted.windows.is_empty() {
            vec![(None, None)]
        } else {
            let mut converted = Vec::with_capacity(extracted.windows.len());
            for window in &extracted.windows {
                if let Ok((since, until)) = window.millis_local() {
                    converted.push((Some(since), Some(until)));
                }
            }
            if converted.is_empty() {
                vec![(None, None)]
            } else {
                converted
            }
        };
        let subday_ranges = if extracted.windows.len() == 1
            && extracted.windows[0].start == extracted.windows[0].end
        {
            narrow_day_range_by_tod(extracted.windows[0], &extracted.date_terms)
                .map(|(s, u)| vec![(Some(s), Some(u))])
        } else {
            None
        };
        let mut ranges = subday_ranges.clone().unwrap_or_else(|| full_ranges.clone());

        let cur_clean = crate::text_norm::strip_recall_followup_fillers(
            &extracted.stripped_query,
            Some(lang),
        );
        let cur_terms = if cur_clean.emptied {
            Vec::new()
        } else {
            tokenize_fallback_query(&cur_clean.cleaned_query, lang)
        };
        let (context_query, context_turns_scanned, antecedent_turn_ids) =
            build_context_antecedent_query(
                recent_turns,
                query,
                Some((&self.calendar, today)),
                lang,
            );
        let ctx_terms = context_query
            .as_deref()
            .map(|ctx| {
                let clean = crate::text_norm::strip_recall_followup_fillers(ctx, Some(lang));
                let source = if clean.emptied {
                    ctx
                } else {
                    clean.cleaned_query.as_str()
                };
                tokenize_fallback_query(source, lang)
            })
            .unwrap_or_default();

        let exclude_count = exclude_recent_turns.map_or(0, <[Turn]>::len);
        let rank_limit = max_turns
            .saturating_add(exclude_count)
            .saturating_add(1);
        let cur_limit = max_turns
            .saturating_add(exclude_count)
            .saturating_mul(3)
            .clamp(24, 100);
        let ctx_limit = max_turns
            .saturating_add(exclude_count)
            .saturating_mul(2)
            .clamp(16, 64);
        let (mut cur_turns, mut ctx_turns, mut thread_turn_count) = before(
            deadline,
            self.store.search_turns_fallback_dual_with_lang(
                scope.clone(),
                ranges.clone(),
                cur_terms.clone(),
                ctx_terms.clone(),
                cur_limit,
                ctx_limit,
                Some(lang),
            ),
        )
        .await?;
        let mut subday_used = subday_ranges.is_some();
        if subday_used && cur_turns.is_empty() && ctx_turns.is_empty() {
            subday_used = false;
            ranges = full_ranges.clone();
            let retried = before(
                deadline,
                self.store.search_turns_fallback_dual_with_lang(
                    scope.clone(),
                    ranges.clone(),
                    cur_terms.clone(),
                    ctx_terms.clone(),
                    cur_limit,
                    ctx_limit,
                    Some(lang),
                ),
            )
            .await?;
            cur_turns = retried.0;
            ctx_turns = retried.1;
            thread_turn_count = retried.2;
        }

        let (mut turns, mut fb_trace) =
            crate::retrieval::rank_context_turns_fallback_with_trace_and_headroom(
                query,
                &extracted.stripped_query,
                context_query.as_deref(),
                &antecedent_turn_ids,
                cur_turns,
                ctx_turns,
                thread_turn_count,
                rank_limit,
                exclude_count,
                Some(lang),
            );
        if subday_used && turns.is_empty() {
            ranges = full_ranges;
            let retried = before(
                deadline,
                self.store.search_turns_fallback_dual_with_lang(
                    scope.clone(),
                    ranges.clone(),
                    cur_terms.clone(),
                    ctx_terms.clone(),
                    cur_limit,
                    ctx_limit,
                    Some(lang),
                ),
            )
            .await?;
            let (full_turns, full_trace) =
                crate::retrieval::rank_context_turns_fallback_with_trace_and_headroom(
                    query,
                    &extracted.stripped_query,
                    context_query.as_deref(),
                    &antecedent_turn_ids,
                    retried.0,
                    retried.1,
                    retried.2,
                    rank_limit,
                    exclude_count,
                    Some(lang),
                );
            turns = full_turns;
            fb_trace = full_trace;
        }

        let mut narrow_date_relax_triggered = false;
        let mut final_branch = fb_trace.branch;
        if turns.is_empty() && narrow_date_windows {
            narrow_date_relax_triggered = true;
            turns = before(
                deadline,
                self.store.search_turns_with_lang(
                    scope,
                    ranges,
                    Vec::new(),
                    rank_limit,
                    Some(lang),
                ),
            )
            .await?;
            if !turns.is_empty() {
                final_branch = "narrow_date_relax";
            }
        }

        let effective_max_turns = if final_branch == "context_fallback" {
            max_turns.min(3)
        } else {
            max_turns
        };
        let effective_terms = match final_branch {
            "context_fallback" => ctx_terms.clone(),
            "current_context_intersect" => {
                let mut merged = cur_terms.clone();
                for t in &ctx_terms {
                    if !merged.contains(t) && merged.len() < 12 {
                        merged.push(t.clone());
                    }
                }
                merged
            }
            "narrow_date_relax" => Vec::new(),
            _ => cur_terms.clone(),
        };
        let plan = SearchPlan {
            date_term: extracted.date_terms,
            keywords: effective_terms.clone(),
        };
        let keyword_groups = effective_terms
            .iter()
            .map(|t| vec![t.clone()])
            .collect::<Vec<_>>();
        if let Some(ctx) = crate::langfuse::current_trace() {
            if ctx.sampled && self.store.langfuse().is_enabled() {
                let round4 = |v: f64| (v * 10_000.0).round() / 10_000.0;
                let cur_filler_hits = fb_trace.cur_filler_clean.matched_fillers.len();
                let top_candidates_json = fb_trace
                    .top_candidates
                    .iter()
                    .map(|c| {
                        json!({
                            "turn_id": c.turn_id,
                            "cur_raw": round4(c.cur_raw),
                            "cur_norm": round4(c.cur_norm),
                            "ctx_raw": round4(c.ctx_raw),
                            "ctx_norm": round4(c.ctx_norm),
                            "hybrid_score": round4(c.hybrid_score),
                            "matched_cur_terms": c.matched_cur_terms,
                            "matched_ctx_terms": c.matched_ctx_terms,
                            "kept": c.kept,
                        })
                    })
                    .collect::<Vec<_>>();
                self.store.langfuse().record_span(crate::langfuse::SpanRecord {
                    id: None,
                    trace_id: ctx.trace_id,
                    parent_observation_id: ctx.parent_observation_id,
                    name: "fallback.fts5_bm25".into(),
                    start_time: fb_start,
                    end_time: chrono::Utc::now(),
                    input: Some(json!({
                        "query": query,
                        "stripped_query": extracted.stripped_query,
                        "cleaned_query": fb_trace.cur_filler_clean.cleaned_query,
                        "context_query": context_query,
                        "lang": lang.as_str(),
                        "reason": reason,
                        "has_date_windows": has_date_windows,
                        "narrow_date_windows": narrow_date_windows,
                    })),
                    output: Some(json!({
                        "branch": final_branch,
                        "date_term": plan.date_term,
                        "keywords": plan.keywords,
                        "turns_found": turns.len(),
                        "effective_max_turns": effective_max_turns,
                        "filler_clean": {
                            "cur_matched_fillers": fb_trace.cur_filler_clean.matched_fillers,
                            "cur_filler_hits": cur_filler_hits,
                            "cur_emptied": fb_trace.cur_filler_clean.emptied,
                            "ctx_matched_fillers": fb_trace.ctx_filler_clean.matched_fillers,
                            "ctx_emptied": fb_trace.ctx_filler_clean.emptied,
                        },
                        "gating_boundary": {
                            "thread_turn_count": fb_trace.thread_turn_count,
                            "candidate_pool_size": fb_trace.candidate_pool_size,
                            "cur_channel_count": fb_trace.cur_channel_count,
                            "ctx_channel_count": fb_trace.ctx_channel_count,
                            "intersection_count": fb_trace.intersection_count,
                            "used_context_terms": matches!(final_branch, "context_fallback" | "current_context_intersect"),
                            "context_turns_scanned": context_turns_scanned,
                            "idf_max": round4(fb_trace.idf_max),
                            "norm_cur_floor": fb_trace.norm_cur_floor,
                            "norm_ctx_floor": fb_trace.norm_ctx_floor,
                            "has_pronoun": fb_trace.has_pronoun,
                            "cur_clean_token_count": fb_trace.cur_clean_token_count,
                            "max_cur_raw": round4(fb_trace.max_cur_raw),
                            "max_cur_norm": round4(fb_trace.max_cur_norm),
                            "best_cur_matched_terms": fb_trace.best_cur_matched_terms,
                            "best_cur_only_single_cjk_bigram": fb_trace.best_cur_only_single_cjk_bigram,
                            "max_ctx_raw": round4(fb_trace.max_ctx_raw),
                            "max_ctx_norm": round4(fb_trace.max_ctx_norm),
                            "best_ctx_matched_terms": fb_trace.best_ctx_matched_terms,
                            "single_bigram_override": fb_trace.single_bigram_override,
                            "pronoun_zero_intersection_override": fb_trace.pronoun_zero_intersection_override,
                            "narrow_date_relax_triggered": narrow_date_relax_triggered,
                            "relative_cutoff_ratio": fb_trace.relative_cutoff_ratio,
                            "top_hybrid_score": round4(fb_trace.top_hybrid_score),
                            "effective_cutoff_score": round4(fb_trace.effective_cutoff_score),
                            "pre_cutoff_count": fb_trace.pre_cutoff_count,
                            "post_cutoff_count": fb_trace.post_cutoff_count,
                            "dropped_by_relative_cutoff": fb_trace.dropped_by_relative_cutoff,
                            "top_candidates": top_candidates_json,
                        },
                    })),
                    metadata: json!({
                        "module": "private_context",
                        "reason": reason,
                        "branch": final_branch,
                        "used_context_terms": matches!(final_branch, "context_fallback" | "current_context_intersect"),
                        "has_pronoun": fb_trace.has_pronoun,
                        "narrow_date_windows": narrow_date_windows,
                        "cur_filler_hits": cur_filler_hits,
                        "intersection_count": fb_trace.intersection_count,
                        "single_bigram_override": fb_trace.single_bigram_override,
                        "pronoun_zero_intersection_override": fb_trace.pronoun_zero_intersection_override,
                        "narrow_date_relax_triggered": narrow_date_relax_triggered,
                    }),
                    level: if reason == "model_bypassed" { "DEFAULT" } else { "WARNING" },
                    status_message: Some(reason.to_owned()),
                });
            }
        }
        let (turns, dedup_dropped) = if let Some(exclude) = exclude_recent_turns {
            filter_recent_turns_preserving_relevance(
                turns,
                exclude,
                final_branch == "context_fallback",
            )
        } else {
            (turns, 0)
        };
        let body = self.format_search_result(
            turns,
            plan,
            keyword_groups,
            effective_max_turns,
            max_bytes,
            started,
            true,
            Some(reason),
            "fts5_bm25_fallback",
            Some(final_branch),
        )?;
        Ok((body, dedup_dropped))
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
        fallback_branch: Option<&str>,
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
            chrono::Local
                .timestamp_millis_opt(ms)
                .earliest()
                .map(|timestamp| timestamp.to_rfc3339())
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
        if let Some(branch) = fallback_branch {
            body["fallback_branch"] = json!(branch);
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
        self.private_memory_with_options(scope, query, model_timeout_ms, None)
            .await
    }

    pub async fn private_memory_with_options(
        &self,
        scope: Scope,
        query: &str,
        model_timeout_ms: Option<u64>,
        explicit_lang: Option<crate::lang::Lang>,
    ) -> Result<Value> {
        self.private_memory_internal(scope, query, model_timeout_ms, explicit_lang, None)
            .await
    }

    async fn private_memory_internal(
        &self,
        scope: Scope,
        query: &str,
        model_timeout_ms: Option<u64>,
        explicit_lang: Option<crate::lang::Lang>,
        prefetched_recent: Option<&[Turn]>,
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
            .unwrap_or(self.config.private_memory_timeout_ms);
        let io_deadline = started
            + Duration::from_millis(
                effective_timeout_ms.saturating_add(PRIVATE_RECALL_IO_HEADROOM_MS),
            );
        if crate::private_policy::rules()?.skip_recall(query) {
            if let Some(ctx) = crate::langfuse::current_trace() {
                if ctx.sampled && self.store.langfuse().is_enabled() {
                    let now = chrono::Utc::now();
                    self.store.langfuse().record_span(crate::langfuse::SpanRecord {
                        id: None,
                        trace_id: ctx.trace_id,
                        parent_observation_id: ctx.parent_observation_id,
                        name: "prefilter.recall_skip".into(),
                        start_time: now,
                        end_time: now,
                        input: Some(json!({"query": query})),
                        output: Some(json!({"decision": "intercept"})),
                        metadata: json!({"module": "prefilter", "filter": "private_recall_skip", "decision": "intercept"}),
                        level: "DEFAULT",
                        status_message: Some("skipped_private_recall".into()),
                    });
                }
            }
            return Ok(
                json!({"memories":[],"retrieval_required":false,"degraded":false,"elapsed_ms":elapsed(started)}),
            );
        }
        let resolved = self.resolve_request_lang(query, explicit_lang);
        let fast_lang = Some(resolved);
        let cand_start = chrono::Utc::now();
        let today = chrono::Local::now().date_naive();
        let today_ymd = today.format("%Y/%m/%d").to_string();
        let recent_turns = match prefetched_recent {
            Some(turns) => turns.to_vec(),
            None => before(io_deadline, self.store.recent(scope.clone(), false, 3))
                .await
                .ok()
                .unwrap_or_default(),
        };
        let (context_query, _, _) = build_context_antecedent_query(
            &recent_turns,
            query,
            Some((&self.calendar, today)),
            resolved,
        );
        let mut recall_queries: Vec<String> = vec![query.to_owned()];
        let cleaned_cur = crate::text_norm::strip_recall_followup_fillers(query, fast_lang);
        if !cleaned_cur.emptied && cleaned_cur.cleaned_query != query {
            recall_queries.push(cleaned_cur.cleaned_query);
        }
        if let Some(ref ctx_q) = context_query {
            recall_queries.push(ctx_q.clone());
            let cleaned_ctx = crate::text_norm::strip_recall_followup_fillers(ctx_q, fast_lang);
            if !cleaned_ctx.emptied && cleaned_ctx.cleaned_query != *ctx_q {
                recall_queries.push(cleaned_ctx.cleaned_query);
            }
        }
        let (snapshot, mut final_touch_epoch) = before(
            io_deadline,
            self.store.private_recall_candidates_with_touch_epoch(
                scope.clone(),
                today_ymd.clone(),
                recall_queries.clone(),
                fast_lang,
            ),
        )
        .await?;
        let valid_entries = snapshot
            .entries
            .iter()
            .filter(|entry| {
                crate::dates::validity_expired(&entry.validity_date, today)
                    .is_ok_and(|expired| !expired)
            })
            .cloned()
            .collect::<Vec<_>>();
        let corpus_size = if snapshot.partial {
            Some(snapshot.total_entries.max(valid_entries.len()))
        } else {
            None
        };
        if valid_entries.is_empty() {
            return Ok(json!({"memories":[],"revision":snapshot.revision,
                "degraded":false,"elapsed_ms":elapsed(started)}));
        }
        let direct_fallback_reason = if bypass_model {
            Some("model_bypassed")
        } else if self.circuit.is_open() {
            Some("model_circuit_open")
        } else {
            None
        };
        let mut fallback_started = chrono::Utc::now();
        let (candidates, mut memories, mut degraded, mut reason, resolved_lang, mut fallback_trace) =
            if let Some(fb_reason) = direct_fallback_reason {
                fallback_started = chrono::Utc::now();
                let (ranked, fb_trace) = crate::retrieval::rank_fallback_with_context_trace_for_lang_with_corpus(
                    query,
                    context_query.as_deref(),
                    &valid_entries,
                    now_ms(),
                    3,
                    fast_lang,
                    corpus_size,
                );
                if let Some(ctx) = crate::langfuse::current_trace() {
                    if ctx.sampled && self.store.langfuse().is_enabled() {
                        self.store.langfuse().record_span(crate::langfuse::SpanRecord {
                            id: None,
                            trace_id: ctx.trace_id,
                            parent_observation_id: ctx.parent_observation_id,
                            name: "retrieval.candidates".into(),
                            start_time: cand_start,
                            end_time: chrono::Utc::now(),
                            input: Some(json!({
                                "query": query,
                                "cleaned_query": fb_trace.cur_filler_clean.cleaned_query,
                                "lang": resolved.as_str(),
                                "has_context_query": context_query.is_some(),
                            })),
                            output: Some(json!({
                                "total_entries": snapshot.entries.len(),
                                "active_entries": valid_entries.len(),
                                "candidate_count": 0,
                                "bypassed_for_fallback": true,
                                "filler_clean": {
                                    "cur_matched_fillers": fb_trace.cur_filler_clean.matched_fillers,
                                    "cur_filler_hits": fb_trace.cur_filler_clean.matched_fillers.len(),
                                    "cur_emptied": fb_trace.cur_filler_clean.emptied,
                                    "ctx_matched_fillers": fb_trace.ctx_filler_clean.matched_fillers,
                                    "ctx_emptied": fb_trace.ctx_filler_clean.emptied,
                                },
                            })),
                            metadata: json!({
                                "module": "private_recall",
                                "lang": resolved.as_str(),
                                "bypassed_for_fallback": true,
                                "cur_filler_hits": fb_trace.cur_filler_clean.matched_fillers.len(),
                                "b_text": crate::retrieval::B_TEXT,
                                "b_triggers": crate::retrieval::B_TRIGGERS,
                            }),
                            level: "DEFAULT",
                            status_message: None,
                        });
                    }
                }
                (
                    Vec::new(),
                    ranked,
                    true,
                    Some(fb_reason.to_owned()),
                    fast_lang,
                    Some(fb_trace),
                )
            } else {
                let (candidates, cand_trace) =
                    crate::retrieval::candidates_with_context_trace_for_lang_with_corpus(
                        query,
                        context_query.as_deref(),
                        &valid_entries,
                        now_ms(),
                        self.config.bm25_candidates,
                        self.config.context_candidates,
                        self.config.score_candidates,
                        fast_lang,
                        corpus_size,
                    );
                if let Some(ctx) = crate::langfuse::current_trace() {
                    if ctx.sampled && self.store.langfuse().is_enabled() {
                        self.store.langfuse().record_span(crate::langfuse::SpanRecord {
                            id: None,
                            trace_id: ctx.trace_id,
                            parent_observation_id: ctx.parent_observation_id,
                            name: "retrieval.candidates".into(),
                            start_time: cand_start,
                            end_time: chrono::Utc::now(),
                            input: Some(json!({
                                "query": query,
                                "cleaned_query": cand_trace.cur_filler_clean.cleaned_query,
                                "lang": resolved.as_str(),
                                "has_context_query": context_query.is_some(),
                            })),
                            output: Some(json!({
                                "total_entries": snapshot.entries.len(),
                                "active_entries": valid_entries.len(),
                                "candidate_count": candidates.len(),
                                "bm25_channel_count": cand_trace.bm25_channel_count,
                                "context_channel_count": cand_trace.context_channel_count,
                                "score_channel_count": cand_trace.score_channel_count,
                                "small_bank_short_circuit": cand_trace.small_bank_short_circuit,
                                "filler_clean": {
                                    "cur_matched_fillers": cand_trace.cur_filler_clean.matched_fillers,
                                    "cur_filler_hits": cand_trace.cur_filler_clean.matched_fillers.len(),
                                    "cur_emptied": cand_trace.cur_filler_clean.emptied,
                                    "ctx_matched_fillers": cand_trace.ctx_filler_clean.matched_fillers,
                                    "ctx_emptied": cand_trace.ctx_filler_clean.emptied,
                                },
                            })),
                            metadata: json!({
                                "module": "private_recall",
                                "lang": resolved.as_str(),
                                "bm25_limit": self.config.bm25_candidates,
                                "context_limit": self.config.context_candidates,
                                "score_limit": self.config.score_candidates,
                                "small_bank_short_circuit": cand_trace.small_bank_short_circuit,
                                "cur_filler_hits": cand_trace.cur_filler_clean.matched_fillers.len(),
                                "b_text": crate::retrieval::B_TEXT,
                                "b_triggers": crate::retrieval::B_TRIGGERS,
                            }),
                            level: "DEFAULT",
                            status_message: None,
                        });
                    }
                }
                if candidates.is_empty() {
                    return Ok(json!({"memories":[],"revision":snapshot.revision,
                        "degraded":false,"elapsed_ms":elapsed(started)}));
                }
                let permit_gate = if self.model_managed_circuit {
                    Ok(None)
                } else {
                    self.circuit
                        .try_acquire()
                        .map(Some)
                        .ok_or(Error::CircuitOpen)
                };
                let selected = match permit_gate {
                    Ok(circuit_permit) => {
                        let model_deadline =
                            Instant::now() + Duration::from_millis(effective_timeout_ms);
                        let send_recent_turns = cand_trace.context_channel_count > 0
                            || cand_trace.bm25_channel_count == 0
                            || cand_trace.cur_filler_clean.emptied
                            || crate::text_norm::has_implicit_pronoun(query, fast_lang);
                        let compact_recent = if send_recent_turns {
                            search_plan_context(&recent_turns, query, resolved, 1536)
                        } else {
                            json!({"messages": [], "truncated": false})
                        };
                        let select_budget = remaining(model_deadline);
                        let select_outer_deadline = if self.model_managed_circuit {
                            model_deadline + Duration::from_millis(250)
                        } else {
                            model_deadline
                        };
                        let raw = before(select_outer_deadline,self.model.complete("select_memory",json!({
                            "lang": resolved.as_str(),
                            "current_time": {
                                "date": today.format("%Y/%m/%d").to_string(),
                            },
                            "query": query,
                            "recent_turns": compact_recent,
                            "candidates": candidates.iter().enumerate().map(|(index, m)| {
                                let preview = crate::retrieval::query_centered_preview(
                                    &m.text,
                                    query,
                                    Some(resolved),
                                    crate::contract::MEMORY_TEXT_BYTES,
                                );
                                let key_prefix = if m.memory_key.trim().is_empty() {
                                    String::new()
                                } else {
                                    format!("[{}] ", m.memory_key.trim())
                                };
                                let label = if m.create_time.trim().is_empty() {
                                    format!("{key_prefix}{preview}")
                                } else {
                                    format!("{key_prefix}[{}] {}", m.create_time.trim(), preview)
                                };
                                (format!("c{index}"), Value::String(label))
                            }).collect::<Map<_, _>>()
                        }),select_budget)).await;
                        if let Some(permit) = circuit_permit {
                            match &raw {
                                Ok(_) => permit.record_success(),
                                Err(Error::CircuitOpen) => permit.disarm(),
                                Err(Error::Deadline)
                                    if effective_timeout_ms < 1000
                                        && effective_timeout_ms
                                            < self.config.private_memory_timeout_ms =>
                                {
                                    permit.disarm()
                                }
                                Err(Error::Deadline | Error::Model) => {
                                    permit.record_infra_failure()
                                }
                                Err(_) => permit.record_non_infra_result(),
                            }
                        }
                        raw.and_then(|output| select_ids(output, &candidates))
                    }
                    Err(err) => Err(err),
                };
                match selected {
                    Ok(memories) => (candidates, memories, false, None, fast_lang, None),
                    Err(error) => {
                        fallback_started = chrono::Utc::now();
                        let (ranked, fb_trace) =
                            crate::retrieval::rank_fallback_with_context_trace_for_lang_with_corpus(
                                query,
                                context_query.as_deref(),
                                &valid_entries,
                                now_ms(),
                                3,
                                fast_lang,
                                corpus_size,
                            );
                        (
                            candidates,
                            ranked,
                            true,
                            Some(error.to_string()),
                            fast_lang,
                            Some(fb_trace),
                        )
                    }
                }
            };
        let finalize_deadline =
            Instant::now() + Duration::from_millis(PRIVATE_RECALL_IO_HEADROOM_MS);
        let mut final_revision = snapshot.revision;
        let mut disambig_pool = if degraded {
            valid_entries
        } else {
            candidates.clone()
        };
        let live_rev =
            before(finalize_deadline, self.store.private_revision(scope.clone())).await?;
        if live_rev != snapshot.revision {
            let (current, current_epoch) = before(
                finalize_deadline,
                self.store.private_recall_candidates_with_touch_epoch(
                    scope.clone(),
                    today_ymd,
                    recall_queries,
                    resolved_lang,
                ),
            )
            .await?;
            final_revision = current.revision;
            final_touch_epoch = current_epoch;
            let current_corpus = if current.partial {
                Some(current.total_entries.max(current.entries.len()))
            } else {
                None
            };
            let current_candidates = current
                .entries
                .into_iter()
                .filter(|entry| {
                    crate::dates::validity_expired(&entry.validity_date, today)
                        .is_ok_and(|expired| !expired)
                })
                .collect::<Vec<_>>();
            fallback_started = chrono::Utc::now();
            let (ranked, fb_trace) = crate::retrieval::rank_fallback_with_context_trace_for_lang_with_corpus(
                query,
                context_query.as_deref(),
                &current_candidates,
                now_ms(),
                3,
                resolved_lang,
                current_corpus,
            );
            memories = ranked;
            fallback_trace = Some(fb_trace);
            disambig_pool = current_candidates;
            degraded = true;
            reason = Some("memory_changed_during_recall".to_owned());
        }
        let before_disambig = memories.len();
        crate::retrieval::disambiguate(query, &mut memories, &disambig_pool);
        let disambiguated_dropped = before_disambig.saturating_sub(memories.len());
        let ids = memories.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        let touch_entries = memories
            .iter()
            .map(|m| (m.id.clone(), m.row_revision))
            .collect::<Vec<_>>();
        let touch_ts = now_ms();
        let reinforce_score = !degraded;
        let access_recorded = if touch_entries.is_empty() {
            true
        } else {
            self.store.queue_touch_entries_with_epoch(
                scope.clone(),
                &touch_entries,
                touch_ts,
                reinforce_score,
                Some(final_touch_epoch),
            )
        };
        if access_recorded {
            for m in &mut memories {
                m.usage.recall_count = m.usage.recall_count.saturating_add(1);
                if reinforce_score {
                    m.last_accessed_at_ms = m.last_accessed_at_ms.max(touch_ts);
                    m.usage.last_recalled_at_ms = Some(
                        m.usage
                            .last_recalled_at_ms
                            .map_or(touch_ts, |old| old.max(touch_ts)),
                    );
                    m.usage.access_count = m.usage.access_count.max(1).saturating_add(1);
                }
            }
        }
        if degraded {
            if let Some(ctx) = crate::langfuse::current_trace() {
                if ctx.sampled && self.store.langfuse().is_enabled() {
                    let r = reason.as_deref().unwrap_or("degraded");
                    let fb = fallback_trace.as_ref();
                    let round4 = |v: f64| (v * 10_000.0).round() / 10_000.0;
                    let top_candidates_json = fb
                        .map(|t| {
                            t.top_candidates
                                .iter()
                                .map(|c| {
                                    json!({
                                        "id": c.id,
                                        "cur_raw": round4(c.cur_raw),
                                        "cur_norm": round4(c.cur_norm),
                                        "ctx_raw": round4(c.ctx_raw),
                                        "ctx_norm": round4(c.ctx_norm),
                                        "hotness_u": round4(c.hotness_u),
                                        "hybrid_score": round4(c.hybrid_score),
                                        "matched_cur_terms": c.matched_cur_terms,
                                        "matched_ctx_terms": c.matched_ctx_terms,
                                        "kept": c.kept,
                                    })
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let branch = fb.map_or("empty", |t| t.branch);
                    let single_bigram_override = fb.is_some_and(|t| t.single_bigram_override);
                    let cur_filler_hits =
                        fb.map_or(0, |t| t.cur_filler_clean.matched_fillers.len());
                    self.store.langfuse().record_span(crate::langfuse::SpanRecord {
                        id: None,
                        trace_id: ctx.trace_id,
                        parent_observation_id: ctx.parent_observation_id,
                        name: "fallback.bm25_decay".into(),
                        start_time: fallback_started,
                        end_time: chrono::Utc::now(),
                        input: Some(json!({
                            "query": query,
                            "cleaned_query": fb.map_or("", |t| t.cur_filler_clean.cleaned_query.as_str()),
                            "context_query": context_query,
                            "lang": resolved.as_str(),
                            "reason": r,
                        })),
                        output: Some(json!({
                            "branch": branch,
                            "recalled_count": memories.len(),
                            "recalled_ids": ids,
                            "disambiguated_dropped": disambiguated_dropped,
                            "touch_reinforce_score": reinforce_score,
                            "filler_clean": {
                                "cur_matched_fillers": fb.map(|t| &t.cur_filler_clean.matched_fillers),
                                "cur_filler_hits": cur_filler_hits,
                                "cur_emptied": fb.is_some_and(|t| t.cur_filler_clean.emptied),
                                "ctx_matched_fillers": fb.map(|t| &t.ctx_filler_clean.matched_fillers),
                                "ctx_emptied": fb.is_some_and(|t| t.ctx_filler_clean.emptied),
                            },
                            "gating_boundary": {
                                "bank_size": fb.map_or(0, |t| t.bank_size),
                                "idf_max": round4(fb.map_or(0.0, |t| t.idf_max)),
                                "norm_cur_floor": fb.map_or(0.0, |t| t.norm_cur_floor),
                                "norm_ctx_floor": fb.map_or(0.0, |t| t.norm_ctx_floor),
                                "max_cur_raw": round4(fb.map_or(0.0, |t| t.max_cur_raw)),
                                "max_cur_norm": round4(fb.map_or(0.0, |t| t.max_cur_norm)),
                                "best_cur_matched_terms": fb.map_or(0, |t| t.best_cur_matched_terms),
                                "best_cur_only_single_cjk_bigram": fb.is_some_and(|t| t.best_cur_only_single_cjk_bigram),
                                "cur_clean_token_count": fb.map_or(0, |t| t.cur_clean_token_count),
                                "max_ctx_raw": round4(fb.map_or(0.0, |t| t.max_ctx_raw)),
                                "max_ctx_norm": round4(fb.map_or(0.0, |t| t.max_ctx_norm)),
                                "best_ctx_matched_terms": fb.map_or(0, |t| t.best_ctx_matched_terms),
                                "has_pronoun": fb.is_some_and(|t| t.has_pronoun),
                                "single_bigram_override": single_bigram_override,
                                "single_bigram_ctx_ratio": fb.map_or(0.0, |t| t.single_bigram_ctx_ratio),
                                "relative_cutoff_ratio": fb.map_or(0.0, |t| t.relative_cutoff_ratio),
                                "top_hybrid_score": round4(fb.map_or(0.0, |t| t.top_hybrid_score)),
                                "effective_cutoff_score": round4(fb.map_or(0.0, |t| t.effective_cutoff_score)),
                                "effective_limit": fb.map_or(0, |t| t.effective_limit),
                                "pre_cutoff_count": fb.map_or(0, |t| t.pre_cutoff_count),
                                "post_cutoff_count": fb.map_or(0, |t| t.post_cutoff_count),
                                "dropped_by_relative_cutoff": fb.map_or(0, |t| t.dropped_by_relative_cutoff),
                                "top_candidates": top_candidates_json,
                            },
                        })),
                        metadata: json!({
                            "module": "private_recall",
                            "reason": r,
                            "branch": branch,
                            "single_bigram_override": single_bigram_override,
                            "cur_filler_hits": cur_filler_hits,
                            "disambiguated_dropped": disambiguated_dropped,
                            "w_text": crate::retrieval::TEXT_FIELD_WEIGHT,
                            "w_triggers": crate::retrieval::TRIGGER_FIELD_WEIGHT,
                            "b_text": crate::retrieval::B_TEXT,
                            "b_triggers": crate::retrieval::B_TRIGGERS,
                        }),
                        level: if r == "model_bypassed" { "DEFAULT" } else { "WARNING" },
                        status_message: Some(r.to_owned()),
                    });
                }
            }
        }
        let mut body = json!({"memories":memories,"revision":final_revision,
            "degraded":degraded,"reason":reason,"access_recorded":access_recorded,
            "retrieval_method":if degraded {"bm25_decay_fallback"} else {"model"},
            "model_candidate_count":candidates.len(),"model_candidate_content_bytes":candidates.iter().map(|m|m.text.len()).sum::<usize>(),
            "elapsed_ms":elapsed(started)});
        if degraded {
            if let Some(fb) = fallback_trace.as_ref() {
                body["fallback_branch"] = json!(fb.branch);
            }
        }
        Ok(body)
    }

    pub async fn fused_recall_with_options(
        &self,
        scope: Scope,
        query: &str,
        recent_turn_count: usize,
        max_turns: usize,
        max_bytes: usize,
        explicit_lang: Option<crate::lang::Lang>,
    ) -> Result<Value> {
        scope.validate()?;
        validate_query(query)?;
        if recent_turn_count == 0
            || recent_turn_count > 20
            || max_turns == 0
            || max_turns > 100
            || max_bytes == 0
            || max_bytes > 65536
        {
            return Err(Error::Invalid("invalid_fused_recall_limits"));
        }
        let started = Instant::now();
        let lang = self.resolve_request_lang(query, explicit_lang);
        let mut partial_errors = Map::new();
        let recent_fetch_limit = recent_turn_count.max(3);
        let recent_turns_all = match before(
            self.deadline(started),
            self.store.recent(scope.clone(), false, recent_fetch_limit),
        )
        .await
        {
            Ok(turns) => turns,
            Err(err) => {
                partial_errors.insert("recent_turns".into(), json!(err.to_string()));
                Vec::new()
            }
        };
        let recent_turns_slice =
            &recent_turns_all[recent_turns_all.len().saturating_sub(recent_turn_count)..];
        let recent_turns_json = serde_json::to_value(recent_turns_slice)?;
        let antecedent_slice =
            &recent_turns_all[recent_turns_all.len().saturating_sub(3)..];
        let (public_res, private_mem_res, private_ctx_res, public_refs_res) = tokio::join!(
            self.shared_memory_with_lang(scope.clone(), query, Some(lang)),
            self.private_memory_internal(
                scope.clone(),
                query,
                Some(0),
                Some(lang),
                Some(antecedent_slice),
            ),
            self.search_private_context_internal(
                scope.clone(),
                query,
                max_turns,
                max_bytes,
                Some(0),
                Some(lang),
                Some(antecedent_slice),
                Some(recent_turns_slice),
            ),
            self.store.active_public_refs(scope, 16),
        );
        let public_refs = public_refs_res.unwrap_or_default();
        let public_memory = match public_res {
            Ok(v) => v,
            Err(err) => {
                let code = err.to_string();
                partial_errors.insert("public_memory".into(), json!(code));
                json!({
                    "memories": {
                        "device_aliases": [],
                        "clarification_defaults": [],
                        "media_preferences": {"music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[]},
                        "volume_preference": [],
                        "locale_preference": [],
                        "reply_preferences": [],
                    },
                    "revisions": {},
                    "media_matched": false,
                    "degraded": true,
                    "reason": code,
                    "elapsed_ms": elapsed(started),
                })
            }
        };
        let private_memory = match private_mem_res {
            Ok(v) => v,
            Err(err) => {
                let code = err.to_string();
                partial_errors.insert("private_memory".into(), json!(code));
                json!({
                    "memories": [],
                    "degraded": true,
                    "reason": code,
                    "elapsed_ms": elapsed(started),
                })
            }
        };
        let (private_context, dedup_dropped_count) = match private_ctx_res {
            Ok((v, dropped)) => (v, dropped),
            Err(err) => {
                let code = err.to_string();
                partial_errors.insert("private_context".into(), json!(code));
                (
                    json!({
                        "turns": [],
                        "messages": [],
                        "retrieval_required": true,
                        "turn_count": 0,
                        "content_bytes": 0,
                        "max_turns": max_turns,
                        "max_bytes": max_bytes,
                        "limit_reason": null,
                        "truncated": false,
                        "degraded": true,
                        "reason": code,
                        "elapsed_ms": elapsed(started),
                    }),
                    0,
                )
            }
        };
        let real_degraded = |v: &Value| {
            v.get("degraded").and_then(Value::as_bool).unwrap_or(false)
                && v.get("reason").and_then(Value::as_str) != Some("model_bypassed")
        };
        let top_degraded = !partial_errors.is_empty()
            || real_degraded(&public_memory)
            || real_degraded(&private_memory)
            || real_degraded(&private_context);
        let mut body = json!({
            "lang": lang.as_str(),
            "model_free": true,
            "model_invocations": 0,
            "dedup_dropped_count": dedup_dropped_count,
            "recent_turns": recent_turns_json,
            "public_refs": public_refs,
            "public_memory": public_memory,
            "private_memory": private_memory,
            "private_context": private_context,
            "degraded": top_degraded,
            "elapsed_ms": elapsed(started),
        });
        if !partial_errors.is_empty() {
            body["partial_errors"] = Value::Object(partial_errors);
        }
        Ok(body)
    }

    fn deadline(&self, started: Instant) -> Instant {
        started + Duration::from_millis(self.config.timeout_ms)
    }
}

fn filter_recent_turns_preserving_relevance(
    turns: Vec<Turn>,
    recent_turns: &[Turn],
    is_pure_context_fallback: bool,
) -> (Vec<Turn>, usize) {
    if recent_turns.is_empty() || turns.is_empty() {
        return (turns, 0);
    }
    let recent_ids: BTreeSet<&str> = recent_turns.iter().map(|t| t.turn_id.as_str()).collect();
    let latest_recent_id = recent_turns.last().map(|t| t.turn_id.as_str());
    let has_outside_recent = turns
        .iter()
        .any(|t| !recent_ids.contains(t.turn_id.as_str()));
    let drop_ids: BTreeSet<&str> = if has_outside_recent {
        recent_ids
    } else if turns.len() > 1 || is_pure_context_fallback {
        latest_recent_id.into_iter().collect()
    } else {
        BTreeSet::new()
    };
    if drop_ids.is_empty() {
        return (turns, 0);
    }
    let before_len = turns.len();
    let kept: Vec<Turn> = turns
        .into_iter()
        .filter(|t| !drop_ids.contains(t.turn_id.as_str()))
        .collect();
    let dropped = before_len.saturating_sub(kept.len());
    (kept, dropped)
}

fn merge_shared_category(category: &str, value: Value) -> Value {
    let mut entries = value.as_array().cloned().unwrap_or_default();
    let cmp_create_time = |left: &Value, right: &Value| {
        left.get("create_time")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(
                right
                    .get("create_time")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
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
                    .is_none_or(|old| cmp_create_time(&entry, old).is_ge())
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
                    .is_none_or(|old| cmp_create_time(&entry, old).is_ge())
                {
                    selected.insert(key, entry);
                }
            }
            Value::Array(selected.into_values().collect())
        }
        "volume_preference" => entries
            .into_iter()
            .max_by(|a, b| cmp_create_time(a, b))
            .map_or_else(|| json!([]), |entry| json!([entry])),
        "locale_preference" => entries
            .into_iter()
            .max_by(|a, b| cmp_create_time(a, b))
            .map_or_else(|| json!([]), |entry| json!([entry])),
        "media_preferences" => {
            entries.sort_by(|a, b| cmp_create_time(a, b));
            let mut result =
                json!({"music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[]});
            for entry in entries {
                for (like_key, dislike_key) in [
                    ("music_like", "music_dislike"),
                    ("video_like", "video_dislike"),
                ] {
                    for (cur_key, opp_key) in [(like_key, dislike_key), (dislike_key, like_key)] {
                        let Some(values) = entry.get(cur_key).and_then(Value::as_array) else {
                            continue;
                        };
                        for item in values {
                            let Some(text) = item.as_str() else {
                                continue;
                            };
                            let norm = text.trim().to_lowercase();
                            if norm.is_empty() {
                                continue;
                            }
                            if let Some(opp) = result.get_mut(opp_key).and_then(Value::as_array_mut)
                            {
                                opp.retain(|old| {
                                    old.as_str()
                                        .is_none_or(|s| s.trim().to_lowercase() != norm)
                                });
                            }
                            if let Some(target) =
                                result.get_mut(cur_key).and_then(Value::as_array_mut)
                            {
                                if !target.iter().any(|old| {
                                    old.as_str()
                                        .is_some_and(|s| s.trim().to_lowercase() == norm)
                                }) {
                                    target.push(Value::String(text.to_owned()));
                                }
                            }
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

fn tokenize_fallback_query(stripped: &str, lang: crate::lang::Lang) -> Vec<String> {
    crate::text_norm::fallback_query_terms(stripped, lang)
}

const ANTECEDENT_SESSION_GAP_MS: i64 = 30 * 60 * 1000;

fn narrow_day_range_by_tod(
    window: crate::dates::DateWindow,
    date_terms: &[String],
) -> Option<(i64, i64)> {
    use chrono::TimeZone;
    let combined = crate::text_norm::fold_for_search(&date_terms.join(" "));
    if combined.is_empty() {
        return None;
    }
    let has_morning = [
        "上午", "早上", "早晨", "清晨", "早间", "清早", "morning", "vormittag", "morgen",
        "matin", "mattina", "manana",
    ]
    .iter()
    .any(|k| combined.contains(k));
    let has_afternoon = [
        "下午", "午后", "afternoon", "nachmittag", "apres-midi", "apres midi", "pomeriggio",
        "tarde",
    ]
    .iter()
    .any(|k| combined.contains(k));
    let has_evening = [
        "晚上", "晚间", "夜里", "夜间", "夜晚", "傍晚", "evening", "night", "abend", "soir",
        "sera", "noche",
    ]
    .iter()
    .any(|k| combined.contains(k));
    let slot_count = usize::from(has_morning) + usize::from(has_afternoon) + usize::from(has_evening);
    if slot_count != 1 {
        return None;
    }
    let (start_dt, end_dt) = if has_morning {
        (
            window.start.and_hms_opt(0, 0, 0)?,
            window.start.and_hms_opt(12, 0, 0)?,
        )
    } else if has_afternoon {
        (
            window.start.and_hms_opt(12, 0, 0)?,
            window.start.and_hms_opt(18, 0, 0)?,
        )
    } else {
        (
            window.start.and_hms_opt(18, 0, 0)?,
            window.start.succ_opt()?.and_hms_opt(0, 0, 0)?,
        )
    };
    let since = chrono::Local
        .from_local_datetime(&start_dt)
        .earliest()?
        .timestamp_millis();
    let until = chrono::Local
        .from_local_datetime(&end_dt)
        .earliest()?
        .timestamp_millis();
    Some((since, until))
}

fn build_context_antecedent_query(
    recent_turns: &[Turn],
    current_query: &str,
    date_ctx: Option<(&crate::dates::Calendar, chrono::NaiveDate)>,
    lang: crate::lang::Lang,
) -> (Option<String>, usize, BTreeSet<String>) {
    let cur_trimmed = current_query.trim();
    let mut collected = Vec::new();
    let mut antecedent_ids = BTreeSet::new();
    let mut turns_scanned = 0usize;
    let mut last_turn_ts: Option<i64> = None;
    'outer: for turn in recent_turns.iter().rev() {
        if !collected.is_empty()
            && last_turn_ts
                .is_some_and(|prev_ts| prev_ts.saturating_sub(turn.completed_at_ms) > ANTECEDENT_SESSION_GAP_MS)
        {
            break 'outer;
        }
        last_turn_ts = Some(turn.completed_at_ms);
        turns_scanned += 1;
        antecedent_ids.insert(turn.turn_id.clone());
        for message in turn.messages.iter().rev() {
            if message.input.role != crate::contract::Role::User {
                continue;
            }
            let trimmed = message.input.content.trim();
            if trimmed.is_empty() || trimmed == cur_trimmed {
                continue;
            }
            let stripped = if let Some((cal, today)) = date_ctx {
                cal.extract_fallback_dates_for_lang(trimmed, today, Some(lang))
                    .stripped_query
            } else {
                trimmed.to_owned()
            };
            let cleaned = crate::text_norm::strip_recall_followup_fillers(&stripped, Some(lang));
            let tok_count = if cleaned.emptied {
                0
            } else {
                crate::text_norm::bm25_tokens(&cleaned.cleaned_query, Some(lang))
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
            };
            let has_pro = crate::text_norm::has_implicit_pronoun(trimmed, Some(lang));
            if !cleaned.emptied {
                let base_clean = crate::text_norm::strip_recall_followup_fillers_with_overlay(
                    &stripped,
                    Some(lang),
                    Some(&crate::rsi::TextOverlayHarness::default()),
                );
                collected.push(if base_clean.emptied {
                    stripped.clone()
                } else {
                    base_clean.cleaned_query
                });
            }
            let enough_tokens = if crate::text_norm::contains_cjk(&cleaned.cleaned_query) {
                tok_count >= 7
            } else {
                tok_count >= 2
            };
            if !cleaned.emptied && !has_pro && enough_tokens {
                break 'outer;
            }
        }
    }
    if collected.is_empty() {
        if let Some(last_turn) = recent_turns.last() {
            for message in last_turn.messages.iter().rev() {
                if message.input.role == crate::contract::Role::Assistant {
                    let snippet: String = message.input.content.trim().chars().take(240).collect();
                    let cleaned =
                        crate::text_norm::strip_recall_followup_fillers(&snippet, Some(lang));
                    if !cleaned.emptied {
                        let base_clean =
                            crate::text_norm::strip_recall_followup_fillers_with_overlay(
                                &snippet,
                                Some(lang),
                                Some(&crate::rsi::TextOverlayHarness::default()),
                            );
                        collected.push(if base_clean.emptied {
                            snippet
                        } else {
                            base_clean.cleaned_query
                        });
                        antecedent_ids.insert(last_turn.turn_id.clone());
                        break;
                    }
                }
            }
        }
    }
    if collected.is_empty() {
        return (None, turns_scanned, antecedent_ids);
    }
    collected.reverse();
    (Some(collected.join("\n")), turns_scanned, antecedent_ids)
}

fn filter_supplement_turns(
    turns: Vec<Turn>,
    terms: &[String],
    required_attrs: &[String],
    has_date_windows: bool,
    lang: crate::lang::Lang,
) -> Vec<Turn> {
    let term_tokens: Vec<(String, BTreeSet<String>)> = terms
        .iter()
        .map(|t| {
            let toks = crate::text_norm::bm25_tokens(t, Some(lang))
                .into_iter()
                .collect::<BTreeSet<_>>();
            (normalized(t), toks)
        })
        .filter(|(norm, _)| !norm.is_empty())
        .collect();
    if term_tokens.is_empty() {
        return Vec::new();
    }
    let attr_tokens: Vec<(String, BTreeSet<String>)> = required_attrs
        .iter()
        .map(|a| {
            let toks = crate::text_norm::bm25_tokens(a, Some(lang))
                .into_iter()
                .collect::<BTreeSet<_>>();
            (normalized(a), toks)
        })
        .filter(|(norm, _)| !norm.is_empty())
        .collect();
    turns
        .into_iter()
        .filter(|turn| {
            turn.messages.iter().any(|m| {
                let msg = m.input.content.as_str();
                let msg_norm = normalized(msg);
                let msg_tokens = crate::text_norm::bm25_tokens(msg, Some(lang))
                    .into_iter()
                    .collect::<BTreeSet<_>>();
                if !attr_tokens.is_empty()
                    && !attr_tokens.iter().any(|(norm_attr, at)| {
                        if at.is_empty() {
                            msg_norm.contains(norm_attr)
                        } else {
                            at.intersection(&msg_tokens).next().is_some()
                        }
                    })
                {
                    return false;
                }
                term_tokens.iter().any(|(norm_term, tt)| {
                    if tt.is_empty() {
                        return msg_norm.contains(norm_term);
                    }
                    let matched = tt.intersection(&msg_tokens).count();
                    if has_date_windows {
                        matched >= 1 && (tt.len() <= 2 || matched * 3 >= tt.len())
                    } else {
                        let required = tt.len().div_ceil(2).max(2).min(tt.len());
                        matched >= required
                    }
                })
            })
        })
        .collect()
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
    crate::text_norm::fold_for_search(text)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}
fn contains_phrase(query: &str, phrase: &str) -> bool {
    let phrase = normalized(phrase);
    !phrase.is_empty() && normalized(query).contains(&phrase)
}
fn contains_term(query: &str, term: &str) -> bool {
    crate::text_norm::matches_word_boundary(query, term)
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
#[cfg(test)]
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

fn search_plan_context(
    turns: &[Turn],
    current_query: &str,
    lang: crate::lang::Lang,
    budget: usize,
) -> Value {
    let cur_trimmed = current_query.trim();
    let mut selected_turns: Vec<&Turn> = Vec::new();
    for turn in turns.iter().rev() {
        let user_text = turn
            .messages
            .iter()
            .rev()
            .find(|m| m.input.role == crate::contract::Role::User)
            .map(|m| m.input.content.trim())
            .unwrap_or("");
        if user_text.is_empty() || user_text == cur_trimmed {
            continue;
        }
        selected_turns.push(turn);
        let cleaned = crate::text_norm::strip_recall_followup_fillers(user_text, Some(lang));
        let tok_count = if cleaned.emptied {
            0
        } else {
            crate::text_norm::bm25_tokens(&cleaned.cleaned_query, Some(lang))
                .into_iter()
                .collect::<BTreeSet<_>>()
                .len()
        };
        let has_pro = crate::text_norm::has_implicit_pronoun(user_text, Some(lang));
        if !cleaned.emptied && !has_pro && tok_count >= 5 {
            break;
        }
        if selected_turns.len() >= 3 {
            break;
        }
    }
    selected_turns.reverse();
    let mut bytes = 0usize;
    let mut messages = Vec::new();
    let mut truncated = false;
    for (idx, turn) in selected_turns.iter().enumerate() {
        for message in &turn.messages {
            if message.input.role == crate::contract::Role::Tool {
                continue;
            }
            if bytes >= budget || messages.len() >= 6 {
                truncated = true;
                break;
            }
            let per_msg_cap = if message.input.role == crate::contract::Role::Assistant {
                240
            } else {
                512
            };
            let limit = (budget - bytes).min(per_msg_cap);
            let mut end = message.input.content.len().min(limit);
            while !message.input.content.is_char_boundary(end) {
                end -= 1;
            }
            let content = &message.input.content[..end];
            bytes += content.len();
            if end < message.input.content.len() {
                truncated = true;
            }
            messages.push(json!({
                "turn_id": format!("t{idx}"),
                "role": message.input.role,
                "content": content,
            }));
        }
    }
    json!({"messages": messages, "truncated": truncated})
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
                namespace: String::new(),
                memory_key: String::new(),
                row_revision: 1,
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
        assert_eq!(RecallConfig::default().timeout_ms, DEFAULT_RECALL_TIMEOUT_MS);
        assert_eq!(DEFAULT_RECALL_TIMEOUT_MS, 3000);
        assert_eq!(
            RecallConfig::default().private_memory_timeout_ms,
            DEFAULT_PRIVATE_RECALL_MODEL_TIMEOUT_MS
        );
        assert_eq!(DEFAULT_PRIVATE_RECALL_MODEL_TIMEOUT_MS, 4000);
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
            namespace: String::new(),
            memory_key: String::new(),
            row_revision: 1,
        }
    }

    #[tokio::test]
    async fn private_memory_timeout_override_degrades_to_three_bm25_entries_and_defaults_to_4s() {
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
        assert_eq!(degraded["memories"].as_array().unwrap().len(), 3);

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
            Recall::new(store.clone(), fast_model.clone(), RecallConfig::default()).unwrap();
        default_recall
            .private_memory_with_timeout(scope.clone(), "我喜欢什么咖啡豆？", None)
            .await
            .unwrap();
        let bypassed = default_recall
            .private_memory_with_timeout(scope.clone(), "我喜欢什么咖啡豆？", Some(0))
            .await
            .unwrap();
        assert_eq!(bypassed["degraded"], true);
        assert_eq!(bypassed["reason"], "model_bypassed");
        assert_eq!(bypassed["retrieval_method"], "bm25_decay_fallback");
        assert_eq!(bypassed["memories"].as_array().unwrap().len(), 3);
        {
            let budgets = fast_model.budgets.lock().unwrap();
            assert_eq!(budgets.len(), 1);
            assert!(budgets[0] >= Duration::from_millis(3500));
            assert!(budgets[0] <= Duration::from_millis(4000));
        }

        let custom_model = Arc::new(StubRecallModel {
            delay: Duration::ZERO,
            output: json!({"ids": ["c0"]}),
            budgets: std::sync::Mutex::new(Vec::new()),
        });
        let custom_recall = Recall::new(
            store,
            custom_model.clone(),
            RecallConfig {
                private_memory_timeout_ms: 1500,
                ..RecallConfig::default()
            },
        )
        .unwrap();
        custom_recall
            .private_memory_with_timeout(scope, "我喜欢什么咖啡豆？", None)
            .await
            .unwrap();
        let custom_budgets = custom_model.budgets.lock().unwrap();
        assert_eq!(custom_budgets.len(), 1);
        assert!(custom_budgets[0] >= Duration::from_millis(1000));
        assert!(custom_budgets[0] <= Duration::from_millis(1500));

        assert!(RecallConfig {
            private_memory_timeout_ms: 49,
            ..RecallConfig::default()
        }
        .validate()
        .is_err());
        assert!(RecallConfig {
            private_memory_timeout_ms: 180_001,
            ..RecallConfig::default()
        }
        .validate()
        .is_err());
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
