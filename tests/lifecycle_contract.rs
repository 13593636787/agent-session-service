mod extraction_support;

use extraction_support::admit_extraction;

use agent_session_service::{
    contract::*,
    error::{Error, Result},
    lifecycle::{enforce_capacity, Maintenance, MaintenanceConfig},
    model::Model,
    shared::Policy,
    store::Store,
};
use async_trait::async_trait;
use serde_json::json;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;
fn snapshot(text: &str) -> JobSnapshot {
    JobSnapshot {
        dream: Default::default(),
        job: Job {
            message_seq: 1,
            id: 1,
            scope: Scope {
                owner_id: "owner".into(),
                home_id: "home".into(),
                thread_id: "t".into(),
                agent_id: "uclaw".into(),
            },
            turn_id: "turn".into(),
            kind: "memory".into(),
            generation: 1,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "turn".into(),
            messages: vec![Message {
                memory_extracted: false,
                seq: 1,
                input: MessageInput {
                    message_id: "m".into(),
                    turn_id: "turn".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: text.into(),
                    final_message: false,
                },
                created_at_ms: 1,
            }],
            completed_at_ms: 2,
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: MemorySnapshot::default(),
    }
}
fn entry(id: &str, kind: MemoryKind, text: String) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text,
        kind,
        created_at_ms: 1,
        updated_at_ms: 1,
        last_accessed_at_ms: 1,
        source_thread_id: "t".into(),
        source_turn_id: "turn".into(),
        user_asserted: true,
        evidence: "用户明确陈述".into(),

        usage: Default::default(),
    }
}

#[test]
fn many_tiny_facts_cannot_wedge_the_memory_partition() {
    let mut memory = MemorySnapshot::default();
    for i in 0..270 {
        memory
            .entries
            .push(entry(&format!("m{i}"), MemoryKind::Memory, "事实".into()));
    }
    enforce_capacity(&mut memory);
    assert!(memory.entries.len() <= 256);
}

#[test]
fn identical_turn_ids_in_different_threads_have_distinct_private_ids() {
    let a = snapshot("我每周三去游泳");
    let mut b = a.clone();
    b.job.scope.thread_id = "another".into();
    let value = json!({"private":[{"operation":"upsert","text":"用户每周三游泳","evidence":"我每周三去游泳","target_ids":[]}]});
    let policy = Policy::defaults().unwrap();
    let left = admit_extraction(&a, value.clone(), &policy)
        .unwrap()
        .private
        .unwrap();
    let right = admit_extraction(&b, value, &policy)
        .unwrap()
        .private
        .unwrap();
    assert_ne!(left.entries[0].id, right.entries[0].id);
}
struct SequenceModel(Mutex<VecDeque<Result<serde_json::Value>>>);
#[async_trait]
impl Model for SequenceModel {
    async fn complete(
        &self,
        _task: &str,
        _input: serde_json::Value,
        _budget: Duration,
    ) -> Result<serde_json::Value> {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(Error::Model))
    }
}
async fn maintenance(outputs: Vec<Result<serde_json::Value>>) -> Maintenance {
    Maintenance {
        store: Store::open(":memory:").await.unwrap(),
        model: Arc::new(SequenceModel(Mutex::new(outputs.into()))),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    }
}
#[tokio::test]
async fn strict_extraction_repairs_once_without_weakening_schema() {
    let worker = maintenance(vec![Ok(json!({"shared":[]})), Ok(json!({"private":[]}))]).await;
    assert!(worker.process(&snapshot("我计划周六出发")).await.is_ok());
    let worker = maintenance(vec![Ok(json!({})), Ok(json!({}))]).await;
    assert!(worker.process(&snapshot("我计划周六出发")).await.is_err());
}

#[tokio::test]
async fn schema_correction_preserves_output_rejected_before_id_expansion() {
    struct InspectRetry(Mutex<usize>);
    #[async_trait]
    impl Model for InspectRetry {
        async fn complete(
            &self,
            _task: &str,
            input: serde_json::Value,
            _budget: Duration,
        ) -> Result<serde_json::Value> {
            let mut count = self.0.lock().unwrap();
            *count += 1;
            if *count == 1 {
                Ok(json!({"shared":[]}))
            } else {
                assert_eq!(
                    input["first_rejection"]["original_output"],
                    json!({"shared":[]})
                );
                assert_eq!(
                    input["first_rejection"]["original_error"],
                    "invalid_model_output"
                );
                Ok(json!({"private":[]}))
            }
        }
    }
    let mut worker = maintenance(vec![]).await;
    worker.model = Arc::new(InspectRetry(Mutex::new(0)));
    worker.process(&snapshot("我计划周六出发")).await.unwrap();
}

