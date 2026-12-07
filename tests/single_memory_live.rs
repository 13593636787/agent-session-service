//! Explicit opt-in NAS evaluation. No external calls in the default test suite.
use agent_session_service::{
    contract::*,
    lifecycle::{Maintenance, MaintenanceConfig},
    model::{Model, ModelConfig, QwenModel},
    recall::{Recall, RecallConfig},
    shared::Policy,
    store::Store,
};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
struct RecordedModel {
    inner: QwenModel,
    calls: Mutex<Vec<Value>>,
}
#[async_trait::async_trait]
impl Model for RecordedModel {
    async fn complete(
        &self,
        task: &str,
        input: Value,
        budget: Duration,
    ) -> agent_session_service::error::Result<Value> {
        let result = self.inner.complete(task, input.clone(), budget).await;
        self.calls.lock().unwrap().push(json!({"task":task,"input":input,"output":result.as_ref().ok(),"error":result.as_ref().err().map(ToString::to_string)}));
        result
    }
}
fn item(id: &str, text: &str) -> MemoryEntry {
    let now = now_ms();
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        kind: MemoryKind::Memory,
        created_at_ms: now,
        create_time: "1970/01/01".into(),
        validity_date: String::new(),
        updated_at_ms: now,
        last_accessed_at_ms: now,
        source_thread_id: "seed".into(),
        source_turn_id: "seed".into(),
        user_asserted: true,
        evidence: text.into(),
        recall_triggers: vec![],
        usage: Default::default(),
    }
}
fn scope(id: &str) -> Scope {
    Scope {
        owner_id: id.into(),
        home_id: "synthetic-home".into(),
        thread_id: "thread".into(),
        agent_id: "planner".into(),
    }
}
async fn msg_with_lang(store: &Store, s: &Scope, turn: &str, role: Role, text: &str, lang: &str) {
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: format!("{turn}-{role:?}"),
                turn_id: turn.into(),
                ordinal: if role == Role::User { 0 } else { 1 },
                lang: lang.into(),
                final_message: role == Role::Assistant,
                role,
                content: text.into(),
            },
        )
        .await
        .unwrap();
}
async fn msg(store: &Store, s: &Scope, turn: &str, role: Role, text: &str) {
    msg_with_lang(store, s, turn, role, text, "zh-Hans").await;
}
async fn seed(store: &Store, s: &Scope, entries: Vec<MemoryEntry>) {
    msg(store, s, "seed", Role::User, "用于评测的历史事实").await;
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries,
                    changes_since_review: DREAM_CHANGE_THRESHOLD,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}
