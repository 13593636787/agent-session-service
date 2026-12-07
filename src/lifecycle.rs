//! Model proposals are evidence-checked before a single atomic store commit.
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
fn admit_extraction_with_role(
    state: &JobSnapshot,
    output: Value,
    policy: &Policy,
    public_writer: bool,
) -> Result<MaintenanceUpdate> {
    if public_writer {
        crate::extraction::public::admit(state, output, policy, true)
    } else {
        crate::extraction::private::admit(state, output, policy, false)
    }
}
pub(crate) fn forget_private_component(entries: &mut Vec<MemoryEntry>, requested: &[String]) {
    entries.retain(|m| !requested.contains(&m.id));
}
pub use crate::memory::enforce_capacity;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct MaintenanceConfig {
    pub deadline_ms: u64,
    pub poll_ms: u64,
    pub workers: usize,
    pub dream_enabled: bool,
}
impl Default for MaintenanceConfig {
    fn default() -> Self {
        Self {
            deadline_ms: 120_000,
            poll_ms: 1000,
            workers: 2,
            dream_enabled: true,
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
    pub async fn process(&self, state: &JobSnapshot) -> Result<MaintenanceUpdate> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(self.config.deadline_ms);
        let remaining = || deadline.saturating_duration_since(tokio::time::Instant::now());
        if state.job.kind == "summary" {
            return crate::notes::summarize(self.model.as_ref(), &self.policy, state, deadline)
                .await;
        }

        if state.job.kind == "dream" {
            if !self.config.dream_enabled {
                return Ok(MaintenanceUpdate {
                    dream_cursor: Some(state.dream.end_seq),
                    ..Default::default()
                });
            }
            return crate::memory_stages::dream::maintain_with_role(
                self.model.as_ref(),
                state,
                deadline,
                self.store.is_public_agent(&state.job.scope.agent_id),
            )
            .await;
        }
        let event = state
            .turn
            .messages
            .iter()
            .find(|m| m.seq == state.job.message_seq)
            .ok_or(Error::Invalid("missing_job_message"))?;
        if event.input.role == Role::Tool
            || (event.input.role == Role::User && event.memory_extracted)
            || (event.input.role == Role::Assistant
                && state
                    .turn
                    .messages
                    .iter()
                    .filter(|m| m.input.role == Role::User)
                    .all(|m| m.memory_extracted))
        {
            return Ok(MaintenanceUpdate::default());
        }
        let users = state
            .turn
            .messages
            .iter()
            .filter(|m| m.input.role == Role::User && !m.memory_extracted)
            .collect::<Vec<_>>();
        if !users.is_empty()
            && (event.input.role == Role::User
                || state
                    .turn
                    .messages
                    .iter()
                    .filter(|m| m.input.role == Role::User)
                    .all(|m| {
                        crate::private_policy::rules()
                            .is_ok_and(|p| p.no_information(&m.input.content))
                    }))
            && users.iter().all(|m| {
                crate::private_policy::rules().is_ok_and(|p| p.no_information(&m.input.content))
            })
        {
            return Ok(MaintenanceUpdate::default());
        }
        let user_text = users
            .iter()
            .map(|m| m.input.content.as_str())
            .collect::<Vec<_>>();
        let public = self.store.is_public_agent(&state.job.scope.agent_id);
        let mut eligible_shared = Vec::new();
        if public {
            for text in &user_text {
                for category in self.policy.eligible_upserts(&[text]) {
                    if !eligible_shared.contains(&category) {
                        eligible_shared.push(category);
                    }
                }
            }
        }
        // The public contract admits only explicit user settings in six categories.
        // If deterministic admission permits no upsert and there is no asserted
        // forget request, a model cannot produce a legal mutation. Do not spend
        // retries on impossible proposals or block the partition's FIFO.
        if public
            && eligible_shared.is_empty()
            && !user_text
                .iter()
                .any(|text| self.policy.forget_is_asserted(text, &user_text))
        {
            return Ok(MaintenanceUpdate::default());
        }
        let labels = crate::extraction::private::labels(state);
        let task = if public {
            "extract_public_memory"
        } else {
            "extract_private_memory"
        };
        let input = if public {
            json!({"lang":turn_lang(&state.turn),"messages":model_turn(&state.turn)["messages"],"existing_shared":public_items(&state.shared),
                "eligible_shared_upserts":eligible_shared})
        } else {
            let mut input = crate::extraction::private::context(state);
            input["lang"] = Value::String(turn_lang(&state.turn).to_owned());
            input
        };
        let mut admitted = None;
        let mut conversation = crate::model::start_conversation(&input);
        let mut latest_rejection: Option<Value> = None;
        let mut last_error: Option<Error> = None;
        for attempt in 0..=2 {
            let mut request = input.clone();
            if attempt > 0 {
                request["latest_rejection"] = latest_rejection.clone().unwrap_or(Value::Null);
                request["correction"] = json!("上次输出未通过当前任务校验。根据 latest_rejection 和此前完整对话纠正错误，只输出本任务指定的唯一根对象及字段；缺省展示字段可以省略，但 evidence、ID、否定、数值和事实不得编造。");
                request = crate::model::with_conversation(request, &conversation);
            }
            let result = match self.model.complete(task, request, remaining()).await {
                Ok(output) => {
                    let original_output = output.clone();
                    let mut normalized = crate::model::normalize_output(task, output);
                    let result = match expand_extraction_ids(&mut normalized, &labels) {
                        Ok(()) => {
                            admit_extraction_with_role(state, normalized, &self.policy, public)
                        }
                        Err(e) => Err(e),
                    };
                    if let Err(error) = &result {
                        let detail = json!({
                            "original_error": error.to_string(),
                            "schema_error": crate::extraction::schema_error(public, &original_output),
                            "repair_hint": Some("只修改必要的结构或ID；保留已提供的事实。"),
                            "original_output": original_output.clone(),
                            "attempt": attempt,
                        });
                        latest_rejection = Some(detail.clone());
                        if !matches!(error, Error::Model | Error::Deadline | Error::Capacity) {
                            crate::model::append_correction(
                                &mut conversation,
                                &original_output,
                                &detail,
                            )?;
                        }
                    }
                    result
                }
                Err(e) => Err(e),
            };
            match result {
                Ok(update) => {
                    admitted = Some(update);
                    break;
                }
                Err(error @ (Error::Model | Error::Deadline | Error::Capacity)) => {
                    return Err(error)
                }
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
                result = tokio::time::timeout(Duration::from_millis(self.config.deadline_ms), self.process(&state)) => {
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

fn public_items(shared: &[SharedCategory]) -> Value {
    let mut items = Vec::new();
    for category in shared {
        if let Some(values) = category.value.as_array() {
            for (index, value) in values.iter().enumerate() {
                let id = value
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("c{index}"));
                let mut clean = value.clone();
                if let Some(object) = clean.as_object_mut() {
                    object.remove("id");
                    object.remove("create_time");
                }
                items.push(json!({"id":id,"category":category.category,"value":clean}));
            }
        }
    }
    Value::Array(items)
}

fn model_turn(turn: &Turn) -> Value {
    json!({"messages":turn.messages.iter().filter(|m|m.input.role!=Role::Tool).map(|m|json!({"role":m.input.role,"content":m.input.content,"lang":m.input.lang,"memory_extracted":m.memory_extracted,"created_at_ms":m.created_at_ms})).collect::<Vec<_>>(),"completed_at_ms":turn.completed_at_ms})
}
fn expand_ids(value: &mut Value, labels: &BTreeMap<String, String>) -> Result<()> {
    for id in value.as_array_mut().ok_or(Error::ModelOutput)? {
        let real = labels
            .get(id.as_str().ok_or(Error::ModelOutput)?)
            .ok_or(Error::ModelOutput)?;
        *id = Value::String(real.clone());
    }
    Ok(())
}
fn expand_extraction_ids(output: &mut Value, labels: &BTreeMap<String, String>) -> Result<()> {
    let Some(items) = output.get_mut("private") else {
        return Ok(());
    };
    for candidate in items.as_array_mut().ok_or(Error::ModelOutput)? {
        if let Some(ids) = candidate.get_mut("target_ids") {
            expand_ids(ids, labels)?;
        }
    }
    Ok(())
}

/// Semantic writes, not tier-only reshuffles or recall bookkeeping, justify a marker.
pub(crate) fn memory_content_changed(state: &JobSnapshot, update: &MaintenanceUpdate) -> bool {
    update
        .shared
        .iter()
        .any(|new| new.operation != crate::shared::Operation::Delete)
        || update
            .shared
            .iter()
            .any(|new| new.operation == crate::shared::Operation::Delete)
        || update.private.as_ref().is_some_and(|new| {
            new.entries.len() != state.private.entries.len()
                || new.entries.iter().any(|entry| {
                    state
                        .private
                        .entries
                        .iter()
                        .find(|old| old.id == entry.id)
                        .is_none_or(|old| {
                            old.text != entry.text
                                || old.evidence != entry.evidence
                                || old.recall_triggers != entry.recall_triggers
                                || old.validity_date != entry.validity_date
                        })
                })
        })
}
