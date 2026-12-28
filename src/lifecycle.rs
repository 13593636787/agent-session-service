use crate::{
    contract::*,
    error::{Error, Result},
    model::Model,
    shared::Policy,
    store::Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub(crate) fn stable_id(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("m_{:x}", hash.finalize())
}
pub fn admit_extraction(
    state: &JobSnapshot,
    output: Value,
    policy: &Policy,
) -> Result<MaintenanceUpdate> {
    admit_extraction_with_role(
        state,
        output,
        policy,
        state.job.scope.agent_id == DEFAULT_PUBLIC_AGENT,
    )
}
fn admit_extraction_detailed(
    state: &JobSnapshot,
    output: Value,
    policy: &Policy,
    public_writer: bool,
    labels: &BTreeMap<String, String>,
    salvage: bool,
) -> std::result::Result<MaintenanceUpdate, crate::extraction::ValidationFailure> {
    if public_writer {
        crate::extraction::public::admit_detailed(state, output, policy, true, salvage)
    } else {
        crate::extraction::private::admit_detailed(state, output, policy, false, labels)
    }
}
fn admit_extraction_with_role(
    state: &JobSnapshot,
    output: Value,
    policy: &Policy,
    public_writer: bool,
) -> Result<MaintenanceUpdate> {
    let empty_labels = BTreeMap::new();
    admit_extraction_detailed(state, output, policy, public_writer, &empty_labels, false)
        .map_err(|f| f.error)
}
pub use crate::memory::enforce_capacity;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct MaintenanceConfig {
    pub deadline_ms: u64,
    pub poll_ms: u64,
    pub workers: usize,
    pub dream_enabled: bool,
    pub summary_enabled: bool,
    pub summary_max_bytes: usize,
}
impl Default for MaintenanceConfig {
    fn default() -> Self {
        Self {
            deadline_ms: 120_000,
            poll_ms: 1000,
            workers: 2,
            dream_enabled: true,
            summary_enabled: true,
            summary_max_bytes: WINDOW_BYTES,
        }
    }
}
pub struct Maintenance {
    pub store: Store,
    pub model: Arc<dyn Model>,
    pub policy: Arc<Policy>,
    pub config: MaintenanceConfig,
    pub wake: Arc<Notify>,
}
impl Maintenance {
    #[allow(clippy::too_many_arguments)]
    async fn run_extraction_stage(
        &self,
        state: &JobSnapshot,
        public: bool,
        task: &'static str,
        labels: &BTreeMap<String, String>,
        input: Value,
        context_total: usize,
        context_sent: usize,
        deadline: tokio::time::Instant,
    ) -> Result<MaintenanceUpdate> {
        let remaining = || deadline.saturating_duration_since(tokio::time::Instant::now());
        let lf = self.store.langfuse();
        let mut admitted = None;
        let mut conversation = crate::model::start_conversation(&input);
        let mut latest_rejection: Option<Value> = None;
        let mut last_error: Option<Error> = None;
        let mut rejection_codes: Vec<String> = Vec::new();
        let mut attempts_used = 0u32;
        let extract_start = chrono::Utc::now();
        let is_zh = turn_lang(&state.turn) == "zh-Hans";
        for attempt in 0..=2 {
            attempts_used = attempt + 1;
            let mut request = input.clone();
            if attempt > 0 {
                request["latest_rejection"] = latest_rejection.clone().unwrap_or(Value::Null);
                request["correction"] = if is_zh {
                    json!("上次输出未通过当前任务校验。请按 latest_rejection 中的 location、problem 与 how_to_fix 精确修正错误，只输出本任务指定的唯一根对象及字段；evidence、ID、否定、数值和事实不得编造。")
                } else {
                    json!("The previous output failed task validation. Fix the exact issue reported in latest_rejection (location, problem, how_to_fix). Output only the single root JSON object and fields specified for this task; never fabricate evidence, IDs, negations, numbers, or facts.")
                };
                request = crate::model::with_conversation(request, &conversation);
            }
            let result = match self.model.complete(task, request, remaining()).await {
                Ok(output) => {
                    let original_output = output.clone();
                    let mut normalized = crate::model::normalize_output(task, output);
                    let detailed = match expand_extraction_ids(&mut normalized, labels) {
                        Ok(()) => admit_extraction_detailed(
                            state,
                            normalized,
                            &self.policy,
                            public,
                            labels,
                            public && attempt == 2,
                        ),
                        Err(failure) => Err(failure),
                    };
                    if let Err(failure) = &detailed {
                        rejection_codes.push(failure.code().to_owned());
                        let detail = failure.to_diagnostic_json(
                            attempt as usize,
                            &original_output,
                            crate::extraction::schema_error(public, &original_output),
                        );
                        latest_rejection = Some(detail.clone());
                        if !matches!(
                            failure.error,
                            Error::Model | Error::Deadline | Error::Capacity | Error::CircuitOpen
                        ) {
                            crate::model::append_correction(
                                &mut conversation,
                                &original_output,
                                &detail,
                            )?;
                        }
                    }
                    detailed.map_err(|f| f.error)
                }
                Err(e) => Err(e),
            };
            match result {
                Ok(update) => {
                    admitted = Some(update);
                    break;
                }
                Err(
                    error
                    @ (Error::Model | Error::Deadline | Error::Capacity | Error::CircuitOpen),
                ) => return Err(error),
                Err(error) => {
                    tracing::warn!(
                        stage = "memory_extract",
                        job_id = state.job.id,
                        turn_id = %state.job.turn_id,
                        status = "proposal_rejected",
                        attempt,
                        code = %error
                    );
                    last_error = Some(error);
                }
            }
        }
        if crate::rsi::is_enabled() {
            match &admitted {
                Some(upd) => {
                    let ops_count = if public {
                        upd.shared.len()
                    } else {
                        let before_map: std::collections::BTreeMap<&str, (&str, &[String])> = state
                            .private
                            .entries
                            .iter()
                            .map(|m| (m.id.as_str(), (m.text.as_str(), m.recall_triggers.as_slice())))
                            .collect();
                        let mut changed_private = 0usize;
                        if let Some(ref priv_state) = upd.private {
                            for entry in &priv_state.entries {
                                let changed = before_map
                                    .get(entry.id.as_str())
                                    .is_none_or(|(t, tr)| *t != entry.text.as_str() || *tr != entry.recall_triggers.as_slice());
                                if changed {
                                    changed_private += 1;
                                    crate::rsi::signals::lint_emitted_private_triggers(
                                        &entry.text,
                                        &entry.recall_triggers,
                                    );
                                }
                            }
                        }
                        upd.deleted_private_ids.len() + changed_private
                    };
                    crate::rsi::signals::record_extract_outcome(ops_count, attempts_used > 1);
                }
                None => {
                    crate::rsi::signals::record_extract_outcome(0, true);
                }
            }
        }
        if let Some(ctx) = crate::langfuse::current_trace() {
            if ctx.sampled && lf.is_enabled() {
                let module_tag = if public {
                    "public_memory"
                } else {
                    "private_memory"
                };
                let (level, status_msg, out_summary) = match &admitted {
                    Some(upd) => (
                        if attempts_used > 1 { "WARNING" } else { "DEFAULT" },
                        if attempts_used > 1 {
                            Some(format!("recovered_after_{}_retries", attempts_used - 1))
                        } else {
                            None
                        },
                        json!({
                            "status": "admitted",
                            "shared_updates": upd.shared.len(),
                            "private_updated": upd.private.is_some(),
                            "deleted_private": upd.deleted_private_ids.len(),
                            "attempts": attempts_used,
                            "rejection_codes": rejection_codes,
                        }),
                    ),
                    None => (
                        "ERROR",
                        Some(
                            last_error
                                .as_ref()
                                .map(ToString::to_string)
                                .unwrap_or_else(|| "invalid_model_output".into()),
                        ),
                        json!({
                            "status": "rejected",
                            "attempts": attempts_used,
                            "rejection_codes": rejection_codes,
                        }),
                    ),
                };
                lf.record_span(crate::langfuse::SpanRecord {
                    id: None,
                    trace_id: ctx.trace_id.clone(),
                    parent_observation_id: ctx.parent_observation_id,
                    name: format!("extraction.{module_tag}"),
                    start_time: extract_start,
                    end_time: chrono::Utc::now(),
                    input: Some(json!({
                        "turn_id": state.job.turn_id,
                        "lang": turn_lang(&state.turn),
                        "task": task,
                        "context_total": context_total,
                        "context_sent": context_sent,
                    })),
                    output: Some(out_summary),
                    metadata: json!({
                        "module": module_tag,
                        "task": task,
                        "attempts": attempts_used,
                        "context_total": context_total,
                        "context_sent": context_sent,
                    }),
                    level,
                    status_message: status_msg,
                });
                if attempts_used > 1 {
                    lf.record_score(crate::langfuse::ScoreRecord {
                        trace_id: ctx.trace_id,
                        observation_id: None,
                        name: "retry_count".into(),
                        value: f64::from(attempts_used - 1),
                        comment: Some(format!("{task}_semantic_retries")),
                    });
                }
            }
        }
        admitted.ok_or_else(|| last_error.unwrap_or(Error::ModelOutput))
    }

    pub async fn process(&self, state: &JobSnapshot) -> Result<MaintenanceUpdate> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(self.config.deadline_ms);
        if state.job.kind == "summary" {
            if !self.config.summary_enabled {
                return Ok(MaintenanceUpdate::default());
            }
            return crate::notes::summarize_with_budget_and_langfuse(
                self.model.as_ref(),
                &self.policy,
                state,
                deadline,
                self.config.summary_max_bytes,
                self.store.langfuse(),
            )
            .await;
        }

        if state.job.kind == "dream" {
            if !self.config.dream_enabled {
                return Ok(MaintenanceUpdate {
                    dream_cursor: Some(state.dream.end_seq),
                    ..Default::default()
                });
            }
            let effective_seq = crate::memory_stages::dream::effective_page_end_seq(state);
            if effective_seq < state.dream.end_seq {
                let _ = self
                    .store
                    .update_dream_page_end_seq(state.job.id, effective_seq)
                    .await;
            }
            return crate::memory_stages::dream::maintain_with_role_and_langfuse(
                self.model.as_ref(),
                state,
                deadline,
                false,
                self.store.langfuse(),
            )
            .await;
        }
        let event = state
            .turn
            .messages
            .iter()
            .find(|m| m.seq == state.job.message_seq)
            .ok_or(Error::Invalid("missing_job_message"))?;
        if event.input.role != Role::User {
            return Ok(MaintenanceUpdate::default());
        }
        let users = [event];
        let lf = self.store.langfuse();
        let prefilter_start = chrono::Utc::now();
        let user_text = users
            .iter()
            .map(|m| m.input.content.as_str())
            .collect::<Vec<_>>();
        let (user_shared_bar, home_shared_bar) = self
            .store
            .shared_barriers(state.job.scope.clone())
            .await
            .unwrap_or((0, 0));
        let mut eligible_shared = Vec::new();
        for text in &user_text {
            for category in self.policy.eligible_upserts(&[text]) {
                let bar = if crate::contract::scope_type_for_category(category) == "home" {
                    home_shared_bar
                } else {
                    user_shared_bar
                };
                if state.job.message_seq > bar && !eligible_shared.contains(&category) {
                    eligible_shared.push(category);
                }
            }
        }
        let public_forget_allowed =
            state.job.message_seq > user_shared_bar || state.job.message_seq > home_shared_bar;
        let public_forget_asserted = public_forget_allowed
            && user_text
                .iter()
                .any(|text| self.policy.forget_is_asserted(text, &user_text));
        let has_existing_shared = state.shared.iter().any(|c| {
            c.value.as_array().is_some_and(|arr| !arr.is_empty())
                || c.value.as_object().is_some_and(|obj| !obj.is_empty())
        });
        let has_existing_for_eligible = !eligible_shared.is_empty()
            && state.shared.iter().any(|c| {
                eligible_shared.contains(&c.category.as_str())
                    && (c.value.as_array().is_some_and(|arr| !arr.is_empty())
                        || c.value.as_object().is_some_and(|obj| !obj.is_empty()))
            });
        let mut merged_public_update: Option<MaintenanceUpdate> = None;
        if !eligible_shared.is_empty() || (public_forget_asserted && has_existing_shared) {
            if let Some(ctx) = crate::langfuse::current_trace() {
                if ctx.sampled && lf.is_enabled() {
                    lf.record_span(crate::langfuse::SpanRecord {
                        id: None,
                        trace_id: ctx.trace_id,
                        parent_observation_id: ctx.parent_observation_id,
                        name: "prefilter.public".into(),
                        start_time: prefilter_start,
                        end_time: chrono::Utc::now(),
                        input: Some(json!({"content": event.input.content, "lang": event.input.lang})),
                        output: Some(json!({"decision": "pass", "eligible_shared": eligible_shared, "forget_asserted": public_forget_asserted})),
                        metadata: json!({"module": "prefilter", "filter": "prefilter.public", "decision": "pass"}),
                        level: "DEFAULT",
                        status_message: None,
                    });
                }
            }
            let user_messages = users
                .iter()
                .map(|m| json!({"role": m.input.role, "content": m.input.content}))
                .collect::<Vec<_>>();
            let lang = crate::lang::Lang::parse(turn_lang(&state.turn))
                .or_else(|| crate::lang::detect_text_lang(event.input.content.as_str()));
            let (existing_shared, total, sent) =
                crate::extraction::public::select_existing_shared_for_prompt(
                    &state.shared,
                    &eligible_shared,
                    &user_text,
                    lang,
                    public_forget_asserted,
                );
            let public_input = json!({
                "lang": turn_lang(&state.turn),
                "messages": user_messages,
                "existing_shared": existing_shared,
                "eligible_shared_upserts": eligible_shared,
            });
            let empty_labels = BTreeMap::new();
            match self
                .run_extraction_stage(
                    state,
                    true,
                    "extract_public_memory",
                    &empty_labels,
                    public_input,
                    total,
                    sent,
                    deadline,
                )
                .await
            {
                Ok(public_update) => {
                    let has_remaining_private = self
                        .policy
                        .has_uncovered_private_clause(&event.input.content);
                    if !public_update.shared.is_empty() {
                        if !has_remaining_private {
                            return Ok(public_update);
                        }
                        merged_public_update = Some(public_update);
                    } else if has_existing_for_eligible && !has_remaining_private {
                        return Ok(MaintenanceUpdate::default());
                    }
                }
                Err(err)
                    if eligible_shared.is_empty()
                        && matches!(err, Error::ModelOutput | Error::Invalid(_)) =>
                {
                    tracing::warn!(
                        stage = "memory_extract",
                        job_id = state.job.id,
                        turn_id = %state.job.turn_id,
                        status = "public_forget_fallback_to_private",
                        code = %err
                    );
                }
                Err(err) => return Err(err),
            }
        } else if let Some(ctx) = crate::langfuse::current_trace() {
            if ctx.sampled && lf.is_enabled() {
                lf.record_span(crate::langfuse::SpanRecord {
                    id: None,
                    trace_id: ctx.trace_id,
                    parent_observation_id: ctx.parent_observation_id,
                    name: "prefilter.public".into(),
                    start_time: prefilter_start,
                    end_time: chrono::Utc::now(),
                    input: Some(json!({"content": event.input.content, "lang": event.input.lang})),
                    output: Some(json!({"decision": "intercept", "eligible_shared": []})),
                    metadata: json!({"module": "prefilter", "filter": "public_prefilter", "decision": "intercept"}),
                    level: "DEFAULT",
                    status_message: Some("no_eligible_public_category".into()),
                });
            }
        }
        let private_prefilter_start = chrono::Utc::now();
        let private_noise = crate::private_policy::rules()
            .is_ok_and(|p| p.no_information(&event.input.content));
        if private_noise {
            if let Some(ctx) = crate::langfuse::current_trace() {
                if ctx.sampled && lf.is_enabled() {
                    lf.record_span(crate::langfuse::SpanRecord {
                        id: None,
                        trace_id: ctx.trace_id,
                        parent_observation_id: ctx.parent_observation_id,
                        name: "prefilter.private".into(),
                        start_time: private_prefilter_start,
                        end_time: chrono::Utc::now(),
                        input: Some(json!({"content": event.input.content, "lang": event.input.lang})),
                        output: Some(json!({"decision": "intercept", "reason": "no_information"})),
                        metadata: json!({"module": "prefilter", "filter": "private_prefilter", "decision": "intercept"}),
                        level: "DEFAULT",
                        status_message: Some("intercepted_noise".into()),
                    });
                }
            }
            return Ok(merged_public_update.unwrap_or_default());
        }
        if let Some(ctx) = crate::langfuse::current_trace() {
            if ctx.sampled && lf.is_enabled() {
                lf.record_span(crate::langfuse::SpanRecord {
                    id: None,
                    trace_id: ctx.trace_id,
                    parent_observation_id: ctx.parent_observation_id,
                    name: "prefilter.private".into(),
                    start_time: private_prefilter_start,
                    end_time: chrono::Utc::now(),
                    input: Some(json!({"content": event.input.content, "lang": event.input.lang})),
                    output: Some(json!({"decision": "pass"})),
                    metadata: json!({"module": "prefilter", "filter": "prefilter.private", "decision": "pass"}),
                    level: "DEFAULT",
                    status_message: None,
                });
            }
        }
        let today = chrono::Local::now().date_naive();
        let (labels, mut private_input, total, sent) =
            crate::extraction::private::labels_and_context_with_stats(state, today);
        private_input["lang"] = Value::String(turn_lang(&state.turn).to_owned());
        let private_res = self
            .run_extraction_stage(
                state,
                false,
                "extract_private_memory",
                &labels,
                private_input,
                total,
                sent,
                deadline,
            )
            .await;
        match (merged_public_update, private_res) {
            (Some(mut pub_upd), Ok(priv_upd)) => {
                pub_upd.private = priv_upd.private;
                pub_upd.deleted_private_ids = priv_upd.deleted_private_ids;
                pub_upd.merged_private_sources = priv_upd.merged_private_sources;
                Ok(pub_upd)
            }
            (Some(pub_upd), Err(err))
                if matches!(err, Error::ModelOutput | Error::Invalid(_)) =>
            {
                tracing::warn!(
                    stage = "memory_extract",
                    job_id = state.job.id,
                    turn_id = %state.job.turn_id,
                    status = "multi_intent_private_partial_fallback",
                    code = %err
                );
                Ok(pub_upd)
            }
            (_, res) => res,
        }
    }
    pub async fn run(self: Arc<Self>, cancel: CancellationToken, kind: &'static str) {
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let state = match self.store.claim_job_kind(kind).await {
                Ok(Some(state)) => state,
                Ok(None) => {
                    tokio::select! {_ = cancel.cancelled()=>break,_=self.wake.notified()=>{},_=tokio::time::sleep(Duration::from_millis(self.config.poll_ms))=>{}}
                    continue;
                }
                Err(error) => {
                    tracing::warn!(stage="maintenance_claim",code=%error);
                    tokio::select! {_=cancel.cancelled()=>break,_=tokio::time::sleep(Duration::from_millis(self.config.poll_ms))=>{}}
                    continue;
                }
            };
            let started = std::time::Instant::now();
            let job_start_utc = chrono::Utc::now();
            let lf = self.store.langfuse().clone();
            let link_key = crate::langfuse::TraceLinkKey {
                owner_id: state.job.scope.owner_id.clone(),
                home_id: state.job.scope.home_id.clone(),
                agent_id: state.job.scope.agent_id.clone(),
                thread_id: state.job.scope.thread_id.clone(),
                turn_id: state.job.turn_id.clone(),
                message_seq: state.job.message_seq,
            };
            let initial_module = match state.job.kind.as_str() {
                "summary" => "notes",
                "dream" => "dream",
                _ => "memory",
            };
            let linked = lf.lookup_message_trace(&link_key);
            let created_root = linked.is_none();
            let session_id = format!(
                "{}:{}:{}",
                state.job.scope.owner_id, state.job.scope.home_id, state.job.scope.thread_id
            );
            let job_span_id = crate::langfuse::new_id();
            let base_ctx = linked.unwrap_or_else(|| {
                let tid = crate::langfuse::new_id();
                let sampled = lf.should_sample(&tid);
                crate::langfuse::TraceContext {
                    trace_id: tid,
                    parent_observation_id: None,
                    session_id: Some(session_id.clone()),
                    user_id: Some(state.job.scope.owner_id.clone()),
                    tags: vec![
                        format!("module:{initial_module}"),
                        format!("agent:{}", state.job.scope.agent_id),
                        format!("job_kind:{}", state.job.kind),
                    ],
                    run_name: None,
                    sampled,
                }
            });
            let parent_for_job = base_ctx.parent_observation_id.clone();
            let child_ctx = base_ctx.with_parent(job_span_id.clone());
            let step = tokio::select! {
                _ = cancel.cancelled() => None,
                result = crate::langfuse::scope_trace(
                    child_ctx,
                    tokio::time::timeout(
                        Duration::from_millis(self.config.deadline_ms.saturating_add(500)),
                        self.process(&state),
                    ),
                ) => {
                    Some(result.unwrap_or(Err(Error::Deadline)))
                }
            };
            let Some(outcome) = step else {
                if let Err(e) = self.store.release_job(state.job).await {
                    tracing::warn!(stage="maintenance_release",code=%e);
                }
                break;
            };
            let module_name = match (state.job.kind.as_str(), &outcome) {
                ("summary", _) => "notes",
                ("dream", _) => "dream",
                (_, Ok(u)) if !u.shared.is_empty() => "public_memory",
                (_, Ok(u)) if u.private.is_some() => "private_memory",
                _ => "memory",
            };
            let result = match outcome {
                Ok(update) => self.store.finish_job(state.clone(), update).await,
                Err(e) => Err(e),
            };
            if lf.is_enabled() && base_ctx.sampled {
                let elapsed_ms = started.elapsed().as_millis() as u64;
                let (level, status_str, err_code) = match &result {
                    Ok(()) => ("DEFAULT", "ok", None),
                    Err(Error::CircuitOpen) => ("WARNING", "circuit_open_deferred", Some("model_circuit_open".to_owned())),
                    Err(e) => ("ERROR", "failed", Some(e.to_string())),
                };
                if created_root {
                    let mut tags = base_ctx.tags.clone();
                    if let Some(code) = &err_code {
                        tags.push("badcase".into());
                        tags.push(format!("badcase:{code}"));
                    }
                    lf.record_trace(crate::langfuse::TraceRecord {
                        id: base_ctx.trace_id.clone(),
                        name: format!("maintenance.{module_name}"),
                        user_id: Some(state.job.scope.owner_id.clone()),
                        session_id: base_ctx.session_id.clone().or(Some(session_id)),
                        input: Some(json!({
                            "job_id": state.job.id,
                            "kind": state.job.kind,
                            "turn_id": state.job.turn_id,
                            "message_seq": state.job.message_seq,
                            "attempt": state.job.attempts,
                        })),
                        output: Some(json!({
                            "status": status_str,
                            "error": err_code,
                            "elapsed_ms": elapsed_ms,
                        })),
                        metadata: json!({
                            "module": module_name,
                            "agent_id": state.job.scope.agent_id,
                            "thread_id": state.job.scope.thread_id,
                            "job_id": state.job.id,
                            "attempts": state.job.attempts,
                            "elapsed_ms": elapsed_ms,
                        }),
                        tags,
                    });
                }
                lf.record_span(crate::langfuse::SpanRecord {
                    id: Some(job_span_id),
                    trace_id: base_ctx.trace_id.clone(),
                    parent_observation_id: parent_for_job,
                    name: format!("maintenance.{module_name}"),
                    start_time: job_start_utc,
                    end_time: chrono::Utc::now(),
                    input: Some(json!({
                        "job_id": state.job.id,
                        "kind": state.job.kind,
                        "turn_id": state.job.turn_id,
                        "message_seq": state.job.message_seq,
                        "attempt": state.job.attempts,
                    })),
                    output: Some(json!({
                        "status": status_str,
                        "error": err_code,
                        "elapsed_ms": elapsed_ms,
                    })),
                    metadata: json!({
                        "module": module_name,
                        "agent_id": state.job.scope.agent_id,
                        "job_id": state.job.id,
                        "attempts": state.job.attempts,
                    }),
                    level,
                    status_message: err_code.clone(),
                });
                lf.record_score(crate::langfuse::ScoreRecord {
                    trace_id: base_ctx.trace_id.clone(),
                    observation_id: None,
                    name: "health_ok".into(),
                    value: if result.is_ok() { 1.0 } else { 0.0 },
                    comment: err_code.clone(),
                });
                if result.is_err() && state.job.attempts >= crate::store::MAX_ATTEMPTS {
                    let deferred = matches!(result, Err(Error::CircuitOpen))
                        || (state.job.kind == "dream"
                            && err_code
                                .as_deref()
                                .is_some_and(crate::store::is_dream_transient_infra_error));
                    if !deferred {
                        lf.record_score(crate::langfuse::ScoreRecord {
                            trace_id: base_ctx.trace_id.clone(),
                            observation_id: None,
                            name: "job_canceled".into(),
                            value: 1.0,
                            comment: err_code,
                        });
                    }
                }
            }
            match result {
                Ok(()) => {
                    tracing::info!(stage="maintenance",job_id=state.job.id,kind=%state.job.kind,status="ok",elapsed_ms=started.elapsed().as_millis() as u64)
                }
                Err(Error::CircuitOpen) => {
                    tracing::warn!(stage="maintenance",job_id=state.job.id,kind=%state.job.kind,status="circuit_open_deferred",elapsed_ms=started.elapsed().as_millis() as u64);
                    if let Err(e) = self.store.release_job(state.job).await {
                        tracing::warn!(stage="maintenance_release",code=%e);
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_millis(self.config.poll_ms.max(2000))) => {}
                    }
                }
                Err(error) => {
                    tracing::warn!(stage="maintenance",job_id=state.job.id,kind=%state.job.kind,status="failed",code=%error,elapsed_ms=started.elapsed().as_millis() as u64);
                    if let Err(e) = self.store.fail_job(state.job, &error.to_string()).await {
                        tracing::warn!(stage="maintenance_retry",code=%e);
                    }
                }
            }
        }
    }
}