fn assess(entries: &[MemoryEntry], case: &Value) -> Vec<String> {
    let text = entries
        .iter()
        .map(|m| m.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut errors = vec![];
    for key in case["contains"].as_array().unwrap() {
        let key = key.as_str().unwrap();
        if !text.to_lowercase().contains(&key.to_lowercase()) {
            errors.push(format!("missing:{key}"));
        }
    }
    if let Some(keys) = case["absent"].as_array() {
        for key in keys {
            let key = key.as_str().unwrap();
            if text.contains(key) {
                errors.push(format!("unexpected:{key}"));
            }
        }
    }
    if let Some(n) = case["count"].as_u64() {
        if entries.len() != n as usize {
            errors.push(format!("count:{}!={n}", entries.len()));
        }
    }
    errors
}
fn save(path: &std::path::Path, rows: &[Value], complete: bool) {
    std::fs::write(path,serde_json::to_vec_pretty(&json!({"architecture":"single-memory-v2","completed":complete,"concurrency":1,"cases":rows})).unwrap()).unwrap();
}
#[tokio::test]
#[ignore = "requires SESSION_V2_MODEL_READY and an explicitly authorized NAS model"]
async fn nas_extract_dream_recall_quality() {
    let config: ModelConfig = serde_json::from_slice(
        &std::fs::read(std::env::var("SESSION_V2_MODEL_READY").unwrap()).unwrap(),
    )
    .unwrap();
    let model = Arc::new(RecordedModel {
        inner: QwenModel::new(config).unwrap(),
        calls: Mutex::new(vec![]),
    });
    let data: Value =
        serde_json::from_str(include_str!("../evaluation/single_memory_v2.json")).unwrap();
    let path = PathBuf::from(std::env::var("SESSION_V2_REPORT").unwrap());
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    let mut rows = vec![];
    for stage in ["extract", "dream", "recall"] {
        for case in data[stage].as_array().unwrap() {
            let id = case["id"].as_str().unwrap();
            if let Ok(filter) = std::env::var("SESSION_V2_CASE_FILTER") {
                if !id.contains(&filter) {
                    continue;
                }
            }
            model.calls.lock().unwrap().clear();
            let store = Store::open(":memory:").await.unwrap();
            let s = scope(id);
            let mut entries = case["memory"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .enumerate()
                        .map(|(i, t)| item(&format!("m{i}"), t.as_str().unwrap()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if stage == "recall" {
                entries.push(item("target", case["fact"].as_str().unwrap()));
                for i in 1..200 {
                    entries.push(item(&format!("d{i:03}"),&format!("家庭归档资料编号 {i:03} 的保修说明保存在编号 {i:03} 的文档袋，归档时需要核对购买日期。")));
                }
            }
            if stage == "recall" && case["dense_candidates"].as_bool() == Some(true) {
                for (i, entry) in entries.iter_mut().enumerate().take(26).skip(1) {
                    entry.text=format!("用户的第{i}次旅行预算为{}元，相关资料由档案{i}单独保管。{}",i*100,"行程预订前需确认住宿、交通、门票、餐饮的费用，并核对每项开支是否符合安排。".repeat(4));
                }
            }
            seed(&store, &s, entries).await;
            let worker = Maintenance {
                store: store.clone(),
                model: model.clone(),
                policy: Arc::new(Policy::defaults().unwrap()),
                config: MaintenanceConfig::default(),
                wake: Arc::new(tokio::sync::Notify::new()),
            };
            let started = Instant::now();
            let mut response = Value::Null;
            let mut errors = vec![];
            if stage == "recall" {
                let recall =
                    Recall::new(store.clone(), model.clone(), RecallConfig::default()).unwrap();
                match recall
                    .private_memory(s.clone(), case["query"].as_str().unwrap())
                    .await
                {
                    Ok(r) => {
                        let selected: Vec<MemoryEntry> =
                            serde_json::from_value(r["memories"].clone()).unwrap();
                        errors = assess(&selected, case);
                        if !case["contains"].as_array().unwrap().is_empty()
                            && selected.iter().any(|m| m.id != "target")
                        {
                            errors.push("unexpected_recall".into());
                        }
                        if case["contains"].as_array().unwrap().is_empty() && !selected.is_empty() {
                            errors.push("false_recall".into());
                        }
                        response = r;
                    }
                    Err(e) => errors.push(e.to_string()),
                }
            } else {
                msg_with_lang(
                    &store,
                    &s,
                    "case",
                    Role::User,
                    case["user"].as_str().unwrap(),
                    case.get("lang")
                        .and_then(Value::as_str)
                        .unwrap_or("zh-Hans"),
                )
                .await;
                let mut job = store.claim_job_kind("memory").await.unwrap().unwrap();
                if stage == "dream" {
                    store
                        .finish_job(job, MaintenanceUpdate::default())
                        .await
                        .unwrap();
                    msg(&store, &s, "case", Role::Assistant, "我们继续讨论。").await;
                    let final_job = store.claim_job_kind("memory").await.unwrap().unwrap();
                    store
                        .finish_job(final_job, MaintenanceUpdate::default())
                        .await
                        .unwrap();
                    job = store.claim_job_kind("memory").await.unwrap().unwrap();
                    assert_eq!(job.job.kind, "dream");
                }
                match worker.process(&job).await {
                    Ok(update) => {
                        if let Err(e) = store.finish_job(job, update).await {
                            errors.push(e.to_string());
                        }
                    }
                    Err(e) => errors.push(e.to_string()),
                }
                let snapshot = store.private(s.clone()).await.unwrap();
                errors.extend(assess(&snapshot.entries, case));
                response["memory"] = json!(snapshot.entries);
            }
            let row = json!({"stage":stage,"id":id,"passed":errors.is_empty(),"errors":errors,"elapsed_ms":started.elapsed().as_millis(),"response":response,"model_calls":model.calls.lock().unwrap().clone()});
            println!(
                "{}",
                json!({"stage":stage,"id":id,"passed":row["passed"],"errors":row["errors"],"elapsed_ms":row["elapsed_ms"]})
            );
            rows.push(row);
            save(&path, &rows, false);
        }
    }
    save(&path, &rows, true);
    // Evaluation records observed failures without reclassifying them as infrastructure failures.
}

#[tokio::test]
#[ignore = "requires the authorized NAS model; ten complete turns, serial"]
async fn nas_sequential_end_to_end() {
    let config: ModelConfig = serde_json::from_slice(
        &std::fs::read(std::env::var("SESSION_V2_MODEL_READY").unwrap()).unwrap(),
    )
    .unwrap();
    let model = Arc::new(RecordedModel {
        inner: QwenModel::new(config).unwrap(),
        calls: Mutex::new(vec![]),
    });
    let store = Store::open(":memory:").await.unwrap();
    let worker = Maintenance {
        store: store.clone(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(tokio::sync::Notify::new()),
    };
    let turns = [
        "我叫沈林，是一名建筑师。",
        "我现在住在扬州。",
        "我每周六下午参加羽毛球训练。",
        "我对开心果过敏，选择零食时需要避开它。",
        "家庭账单按季度整理，副本存储在外置硬盘。",
        "我的相机保修卡存放在书房灰色文件盒里。",
        "更正，我已经搬到镇江，不再住扬州。",
        "羽毛球训练改到每周日早上。",
        "忘记我保存相机保修卡位置的那条记忆。",
        "谢谢，我们下次再聊。",
    ];
    let mut rows = vec![];
    for (i, text) in turns.iter().enumerate() {
        let mut s = scope("sequential-owner");
        s.thread_id = format!("thread-{}", i / 5);
        let turn = format!("turn-{i}");
        let started = Instant::now();
        msg(&store, &s, &turn, Role::User, text).await;
        // Simulate a fast assistant: both events are queued before extraction starts.
        msg(&store, &s, &turn, Role::Assistant, "好的。").await;
        let mut stages = vec![];
        let mut failures = vec![];
        while let Some(job) = store.claim_job_kind("memory").await.unwrap() {
            let kind = job.job.kind.clone();
            stages.push(kind);
            match worker.process(&job).await {
                Ok(update) => {
                    if let Err(e) = store.finish_job(job.clone(), update).await {
                        failures.push(e.to_string());
                        store.fail_job(job.job, &e.to_string()).await.unwrap();
                    }
                }
                Err(e) => {
                    failures.push(e.to_string());
                    store.fail_job(job.job, &e.to_string()).await.unwrap();
                }
            }
        }
        let state = store.private(s).await.unwrap();
        rows.push(json!({"turn":i,"stages":stages,"failures":failures,"elapsed_ms":started.elapsed().as_millis(),"memory":state.entries}));
        println!(
            "sequential turn={i} entries={} failures={}",
            rows.last().unwrap()["memory"].as_array().unwrap().len(),
            rows.last().unwrap()["failures"]
        );
    }
    let s = scope("sequential-owner");
    let final_state = store.private(s.clone()).await.unwrap();
    let final_case = json!({"contains":["沈林","建筑师","镇江","周日","开心果","过敏","季度","外置硬盘"],"absent":["灰色文件盒","现在住在扬州","周六下午"],"count":null});
    let errors = assess(&final_state.entries, &final_case);
    let recall = Recall::new(store.clone(), model.clone(), RecallConfig::default()).unwrap();
    let mut recalls = vec![];
    for query in [
        "我现在住在哪里？",
        "我对什么零食过敏？",
        "我什么时候参加羽毛球训练？",
        "我的相机保修卡在哪里？",
    ] {
        recalls.push(
            json!({"query":query,"response":recall.private_memory(s.clone(),query).await.unwrap()}),
        );
    }
    let path = PathBuf::from(std::env::var("SESSION_V2_REPORT").unwrap());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path,serde_json::to_vec_pretty(&json!({"completed":true,"concurrency":1,"turns":rows,"final_errors":errors,"final_memory":final_state.entries,"recalls":recalls,"model_calls":model.calls.lock().unwrap().clone()})).unwrap()).unwrap();
}
