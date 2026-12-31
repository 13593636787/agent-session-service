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
        crate::extraction::private::admit_detailed_with_attempt(state, output, policy, false, labels, salvage)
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
    pub max_private_memories: usize,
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
            max_private_memories: DEFAULT_MAX_PRIVATE_MEMORIES,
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
        deadline: tokio::time::Instant,
    ) -> Result<MaintenanceUpdate> {
        let remaining = || deadline.saturating_duration_since(tokio::time::Instant::now());
        let mut admitted = None;
        let mut conversation = crate::model::start_conversation(&input);
        let mut latest_rejection: Option<Value> = None;
        let mut last_error: Option<Error> = None;
        let mut rejection_codes: Vec<String> = Vec::new();
        let is_zh = turn_lang(&state.turn) == "zh-Hans";
        for attempt in 0..=2 {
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
                    let detailed = match expand_extraction_ids(&mut normalized, labels, attempt == 2) {
                        Ok(()) => admit_extraction_detailed(
                            state,
                            normalized,
                            &self.policy,
                            public,
                            labels,
                            attempt == 2,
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
        admitted.ok_or_else(|| last_error.unwrap_or(Error::ModelOutput))
    }

    pub async fn process(&self, state: &JobSnapshot) -> Result<MaintenanceUpdate> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(self.config.deadline_ms);
        if state.job.kind == "summary" {
            if !self.config.summary_enabled {
                return Ok(MaintenanceUpdate::default());
            }
            return crate::notes::summarize_with_budget(
                self.model.as_ref(),
                &self.policy,
                state,
                deadline,
                self.config.summary_max_bytes,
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
            return crate::memory_stages::dream::maintain_with_role(
                self.model.as_ref(),
                state,
                deadline,
                false,
            )
            .await;
        }
        let event = state
            .turn
            .messages
            .iter()
            .find(|m| m.seq == state.job.message_seq)
            .ok_or(Error::Invalid("missing_job_message"))?;
        if !matches!(event.input.role, Role::User | Role::Assistant) {
            return Ok(MaintenanceUpdate::default());
        }
        let subturn_anchor_seq = state
            .turn
            .messages
            .iter()
            .rev()
            .find(|m| m.input.role == Role::User && m.seq <= state.job.message_seq)
            .map_or(state.job.message_seq, |m| m.seq);
        let min_seq = subturn_anchor_seq.max(state.turn_memory_done_seq + 1);
        let next_user_seq = state
            .turn
            .messages
            .iter()
            .find(|m| {
                m.input.role == Role::User
                    && m.seq > subturn_anchor_seq.max(state.job.message_seq)
            })
            .map(|m| m.seq);
        let unprocessed_users: Vec<&Message> = state
            .turn
            .messages
            .iter()
            .filter(|m| {
                m.input.role == Role::User
                    && m.seq >= min_seq
                    && next_user_seq.is_none_or(|nu| m.seq < nu)
                    && !m.memory_extracted
            })
            .collect();
        let mut merged_public_update: Option<MaintenanceUpdate> = None;
        if !unprocessed_users.is_empty() {
            let user_text: Vec<&str> = unprocessed_users
                .iter()
                .map(|m| m.input.content.as_str())
                .collect();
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
            if !eligible_shared.is_empty() || (public_forget_asserted && has_existing_shared) {
                let user_messages = unprocessed_users
                    .iter()
                    .map(|m| json!({"role": m.input.role, "content": m.input.content}))
                    .collect::<Vec<_>>();
                let lang = crate::lang::Lang::parse(turn_lang(&state.turn))
                    .or_else(|| crate::lang::detect_text_lang(user_text[0]));
                let (existing_shared, _, _) =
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
                let mut pub_state = state.clone();
                pub_state.turn.messages = unprocessed_users.iter().map(|m| (*m).clone()).collect();
                match self
                    .run_extraction_stage(
                        &pub_state,
                        true,
                        "extract_public_memory",
                        &empty_labels,
                        public_input,
                        deadline,
                    )
                    .await
                {
                    Ok(public_update) => {
                        let has_assistant_target = state.turn.messages.iter().any(|m| {
                            m.input.role == Role::Assistant
                                && m.seq >= min_seq
                                && next_user_seq.is_none_or(|nu| m.seq < nu)
                                && !m.memory_extracted
                                && !crate::extraction::private::is_boilerplate_assistant(
                                    &m.input.content,
                                )
                        });
                        let has_remaining_private = has_assistant_target
                            || user_text
                                .iter()
                                .any(|t| self.policy.has_uncovered_private_clause(t));
                        if !public_update.shared.is_empty() {
                            if !has_remaining_private {
                                return Ok(public_update);
                            }
                            merged_public_update = Some(public_update);
                        } else if !has_remaining_private
                            && is_pure_restated_public(&user_text, &existing_shared)
                        {
                            return Ok(public_update);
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
            }
        }
        let max_ctx = self.model.max_context_tokens();
        let batches = crate::extraction::private::segment_extraction_batches(state, max_ctx);
        if batches.is_empty() {
            return Ok(merged_public_update.unwrap_or_default());
        }
        let today = chrono::Local::now().date_naive();
        let mut running_state = state.clone();
        let mut any_private_changed = false;
        let mut acc_deleted_ids = Vec::<String>::new();
        let mut acc_merged_sources = Vec::<(String, String)>::new();
        let mut last_batch_err: Option<Error> = None;
        for batch in &batches {
            let (labels, mut private_input, _, _) =
                crate::extraction::private::build_context_for_batch(
                    &running_state,
                    batch,
                    today,
                    max_ctx,
                );
            private_input["lang"] = Value::String(turn_lang(&state.turn).to_owned());
            match self
                .run_extraction_stage(
                    &running_state,
                    false,
                    "extract_private_memory",
                    &labels,
                    private_input,
                    deadline,
                )
                .await
            {
                Ok(priv_upd) => {
                    if let Some(next_priv) = priv_upd.private {
                        running_state.private = next_priv;
                        any_private_changed = true;
                        for did in priv_upd.deleted_private_ids {
                            if !acc_deleted_ids.contains(&did) {
                                acc_deleted_ids.push(did);
                            }
                        }
                        for pair in priv_upd.merged_private_sources {
                            if !acc_merged_sources.contains(&pair) {
                                acc_merged_sources.push(pair);
                            }
                        }
                    }
                }
                Err(
                    err
                    @ (Error::Model | Error::Deadline | Error::Capacity | Error::CircuitOpen),
                ) => return Err(err),
                Err(err) => {
                    last_batch_err = Some(err);
                }
            }
        }
        let private_res: Result<MaintenanceUpdate> = if any_private_changed {
            Ok(MaintenanceUpdate {
                private: Some(running_state.private),
                deleted_private_ids: acc_deleted_ids,
                merged_private_sources: acc_merged_sources,
                memory_extracted: true,
                ..Default::default()
            })
        } else if let Some(err) = last_batch_err {
            Err(err)
        } else {
            Ok(MaintenanceUpdate::default())
        };
        match (merged_public_update, private_res) {
            (Some(mut pub_upd), Ok(priv_upd)) => {
                pub_upd.private = priv_upd.private;
                pub_upd.deleted_private_ids = priv_upd.deleted_private_ids;
                pub_upd.merged_private_sources = priv_upd.merged_private_sources;
                pub_upd.memory_extracted |= priv_upd.memory_extracted;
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
            let step = tokio::select! {
                _ = cancel.cancelled() => None,
                result = tokio::time::timeout(
                    Duration::from_millis(self.config.deadline_ms.saturating_add(500)),
                    self.process(&state),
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
            let result = match outcome {
                Ok(update) => self.store.finish_job(state.clone(), update).await,
                Err(e) => Err(e),
            };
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
    salvage: bool,
) -> std::result::Result<(), crate::extraction::ValidationFailure> {
    let valid_ids = labels.keys().cloned().collect::<Vec<_>>();
    let Some(arr) = value.as_array_mut() else {
        if salvage {
            *value = Value::Array(Vec::new());
            return Ok(());
        }
        return Err(crate::extraction::ValidationFailure::new(
            Error::ModelOutput,
            "invalid_target_ids",
            format!("private[{item_idx}].target_ids"),
            "target_ids must be an array of memory ID strings",
            "Use an array of valid c0..cN IDs from memory, or [] for insert.",
            valid_ids,
        ));
    };
    if salvage {
        let had_any = !arr.is_empty();
        let mut seen_real = std::collections::BTreeSet::new();
        let mut had_dup = false;
        let mut mapped = Vec::with_capacity(arr.len());
        for item in arr.iter() {
            if let Some(raw) = item.as_str() {
                if let Some(real) = labels.get(raw) {
                    if !seen_real.insert(real.clone()) {
                        had_dup = true;
                    }
                    mapped.push(Value::String(real.clone()));
                }
            }
        }
        if had_dup || (had_any && mapped.is_empty()) {
            *arr = vec![Value::String("__invalid_salvage_target__".into())];
        } else {
            *arr = mapped;
        }
        return Ok(());
    }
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
    salvage: bool,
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
            expand_ids(ids, labels, item_idx, salvage)?;
        }
    }
    Ok(())
}

fn collect_json_strings(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            let folded = crate::text_norm::fold_for_search(s.trim());
            if folded.chars().count() >= 2 {
                out.push(folded);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_json_strings(v, out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if k != "id" && k != "category" && k != "create_time" {
                    collect_json_strings(v, out);
                }
            }
        }
        _ => {}
    }
}

fn is_pure_restated_public(user_texts: &[&str], existing_shared: &Value) -> bool {
    let mut known_vals = Vec::new();
    collect_json_strings(existing_shared, &mut known_vals);
    if known_vals.is_empty() || user_texts.is_empty() {
        return false;
    }
    user_texts.iter().all(|ut| {
        let folded_u = crate::text_norm::fold_for_search(ut);
        !folded_u.is_empty() && known_vals.iter().any(|kv| folded_u.contains(kv))
    })
}
