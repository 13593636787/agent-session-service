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
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};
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
pub async fn admit_extraction(
    state: &JobSnapshot,
    output: Value,
    policy: &Policy,
    model: &dyn Model,
    deadline: tokio::time::Instant,
) -> Result<MaintenanceUpdate> {
    if state.job.scope.agent_id == MASTER_AGENT {
        crate::extraction::public::admit(state, output, policy)
    } else {
        crate::extraction::private::admit(state, output, policy, model, deadline).await
    }
}
pub(crate) fn forget_private_component(entries: &mut Vec<MemoryEntry>, requested: &[String]) {
    // A merged fact retains its sources, and corrections retain old facts.
    // Forgetting either side must erase the whole connected provenance graph,
    // including cold sources, so no retained derivative can leak the fact.
    let mut removed: BTreeSet<String> = requested.iter().cloned().collect();
    loop {
        let before = removed.len();
        for entry in entries.iter() {
            if let Some(successor) = &entry.superseded_by {
                if removed.contains(&entry.id) || removed.contains(successor) {
                    removed.insert(entry.id.clone());
                    removed.insert(successor.clone());
                }
            }
        }
        if before == removed.len() {
            break;
        }
    }
    entries.retain(|entry| !removed.contains(&entry.id));
}
pub use crate::tiering::enforce_capacity;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct MaintenanceConfig {
    pub deadline_ms: u64,
    pub poll_ms: u64,
    pub workers: usize,
}
impl Default for MaintenanceConfig {
    fn default() -> Self {
        Self {
            deadline_ms: 120_000,
            poll_ms: 1000,
            workers: 2,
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

        if state.dream.extraction_done {
            return self.drain_public_dialogue(state, deadline).await;
        }
        let event = state
            .turn
            .messages
            .iter()
            .find(|m| m.seq == state.job.message_seq)
            .ok_or(Error::Invalid("missing_job_message"))?;
        if event.input.role == Role::Tool
            || (event.input.role == Role::Assistant && !event.input.final_message)
            || (event.input.role == Role::User && event.memory_extracted)
            || (event.input.final_message
                && state
                    .turn
                    .messages
                    .iter()
                    .filter(|m| m.input.role == Role::User)
                    .all(|m| m.memory_extracted))
        {
            return self.drain_public_dialogue(state, deadline).await;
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
            return self.drain_public_dialogue(state, deadline).await;
        }
        let user_text = users
            .iter()
            .map(|m| m.input.content.as_str())
            .collect::<Vec<_>>();
        let public = state.job.scope.agent_id == MASTER_AGENT;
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
            return self.drain_public_dialogue(state, deadline).await;
        }
        let labels = crate::extraction::private::labels(state, &self.policy);
        let task = if public {
            "extract_public_memory"
        } else {
            "extract_private_memory"
        };
        let input = if public {
            json!({"messages":model_turn(&state.turn)["messages"],"existing_shared":state.shared,
                "eligible_shared_upserts":eligible_shared})
        } else {
            crate::extraction::private::context(state, &self.policy)
        };
        let mut admitted = None;
        let mut first_rejection: Option<Value> = None;
        for attempt in 0..2 {
            let mut request = input.clone();
            if attempt > 0 {
                request["first_rejection"] = first_rejection.clone().unwrap_or(Value::Null);
                request["correction"] = json!("上次输出未通过当前任务的固定 JSON/schema/evidence 校验。根据 first_rejection 纠正错误，只输出本任务指定的唯一根数组及完整字段，evidence 必须逐字引用当前消息。不得增加另一种记忆根字段或无证据事实。");
            }
            let result = match self.model.complete(task, request, remaining()).await {
                Ok(mut output) => {
                    let original_output = output.clone();
                    let result = match expand_extraction_ids(&mut output, &labels) {
                        Ok(()) => {
                            admit_extraction(
                                state,
                                output,
                                &self.policy,
                                self.model.as_ref(),
                                deadline,
                            )
                            .await
                        }
                        Err(e) => Err(e),
                    };
                    if let Err(error) = &result {
                        if first_rejection.is_none() {
                            first_rejection = Some(
                                json!({"original_error":error.to_string(),"schema_error":crate::extraction::schema_error(public,&original_output),"original_output":original_output}),
                            );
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
                    tracing::warn!(stage="memory_extract",status="proposal_rejected",attempt,code=%error);
                }
            }
        }
        let update = admitted.ok_or(Error::ModelOutput)?;
        self.maintain_private(state, update, deadline).await
    }
    async fn drain_public_dialogue(
        &self,
        state: &JobSnapshot,
        deadline: tokio::time::Instant,
    ) -> Result<MaintenanceUpdate> {
        if state.dream.through_seq <= state.dream.after_seq {
            return Ok(MaintenanceUpdate::default());
        }
        self.maintain_private(state, MaintenanceUpdate::default(), deadline)
            .await
    }
    async fn maintain_private(
        &self,
        state: &JobSnapshot,
        mut update: MaintenanceUpdate,
        deadline: tokio::time::Instant,
    ) -> Result<MaintenanceUpdate> {
        if state.job.scope.agent_id == MASTER_AGENT {
            return Ok(update);
        }
        // Relevance may change even when the current turn adds no durable fact.
        let mut private = update
            .private
            .take()
            .unwrap_or_else(|| state.private.clone());
        let before = private.entries.clone();
        crate::memory_stages::maintain(self.model.as_ref(), state, &mut private, deadline).await?;
        if private.entries != state.private.entries || before != private.entries {
            update.private = Some(private);
        }
        update.memory_extracted &= memory_content_changed(state, &update);
        update.dream_cursor = Some(state.dream.end_seq);
        Ok(update)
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
            let outcome = tokio::select! {_ = cancel.cancelled()=>Err(Error::Deadline),result=tokio::time::timeout(Duration::from_millis(self.config.deadline_ms),self.process(&state))=>result.unwrap_or(Err(Error::Deadline))};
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

fn model_turn(turn: &Turn) -> Value {
    json!({"messages":turn.messages.iter().filter(|m|m.input.role!=Role::Tool).map(|m|json!({"role":m.input.role,"content":m.input.content,"memory_extracted":m.memory_extracted,"created_at_ms":m.created_at_ms})).collect::<Vec<_>>(),"completed_at_ms":turn.completed_at_ms})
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
    update.shared.iter().any(|new| {
        state
            .shared
            .iter()
            .find(|old| old.category == new.category)
            .is_none_or(|old| old.value != new.value)
    }) || update.private.as_ref().is_some_and(|new| {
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
                            || old.superseded_by != entry.superseded_by
                    })
            })
    })
}
