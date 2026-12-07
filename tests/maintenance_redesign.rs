mod extraction_support;

use agent_session_service::{
    contract::*,
    error::Result,
    lifecycle::{Maintenance, MaintenanceConfig},
    model::Model,
    shared::Policy,
    store::Store,
};
use async_trait::async_trait;
use extraction_support::admit_extraction;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;
fn state(text: &str, kind: &str) -> JobSnapshot {
    JobSnapshot {
        dream: Default::default(),
        job: Job {
            message_seq: 1,
            id: 1,
            scope: Scope {
                owner_id: "o".into(),
                home_id: "h".into(),
                thread_id: "t".into(),
                agent_id: if kind == "summary" {
                    DEFAULT_PUBLIC_AGENT.into()
                } else {
                    "uclaw".into()
                },
            },
            turn_id: "one".into(),
            kind: kind.into(),
            generation: 0,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "one".into(),
            completed_at_ms: 10,
            messages: vec![Message {
                memory_extracted: false,
                seq: 1,
                created_at_ms: 9,
                input: MessageInput {
                    message_id: "one".into(),
                    turn_id: "one".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: text.into(),
                    lang: "zh-Hans".into(),
                    final_message: false,
                },
            }],
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: MemorySnapshot::default(),
    }
}
#[test]
fn profile_complete_sentence_evidence_never_consumes_next_field() {
    let s = state("我叫许宁。我住在合肥。我现在是设计师。", "memory");
    let u=admit_extraction(&s,json!({"private":[{"operation":"upsert","text":"我叫许宁","evidence":"我叫许宁。","target_ids":[]},{"operation":"upsert","text":"我住在合肥","evidence":"我住在合肥。","target_ids":[]},{"operation":"upsert","text":"我现在是设计师","evidence":"我现在是设计师。","target_ids":[]}]}),&Policy::defaults().unwrap()).unwrap();
    let m = u.private.unwrap();
    assert_eq!(
        m.entries
            .iter()
            .filter(|m| m.kind == MemoryKind::Memory)
            .count(),
        3
    );
    assert!(m.entries.iter().any(|m| m.text == "我叫许宁"));
}
#[test]
fn quoted_other_person_is_not_the_owner_profile() {
    let s = state("同事说“我叫赵北”，这是同事的自我介绍。", "memory");
    let u=admit_extraction(&s,json!({"private":[{"operation":"upsert","text":"同事名叫赵北","evidence":"同事说“我叫赵北”，这是同事的自我介绍。","target_ids":[]}]}),&Policy::defaults().unwrap()).unwrap();
    assert!(u
        .private
        .is_some_and(|m| m.entries.iter().all(|e| e.text.starts_with("同事"))));
}
struct NotesModel {
    calls: Mutex<Vec<String>>,
}
#[async_trait]
impl Model for NotesModel {
    async fn complete(&self, task: &str, _input: Value, _budget: Duration) -> Result<Value> {
        self.calls.lock().unwrap().push(task.into());
        Ok(json!({"has_value":true,"refined_dialogue":"用户：周六去安昌古镇，预算300元。"}))
    }
}
#[tokio::test]
async fn notes_refine_each_turn_but_compress_only_when_full() {
    let model = Arc::new(NotesModel {
        calls: Mutex::new(vec![]),
    });
    let w = Maintenance {
        store: Store::open(":memory:").await.unwrap(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };
    let u = w
        .process(&state("周六去安昌古镇，预算300元", "summary"))
        .await
        .unwrap()
        .summary
        .unwrap();
    assert_eq!(u.text, "用户：周六去安昌古镇，预算300元。");
    assert_eq!(*model.calls.lock().unwrap(), vec!["note_refine"]);
}

fn memory(id: &str, text: &str, kind: MemoryKind, time: i64) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        kind,
        created_at_ms: time,
        create_time: "1970/01/01".into(),
        validity_date: String::new(),
        updated_at_ms: time,
        last_accessed_at_ms: time,
        source_thread_id: "t".into(),
        source_turn_id: id.into(),
        user_asserted: true,
        evidence: text.into(),
        recall_triggers: vec![],
        usage: Default::default(),
    }
}

struct CompressionModel {
    calls: Mutex<Vec<String>>,
}
#[async_trait]
impl Model for CompressionModel {
    async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
        self.calls.lock().unwrap().push(task.into());
        match task {
            "note_refine" => {
                assert!(input.get("notes").is_none());
                Ok(
                    json!({"has_value":true,"refined_dialogue":"用户：周五11点到苏州北站接林青，尚未完成。"}),
                )
            }
            "note_compress" => Ok(json!("周五11点到苏州北站接林青，该计划尚未完成。")),
            _ => panic!("unexpected task {task}"),
        }
    }
}
async fn note_worker(model: Arc<dyn Model>) -> Maintenance {
    Maintenance {
        store: Store::open(":memory:").await.unwrap(),
        model,
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    }
}
#[tokio::test]
async fn repeated_compression_uses_previous_summary_and_runs_before_refinement() {
    let model = Arc::new(CompressionModel {
        calls: Mutex::new(vec![]),
    });
    let worker = note_worker(model.clone()).await;
    let mut s = state("周五11点到苏州北站接林青，尚未完成。", "summary");
    for round in 0..4 {
        // Existing notes crossed the threshold on the previous append.
        s.summary.text = format!(
            "{}{}",
            "周五11点到苏州北站接林青，尚未完成。",
            "补充".repeat(680)
        );
        s.summary.document = NoteDocument {
            compression_count: round,
            ..Default::default()
        };
        let result = worker.process(&s).await.unwrap().summary.unwrap();
        assert!(result.text.len() <= WINDOW_BYTES);
        assert_eq!(result.document.compression_count, round + 1);
        assert!(result.text.contains("苏州北站"));
        assert!(result.text.contains("尚未完成"));
        s.summary = serde_json::from_value(serde_json::to_value(result).unwrap()).unwrap();
    }
    assert_eq!(
        *model.calls.lock().unwrap(),
        ["note_compress", "note_refine"].repeat(4)
    );
}

