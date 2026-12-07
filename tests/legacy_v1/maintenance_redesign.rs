mod extraction_support;
mod profile_support;
use agent_session_service::{
    contract::*,
    error::Result,
    lifecycle::{Maintenance, MaintenanceConfig},
    model::Model,
    shared::Policy,
    store::Store,
};
use async_trait::async_trait;
use extraction_support::{admit_extraction, admit_extraction_with_decision};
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
            .filter(|m| m.tier == MemoryTier::Active)
            .count(),
        3
    );
    assert!(m.entries.iter().any(|m| m.text == "我叫许宁"));
}
#[test]
fn quoted_other_person_is_not_the_owner_profile() {
    let s = state("同事说“我叫赵北”，这是同事的自我介绍。", "memory");
    let u=admit_extraction(&s,json!({"private":[{"operation":"upsert","text":"我叫赵北","evidence":"我叫赵北","target_ids":[]}]}),&Policy::defaults().unwrap()).unwrap();
    assert!(u
        .private
        .is_none_or(|m| m.entries.iter().all(|e| e.tier != MemoryTier::Profile)));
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

fn memory(id: &str, text: &str, tier: MemoryTier, time: i64) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        tier,
        created_at_ms: time,
        updated_at_ms: time,
        last_accessed_at_ms: time,
        source_thread_id: "t".into(),
        source_turn_id: id.into(),
        user_asserted: true,
        evidence: text.into(),
        superseded_by: None,
        usage: Default::default(),
    }
}
#[test]
fn dream_profiles_are_capacity_bounded_without_fixed_semantic_slots() {
    let mut m = MemorySnapshot {
        entries: vec![
            memory("a", "我是老师，也是一名工程师", MemoryTier::Active, 1),
            memory("b", "我叫许宁", MemoryTier::Active, 2),
            memory("c", "我常住合肥", MemoryTier::Active, 3),
            memory("d", "我的性别是女性", MemoryTier::Active, 4),
            memory("e", "我的性格内向", MemoryTier::Active, 5),
            memory("f", "我从小在桂林长大", MemoryTier::Active, 6),
        ],
        ..Default::default()
    };
    let promotions = (0..5).map(|i| format!("c{i}")).collect::<Vec<_>>();
    profile_support::run(
        &state("", "memory"),
        &mut m,
        json!({"promote_ids":promotions,"remove_ids":[],"demote_ids":[]}),
        true,
    )
    .unwrap();
    assert_eq!(
        m.entries
            .iter()
            .filter(|m| m.tier == MemoryTier::Profile)
            .count(),
        5
    );
    assert!(m.entries.iter().any(|m| m.text.contains("老师")
        && m.text.contains("工程师")
        && m.tier == MemoryTier::Profile));
    assert!(m
        .entries
        .iter()
        .any(|m| m.text.contains("桂林") && m.tier == MemoryTier::Active));
    let before = m.clone();
    profile_support::run(
        &state("", "memory"),
        &mut m,
        json!({"promote_ids":[],"remove_ids":[],"demote_ids":[]}),
        true,
    )
    .unwrap();
    assert_eq!(before.entries, m.entries);
}