fn expand_ids(
    value: &mut Value,
    labels: &BTreeMap<String, String>,
    item_idx: usize,
) -> std::result::Result<(), crate::extraction::ValidationFailure> {
    let valid_ids = labels.keys().cloned().collect::<Vec<_>>();
    let arr = value.as_array_mut().ok_or_else(|| {
        crate::extraction::ValidationFailure::new(
            Error::ModelOutput,
            "invalid_target_ids",
            format!("private[{item_idx}].target_ids"),
            "target_ids must be an array of memory ID strings",
            "Use an array of valid c0..cN IDs from memory, or [] for insert.",
            valid_ids.clone(),
        )
    })?;
    for (tid_idx, id) in arr.iter_mut().enumerate() {
        let raw = id.as_str().ok_or_else(|| {
            crate::extraction::ValidationFailure::new(
                Error::ModelOutput,
                "invalid_target_id_type",
                format!("private[{item_idx}].target_ids[{tid_idx}]"),
                "each target_id must be a string",
                "Use string IDs from valid_ids (e.g. \"c0\").",
                valid_ids.clone(),
            )
        })?;
        let real = labels.get(raw).ok_or_else(|| {
            crate::extraction::ValidationFailure::new(
                Error::ModelOutput,
                "unknown_target_id",
                format!("private[{item_idx}].target_ids[{tid_idx}]"),
                format!("target_id '{raw}' does not exist in memory"),
                if valid_ids.is_empty() {
                    "memory is currently empty; use operation='insert' with target_ids=[] for a new memory, or return {\"private\":[]}."
                } else {
                    "Replace with a valid c0..cN ID from valid_ids, or use operation='insert' with target_ids=[] for a new memory."
                },
                valid_ids.clone(),
            )
        })?;
        *id = Value::String(real.clone());
    }
    Ok(())
}
fn expand_extraction_ids(
    output: &mut Value,
    labels: &BTreeMap<String, String>,
) -> std::result::Result<(), crate::extraction::ValidationFailure> {
    let Some(items) = output.get_mut("private") else {
        return Ok(());
    };
    let valid_ids = labels.keys().cloned().collect::<Vec<_>>();
    let list = items.as_array_mut().ok_or_else(|| {
        crate::extraction::ValidationFailure::new(
            Error::ModelOutput,
            "invalid_private_array",
            "private",
            "private must be a JSON array",
            "Return {\"private\": [...]}.",
            valid_ids,
        )
    })?;
    for (item_idx, candidate) in list.iter_mut().enumerate() {
        let is_insert = candidate
            .get("operation")
            .and_then(Value::as_str)
            .is_some_and(|op| op.eq_ignore_ascii_case("insert"));
        if is_insert {
            if let Some(obj) = candidate.as_object_mut() {
                obj.insert("target_ids".into(), Value::Array(Vec::new()));
            }
            continue;
        }
        if let Some(ids) = candidate.get_mut("target_ids") {
            expand_ids(ids, labels, item_idx)?;
        }
    }
    Ok(())
}