#[test]
fn extracted_constraint_keeps_its_sentence_subject_and_negation() {
    let text = "我正在整理松林摄影档案，按月份保存照片，每月末做双盘备份，未经筛选的底片不能删除。";
    let s = state(text, "memory");
    let summary = "松林摄影档案按月存储，月末双盘备份，未筛选底片不能删除";
    let update = admit_extraction(
        &s,
        json!({"private":[{"operation":"upsert","text":summary,"evidence":text,"target_ids":[]}]}),
        &Policy::defaults().unwrap(),
    )
    .unwrap()
    .private
    .unwrap();
    assert_eq!(update.entries.len(), 1);
    assert_eq!(update.entries[0].text, summary);
    assert_eq!(update.entries[0].evidence, text);
}

#[tokio::test]
async fn noise_and_tool_results_never_enter_public_note_refiner() {
    for text in [
        "你好，谢谢。",
        "打开卧室灯。",
        "我今天很开心。",
        "回放前天的监控录像。",
        "Show the camera recording.",
    ] {
        let model = Arc::new(CompressionModel {
            calls: Mutex::new(vec![]),
        });
        let w = note_worker(model.clone()).await;
        let mut s = state(text, "summary");
        let mut tool = s.turn.messages[0].clone();
        tool.input.role = Role::Tool;
        tool.input.content = "我叫错误身份，住在错误地址".into();
        s.turn.messages.push(tool);
        let output = w.process(&s).await.unwrap().summary.unwrap();
        assert!(output.document.refined.is_empty());
        assert!(model.calls.lock().unwrap().is_empty());
    }
}

#[test]
fn media_command_filter_preserves_references_and_mixed_facts() {
    let p = agent_session_service::private_policy::rules().unwrap();
    assert!(p.no_information("请调取昨天的摄像机画面。"));
    assert!(!p.no_information("查看之前说过的摄像头安装位置。"));
    assert!(!p.no_information("查看监控录像，我计划周四整理工作室。"));
    assert!(!p.no_information("以后每周播放我的排练视频。"));
}

// Free-form compression fidelity is a model-quality evaluation; deterministic
// source-ID/anchor rejection belonged to the retired compression protocol.
// Budget/type failure regressions now live in message_note_flows.rs.

#[test]
fn course_summary_preserves_constraints_without_copying_the_paragraph() {
    let text="我在筹备青石书社的阅读课程，每两周讨论一本历史书，参与者先提交阅读笔记，讨论纪要统一归档到蓝色文件夹。";
    let summary = "青石书社阅读课每两周讨论历史书；参与者先交阅读笔记；纪要存蓝色文件夹";
    let output =
        json!({"private":[{"operation":"upsert","text":summary,"evidence":text,"target_ids":[]}]});
    let m = admit_extraction(&state(text, "memory"), output, &Policy::defaults().unwrap())
        .unwrap()
        .private
        .unwrap();
    assert_eq!(m.entries[0].text, summary);
    assert_eq!(m.entries[0].evidence, text);
}

#[test]
fn explicit_correction_prefix_is_still_a_self_assertion() {
    let mut m = MemorySnapshot {
        entries: vec![
            memory("old", "我是一名老师", MemoryKind::Memory, 1),
            memory(
                "new",
                "更正，我现在是工程师，不再是老师",
                MemoryKind::Memory,
                2,
            ),
        ],
        ..Default::default()
    };
    let changed = "更正，我现在是工程师，不再是老师";
    let mut snapshot = state(changed, "memory");
    snapshot.private = m;
    m=admit_extraction(&snapshot,json!({"private":[{"operation":"upsert","target_ids":["old","new"],"text":changed,"evidence":changed}]}),&Policy::defaults().unwrap()).unwrap().private.unwrap();
    assert!(!m.entries.iter().any(|m| m.id == "old"));
    assert!(m
        .entries
        .iter()
        .any(|m| m.kind == MemoryKind::Memory && m.text == "更正，我现在是工程师，不再是老师"));
}

#[test]
fn private_extract_normalizes_validity_and_keeps_empty_for_long_term_facts() {
    let mut snapshot = state("这周准备去泰山旅游", "memory");
    let update = admit_extraction(
        &snapshot,
        json!({"private":[{"operation":"upsert","target_ids":[],"text":"用户这周准备去泰山旅游","recall_triggers":["泰山","旅行"],"validity_date":"这周","evidence":"这周准备去泰山旅游"}]}),
        &Policy::defaults().unwrap(),
    )
    .unwrap()
    .private
    .unwrap();
    assert_eq!(update.entries[0].validity_date.len(), 10);
    assert!(update.entries[0].create_time.contains('/'));

    snapshot.turn.messages[0].input.content = "我有糖尿病".into();
    let update = admit_extraction(
        &snapshot,
        json!({"private":[{"operation":"upsert","target_ids":[],"text":"用户有糖尿病","recall_triggers":["饮食","健康"],"evidence":"我有糖尿病"}]}),
        &Policy::defaults().unwrap(),
    )
    .unwrap()
    .private
    .unwrap();
    assert!(update.entries[0].validity_date.is_empty());
}