#[test]
fn contextual_warming_is_not_actual_recall_and_invalid_ids_are_atomic() {
    use agent_session_service::memory_stages::thermal;
    let mut m = MemorySnapshot {
        entries: vec![memory("cold", "周六接小姨", MemoryTier::Outdated, 1)],
        ..Default::default()
    };
    let original = serde_json::to_value(&m).unwrap();
    assert!(thermal::apply(&mut m, &["cold".into()], json!({"ids":["c0","c2"]}), 100).is_err());
    assert_eq!(original, serde_json::to_value(&m).unwrap());
    thermal::apply(&mut m, &["cold".into()], json!({"ids":["c0"]}), 100).unwrap();
    assert_eq!(m.entries[0].tier, MemoryTier::Active);
    assert_eq!(m.entries[0].usage.context_hits, 1);
    assert_eq!(m.entries[0].usage.recall_count, 0);
    assert_eq!(m.entries[0].usage.promotion_count, 1);
    m.entries[0].tier = MemoryTier::Outdated;
    m.entries[0].superseded_by = Some("correction".into());
    thermal::apply(&mut m, &["cold".into()], json!({"ids":["c0"]}), 200).unwrap();
    assert_eq!(m.entries[0].tier, MemoryTier::Outdated);
    assert_eq!(m.entries[0].usage.context_hits, 1);
}
#[test]
fn pressure_eviction_uses_effective_usage_and_no_pressure_has_no_ttl() {
    use agent_session_service::tiering::enforce_at;
    let now = 10 * 24 * 60 * 60 * 1000;
    let mut m = MemorySnapshot {
        entries: (0..6)
            .map(|i| memory(&format!("c{i}"), &"旧".repeat(650), MemoryTier::Outdated, 1))
            .collect(),
        ..Default::default()
    };
    m.entries[0].usage.last_recalled_at_ms = Some(now - 1);
    m.entries[1].usage.last_context_hit_at_ms = Some(now - 2);
    m.entries[2].usage.last_promoted_at_ms = Some(now - 3);
    enforce_at(&mut m, now);
    assert!(m.entries.iter().all(|e| e.id != "c1"));
    assert_eq!(m.entries.len(), 5);
    assert!(memory_bytes(&m.entries, MemoryTier::Outdated) <= OUTDATED_BYTES);
    enforce_at(&mut m, now * 10);
    assert_eq!(
        m.entries.len(),
        5,
        "decay affects pressure ranking, not unconditional expiry"
    );
}
#[test]
fn active_demotion_preserves_recent_actual_recall_and_counts_once() {
    use agent_session_service::tiering::enforce_at;
    let mut m = MemorySnapshot {
        entries: vec![
            memory("old", &"旧".repeat(350), MemoryTier::Active, 1),
            memory("new", &"新".repeat(350), MemoryTier::Active, 2),
        ],
        ..Default::default()
    };
    m.entries[0].usage.last_recalled_at_ms = Some(99);
    enforce_at(&mut m, 100);
    let old = m.entries.iter().find(|m| m.id == "old").unwrap();
    assert_eq!(old.tier, MemoryTier::Active);
    let new = m.entries.iter().find(|m| m.id == "new").unwrap();
    assert_eq!(new.usage.demotion_count, 1);
    assert_eq!(new.usage.cold_since_ms, Some(100));
    enforce_at(&mut m, 200);
    assert_eq!(
        m.entries
            .iter()
            .find(|m| m.id == "new")
            .unwrap()
            .usage
            .demotion_count,
        1
    );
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
    let fragments = json!({"private":[{"operation":"upsert","text":"底片不能删除","evidence":"底片不能删除","target_ids":[]}]});
    assert!(
        admit_extraction_with_decision(&s, fragments, &Policy::defaults().unwrap(), false).is_err()
    );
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

#[tokio::test]
async fn active_stage_bad_merge_rolls_back_earlier_relation_proposal() {
    struct BadMerge;
    #[async_trait]
    impl Model for BadMerge {
        async fn complete(&self, _: &str, _: Value, _: Duration) -> Result<Value> {
            Ok(
                json!({"conflicts":[{"old_id":"c0","current_id":"c1"}],"merges":[{"source_ids":["c0","foreign"],"text":"错误合并"}]}),
            )
        }
    }
    let mut s = state("更正，松林活动预算改为500元", "memory");
    s.private
        .entries
        .push(memory("old", "松林活动预算是300元", MemoryTier::Active, 1));
    let mut m = s.private.clone();
    m.entries.push(memory(
        "new",
        "更正，松林活动预算改为500元",
        MemoryTier::Active,
        2,
    ));
    let before = serde_json::to_value(&m).unwrap();
    agent_session_service::memory_stages::dream::maintain(
        &BadMerge,
        &s,
        &mut m,
        tokio::time::Instant::now() + Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert_eq!(before, serde_json::to_value(&m).unwrap());
}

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

#[tokio::test]
async fn dream_extracts_stable_parts_from_compound_source_with_evidence() {
    let mut m = MemorySnapshot {
        entries: vec![
            memory(
                "compound",
                "我叫许宁。我住在合肥。我现在是设计师",
                MemoryTier::Active,
                3,
            ),
            memory("old", "我叫李岩", MemoryTier::Profile, 1),
        ],
        ..Default::default()
    };
    let changed = "更正，我叫许宁，不再使用李岩这个名字";
    profile_support::run(
        &state(changed, "memory"),
        &mut m,
        json!({"promote_ids":["c0","c1","c2"],"remove_ids":["p0"],"demote_ids":[]}),
        true,
    )
    .unwrap();
    let current = m
        .entries
        .iter()
        .filter(|m| m.tier == MemoryTier::Profile)
        .map(|m| m.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(current.len(), 3);
    for fact in ["我叫许宁", "我住在合肥", "我现在是设计师"] {
        assert!(current.contains(&fact));
    }
}
#[test]
fn explicit_correction_prefix_is_still_a_self_assertion() {
    let mut m = MemorySnapshot {
        entries: vec![
            memory("old", "我是一名老师", MemoryTier::Profile, 1),
            memory(
                "new",
                "更正，我现在是工程师，不再是老师",
                MemoryTier::Active,
                2,
            ),
        ],
        ..Default::default()
    };
    let changed = "更正，我现在是工程师，不再是老师";
    profile_support::run(
        &state(changed, "memory"),
        &mut m,
        json!({"promote_ids":["c0"],"remove_ids":["p0"],"demote_ids":[]}),
        true,
    )
    .unwrap();
    assert!(!m.entries.iter().any(|m| m.id == "old"));
    assert!(m
        .entries
        .iter()
        .any(|m| m.tier == MemoryTier::Profile && m.text == "更正，我现在是工程师，不再是老师"));
}