#[tokio::test]
async fn explicit_private_forget_uses_unified_reviewed_change() {
    let mut state = snapshot("忘记我周六去古镇的计划。");
    state.private.entries = vec![entry("old", MemoryKind::Memory, "我周六去古镇".into())];
    let worker = maintenance(vec![Ok(json!({"private":[{"operation":"delete","target_ids":["c0"],"text":"","evidence":"忘记我周六去古镇的计划。"}]})), Ok(json!({"accepted_ids":["p0"]}))]).await;
    assert!(worker
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap()
        .entries
        .is_empty());
    for invalid in [json!({"ids":["unknown"]}), json!({"ids":["c0","c0"]})] {
        let worker = maintenance(vec![Ok(invalid)]).await;
        assert!(worker.process(&state).await.is_err());
    }
    for message in [
        "不要忘记我的古镇计划",
        "忘记默认音量",
        "如果让我忘记古镇计划呢？",
    ] {
        state.turn.messages[0].input.content = message.into();
        let worker = maintenance(vec![
            Ok(json!({})),
            Ok(json!({})),
            Ok(json!({"ids":["c0"]})),
        ])
        .await;
        assert!(worker.process(&state).await.is_err());
    }
}
#[tokio::test]
async fn reviewed_deletion_at_dream_threshold_preserves_unrelated_profile() {
    let mut state = snapshot("忘记我周六去古镇的计划。");
    state.private.entries = vec![
        entry("old", MemoryKind::Memory, "我周六去古镇".into()),
        entry("keep", MemoryKind::Memory, "我是老师".into()),
    ];
    state.private.changes_since_review = 4;
    let worker = maintenance(vec![Ok(json!({"private":[{"operation":"delete","target_ids":["c0"],"text":"","evidence":"忘记我周六去古镇的计划。"}]})), Ok(json!({"accepted_ids":["p0"]}))]).await;
    let result = worker.process(&state).await.unwrap().private.unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].id, "keep");
    assert_eq!(result.changes_since_review, 5);
}

#[tokio::test]
async fn no_matching_private_forget_is_a_successful_noop() {
    let mut state = snapshot("忘记我周六去古镇的计划。");
    state.private.entries = vec![entry("teacher", MemoryKind::Memory, "我是老师".into())];
    let worker = maintenance(vec![Ok(json!({"private":[]}))]).await;
    let result = worker.process(&state).await.unwrap();
    assert!(result.private.is_none());
    assert_eq!(state.private.entries.len(), 1);
    assert!(result.shared.is_empty());
}

#[tokio::test]
async fn public_fact_and_global_forget_do_not_fall_back_to_private_deletion() {
    let mut state = snapshot("");
    state.private.entries = vec![entry("teacher", MemoryKind::Memory, "我是老师".into())];
    state.shared = vec![SharedCategory {
        category: "device_aliases".into(),
        value: json!([{"alias":"宝宝房","map":"次卧"}]),
        revision: 1,
        updated_at_ms: 1,
    }];
    for text in [
        "忘记宝宝房就是次卧",
        "忘记我不喜欢周杰伦的歌",
        "忘记所有记忆",
    ] {
        state.turn.messages[0].input.content = text.into();
        let worker = maintenance(vec![
            Ok(json!({})),
            Ok(json!({})),
            Ok(json!({"ids":["c0"]})),
        ])
        .await;
        assert!(worker.process(&state).await.is_err(), "{text}");
    }
}
#[tokio::test]
async fn invalid_refinement_never_replaces_old_summary() {
    let mut state = snapshot("宝宝房就是次卧");
    state.job.kind = "summary".into();
    state.summary.text = "旧摘要".into();
    let worker = maintenance(vec![Ok(
        json!({"has_value":true,"refined_dialogue":"用户：宝宝房是次卧。"}),
    )])
    .await;
    let summary = worker.process(&state).await.unwrap().summary.unwrap();
    assert_eq!(summary.text, "旧摘要\n用户：宝宝房是次卧。");
    let worker = maintenance(vec![Ok(
        json!({"has_value":"true","refined_dialogue":"错误"}),
    )])
    .await;
    assert!(worker.process(&state).await.is_err());
    assert_eq!(state.summary.text, "旧摘要");
}

#[test]
fn ungrounded_and_hypothetical_public_proposals_are_not_persisted() {
    let value = json!({"shared":[{"category":"device_aliases","operation":"upsert","value":[{"alias":"宝宝房","map":"次卧"}],"evidence":"宝宝房就是次卧"}]});
    let policy = Policy::defaults().unwrap();
    assert!(admit_extraction(
        &public_snapshot("假设宝宝房就是次卧"),
        value.clone(),
        &policy
    )
    .unwrap()
    .shared
    .is_empty());
    assert_eq!(
        admit_extraction(&public_snapshot("宝宝房就是次卧"), value, &policy)
            .unwrap()
            .shared
            .len(),
        1
    );
}
#[test]
fn malformed_output_and_cross_snapshot_ids_fail_without_partial_updates() {
    let state = snapshot("记住我的整理习惯");
    assert!(admit_extraction(
        &state,
        json!({"private":[],"arbitrary":true}),
        &Policy::defaults().unwrap()
    )
    .is_err());
    let result = admit_extraction(
        &state,
        json!({"private":[{"operation":"upsert","text":"整理习惯","evidence":"记住我的整理习惯","target_ids":["other-owner-id"]}]}),
        &Policy::defaults().unwrap(),
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn information_free_turns_never_call_extraction_or_block_later_jobs() {
    for text in [
        "你好，谢谢。",
        "打开卧室灯，把音量调到40。",
        "我今天很开心。",
    ] {
        let worker = maintenance(vec![Err(Error::Model)]).await;
        let update = worker.process(&snapshot(text)).await.unwrap();
        assert!(update.private.is_none());
        assert!(update.shared.is_empty());
    }
}

#[tokio::test]
async fn mixed_device_command_with_new_identity_is_not_skipped() {
    let worker=maintenance(vec![Ok(json!({"private":[{"operation":"upsert","text":"我叫林青","evidence":"我叫林青","target_ids":[]}]}))]).await;
    let state = snapshot("打开卧室灯。我叫林青。");
    let result = worker.process(&state).await.unwrap().private.unwrap();
    assert_eq!(result.entries[0].kind, MemoryKind::Memory);
}

#[tokio::test]
async fn malformed_model_correction_fails_without_copying_source_or_mutating_state() {
    let mut state = snapshot("更正，安昌古镇行程预算改为500元。");
    state.private.entries = vec![entry(
        "plan",
        MemoryKind::Memory,
        "我计划周六去安昌古镇，门票和交通预算合计300元。".into(),
    )];
    let worker = maintenance(vec![Ok(json!({})), Ok(json!({}))]).await;
    assert!(worker.process(&state).await.is_err());
    assert_eq!(state.private.entries[0].id, "plan");
    assert_eq!(state.private.entries[0].kind, MemoryKind::Memory);
    for text in ["假如我的名字是林青呢", "我之前的预算是多少"] {
        let worker = maintenance(vec![Ok(json!({})), Ok(json!({}))]).await;
        assert!(worker.process(&snapshot(text)).await.is_err());
    }
}

#[test]
fn partial_media_proposal_canonicalizes_empty_lists_without_inventing_preferences() {
    let policy = Policy::defaults().unwrap();
    let state = public_snapshot("我不喜欢萨克斯音乐，以后默认推荐纪录片。");
    let output = json!({"shared":[{"category":"media_preferences","operation":"upsert","value":{"music_dislike":["萨克斯"],"video_like":["纪录片"]},"evidence":"我不喜欢萨克斯音乐，以后默认推荐纪录片。"}]});
    let update = admit_extraction(&state, output.clone(), &policy).unwrap();
    assert_eq!(
        update.shared[0].value,
        json!({"music_like":[],"music_dislike":["萨克斯"],"video_like":["纪录片"],"video_dislike":[]})
    );
    let mut invalid = output;
    invalid["shared"][0]["value"]["music_like"] = json!(["萨克斯"]);
    assert!(admit_extraction(&state, invalid, &policy).is_err());
}

fn public_snapshot(text: &str) -> JobSnapshot {
    let mut s = snapshot(text);
    s.job.scope.agent_id = MASTER_AGENT.into();
    s
}

#[tokio::test]
async fn missing_required_field_is_reported_to_bounded_correction() {
    struct MissingEvidence(Mutex<usize>);
    #[async_trait]
    impl Model for MissingEvidence {
        async fn complete(
            &self,
            task: &str,
            input: serde_json::Value,
            _: Duration,
        ) -> Result<serde_json::Value> {
            assert_eq!(task, "extract_private_memory");
            let mut count = self.0.lock().unwrap();
            *count += 1;
            if *count == 1 {
                return Ok(
                    json!({"private":[{"operation":"upsert","target_ids":[],"text":"我的名字是林青"}]}),
                );
            }
            assert!(input["first_rejection"]["schema_error"]
                .as_str()
                .unwrap()
                .contains("missing field `evidence`"));
            Ok(
                json!({"private":[{"operation":"upsert","target_ids":[],"text":"我叫林青","evidence":"我叫林青"}]}),
            )
        }
    }
    let mut worker = maintenance(vec![]).await;
    let model = Arc::new(MissingEvidence(Mutex::new(0)));
    worker.model = model.clone();
    let result = worker.process(&snapshot("我叫林青")).await.unwrap();
    assert!(result.memory_extracted);
    assert_eq!(*model.0.lock().unwrap(), 2);
}

#[test]
fn repeated_known_public_values_are_noops_but_unsupported_new_values_are_rejected() {
    let mut state = public_snapshot("我喜欢民谣音乐。");
    state.shared.push(SharedCategory {category:"media_preferences".into(),revision:1,updated_at_ms:1,value:json!({"music_like":[],"music_dislike":["歌手甲"],"video_like":["纪录片"],"video_dislike":[]})});
    let proposal = json!({"shared":[{"category":"media_preferences","operation":"upsert","value":{"music_like":["民谣"],"music_dislike":["歌手甲"],"video_like":["纪录片"],"video_dislike":[]},"evidence":"我喜欢民谣音乐。"}]});
    let update = admit_extraction(&state, proposal.clone(), &Policy::defaults().unwrap()).unwrap();
    assert_eq!(update.shared[0].value["music_like"], json!(["民谣"]));
    assert_eq!(update.shared[0].value["music_dislike"], json!(["歌手甲"]));
    let mut unsupported = proposal;
    unsupported["shared"][0]["value"]["music_like"] = json!(["民谣", "古典"]);
    assert!(admit_extraction(&state, unsupported, &Policy::defaults().unwrap()).is_err());
}

#[tokio::test]
async fn ineligible_public_messages_do_not_call_model_or_block_the_fifo() {
    for text in [
        "假如以后音量默认设为30会怎么样？",
        "我计划周末去看书",
        "助手建议以后都用英语",
    ] {
        let mut state = public_snapshot(text);
        for final_event in [false, true] {
            if final_event {
                let mut answer = state.turn.messages[0].clone();
                answer.seq = 2;
                answer.input.ordinal = 1;
                answer.input.role = Role::Assistant;
                answer.input.content = "收到。".into();
                answer.input.final_message = true;
                state.turn.messages.push(answer);
                state.job.message_seq = 2;
            }
            let worker = maintenance(vec![]).await;
            let result = worker.process(&state).await.unwrap();
            assert!(!result.memory_extracted);
            assert!(result.shared.is_empty());
            assert!(result.private.is_none());
        }
    }
}

#[tokio::test]
async fn public_preflight_keeps_explicit_forgetting_and_eligible_upserts() {
    struct Probe(Mutex<usize>);
    #[async_trait]
    impl Model for Probe {
        async fn complete(
            &self,
            task: &str,
            _: serde_json::Value,
            _: Duration,
        ) -> Result<serde_json::Value> {
            assert_eq!(task, "extract_public_memory");
            *self.0.lock().unwrap() += 1;
            Ok(json!({"shared":[]}))
        }
    }
    for text in ["请忘记我的默认音量设置。", "以后回复我请使用中文。"] {
        let probe = Arc::new(Probe(Mutex::new(0)));
        let mut worker = maintenance(vec![]).await;
        worker.model = probe.clone();
        worker.process(&public_snapshot(text)).await.unwrap();
        assert_eq!(*probe.0.lock().unwrap(), 1);
    }
}

#[tokio::test]
async fn another_message_with_credentials_cannot_hide_an_eligible_public_setting() {
    struct Probe(Mutex<usize>);
    #[async_trait]
    impl Model for Probe {
        async fn complete(
            &self,
            task: &str,
            input: serde_json::Value,
            _: Duration,
        ) -> Result<serde_json::Value> {
            assert_eq!(task, "extract_public_memory");
            assert!(input["eligible_shared_upserts"]
                .as_array()
                .unwrap()
                .contains(&json!("locale_preference")));
            *self.0.lock().unwrap() += 1;
            Ok(json!({"shared":[]}))
        }
    }
    let mut state = public_snapshot("我的密码是 synthetic-test-only");
    let mut next = state.turn.messages[0].clone();
    next.seq = 2;
    next.input.ordinal = 1;
    next.input.message_id = "second".into();
    next.input.content = "以后回复我请使用中文。".into();
    state.turn.messages.push(next);
    state.job.message_seq = 2;
    let probe = Arc::new(Probe(Mutex::new(0)));
    let mut worker = maintenance(vec![]).await;
    worker.model = probe.clone();
    worker.process(&state).await.unwrap();
    assert_eq!(*probe.0.lock().unwrap(), 1);
}
