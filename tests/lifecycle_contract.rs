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
        turn_memory_done_seq: 0,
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
                    role: Role::User,
                    content: text.into(),
                    lang: "zh-Hans".into(),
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
        create_time: "1970/01/01".into(),
        validity_date: String::new(),
        updated_at_ms: 1,
        last_accessed_at_ms: 1,
        source_thread_id: "t".into(),
        source_turn_id: "turn".into(),
        user_asserted: true,
        evidence: "用户明确陈述".into(),

        recall_triggers: vec![],
        usage: Default::default(),
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
        ..Default::default()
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
    assert_eq!(memory.entries.len(), DEFAULT_MAX_PRIVATE_MEMORIES);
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
async fn missing_root_fields_are_defaulted_and_do_not_require_retry() {
    let worker = maintenance(vec![Ok(json!({}))]).await;
    let update = worker.process(&snapshot("我计划周六出发")).await.unwrap();
    assert!(update.private.is_none());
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
                Ok(json!({"private":[{"operation":"insert","text":"我叫林青"}]}))
            } else {
                assert_eq!(
                    input["latest_rejection"]["original_output"],
                    json!({"private":[{"operation":"insert","text":"我叫林青"}]})
                );
                assert_eq!(input["_retry_messages"].as_array().unwrap().len(), 3);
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
    for invalid in [
        json!({"private":[{"operation":"update","target_ids":["unknown"],"text":"更新","evidence":"忘记我周六去古镇的计划。"}]}),
        json!({"private":[{"operation":"update","target_ids":["c0","c0"],"text":"更新","evidence":"忘记我周六去古镇的计划。"}]}),
    ] {
        let worker = maintenance(vec![Ok(invalid.clone()), Ok(invalid.clone()), Ok(invalid)]).await;
        assert!(worker.process(&state).await.is_err());
    }
    for message in [
        "不要忘记我的古镇计划",
        "忘记默认音量",
        "如果让我忘记古镇计划呢？",
    ] {
        state.turn.messages[0].input.content = message.into();
        let before = state.private.entries.clone();
        let worker = maintenance(vec![Ok(json!({})), Ok(json!({}))]).await;
        let update = worker.process(&state).await.unwrap();
        assert!(update.private.is_none(), "{message}");
        assert_eq!(state.private.entries, before);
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
        let before = state.private.entries.clone();
        let worker = maintenance(vec![Ok(json!({"shared":[]})), Ok(json!({"private":[]}))]).await;
        let update = worker.process(&state).await.unwrap();
        assert!(update.private.is_none(), "{text}");
        assert_eq!(state.private.entries, before);
    }
}
#[tokio::test]
async fn omitted_or_string_boolean_refinement_fields_are_normalized_safely() {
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
    let summary = worker.process(&state).await.unwrap().summary.unwrap();
    assert_eq!(summary.text, "旧摘要\n错误");
    assert_eq!(state.summary.text, "旧摘要");
}

#[test]
fn ungrounded_and_hypothetical_public_proposals_are_not_persisted() {
    let value = json!({"shared":[{"category":"device_aliases","operation":"upsert","value":[{"alias":"宝宝房","map":"次卧"}],"evidence":"宝宝房就是次卧"}]});
    let policy = Policy::defaults().unwrap();
    assert!(admit_extraction(
        &public_snapshot("今晚临时定一下：宝宝房就是次卧"),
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
fn unknown_fields_are_ignored_but_cross_snapshot_ids_still_fail() {
    let state = snapshot("记住我的整理习惯");
    assert!(admit_extraction(
        &state,
        json!({"private":[],"arbitrary":true}),
        &Policy::defaults().unwrap()
    )
    .unwrap()
    .private
    .is_none());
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
        "好的，收到！",
        "Good morning, thanks!",
    ] {
        let worker = maintenance(vec![Err(Error::Model)]).await;
        let update = worker.process(&snapshot(text)).await.unwrap();
        assert!(update.private.is_none());
        assert!(update.shared.is_empty());
    }
    for cmd in [
        "打开卧室灯，把音量调到40。",
        "请调取昨天的摄像机画面。",
    ] {
        let worker = maintenance(vec![Ok(json!({"private":[]}))]).await;
        let update = worker.process(&snapshot(cmd)).await.unwrap();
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
async fn omitted_model_fields_default_to_noop_without_mutating_state() {
    let mut state = snapshot("更正，安昌古镇行程预算改为500元。");
    state.private.entries = vec![entry(
        "plan",
        MemoryKind::Memory,
        "我计划周六去安昌古镇，门票和交通预算合计300元。".into(),
    )];
    let worker = maintenance(vec![Ok(json!({}))]).await;
    let update = worker.process(&state).await.unwrap();
    assert!(update.private.is_none());
    assert_eq!(state.private.entries[0].id, "plan");
    assert_eq!(state.private.entries[0].kind, MemoryKind::Memory);
    for text in ["假如我的名字是林青呢", "我之前的预算是多少"] {
        let worker = maintenance(vec![Ok(json!({}))]).await;
        let update = worker.process(&snapshot(text)).await.unwrap();
        assert!(update.private.is_none());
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
        json!({"music_dislike":["萨克斯"],"video_like":["纪录片"],"music_like":[],"video_dislike":[]})
    );
    let mut invalid = output;
    invalid["shared"][0]["value"]["music_like"] = json!(["萨克斯"]);
    assert!(admit_extraction(&state, invalid, &policy).is_err());
}

fn public_snapshot(text: &str) -> JobSnapshot {
    let mut s = snapshot(text);
    s.job.scope.agent_id = DEFAULT_PUBLIC_AGENT.into();
    s
}

#[test]
fn public_extraction_covers_all_six_categories_and_full_snapshot_changes() {
    let policy = Policy::defaults().unwrap();
    let cases = [
        (
            "宝宝房就是次卧",
            json!([{"category":"device_aliases","value":[{"alias":"宝宝房","map":"次卧"}],"evidence":"宝宝房就是次卧"}]),
        ),
        (
            "以后打开卧室灯默认一楼",
            json!([{"category":"clarification_defaults","value":[{"command":"打开卧室灯","clarify":"一楼"}],"evidence":"以后打开卧室灯默认一楼"}]),
        ),
        (
            "以后放歌多放民谣音乐",
            json!([{"category":"media_preferences","value":[{"music_like":["民谣"],"music_dislike":[],"video_like":[],"video_dislike":[]}],"evidence":"以后放歌多放民谣音乐"}]),
        ),
        (
            "以后音响默认音量40",
            json!([{"category":"volume_preference","value":[{"defaultVolumeCap":"40"}],"evidence":"以后音响默认音量40"}]),
        ),
        (
            "以后都用中文回复我",
            json!([{"category":"locale_preference","value":[{"locale":"zh-Hans"}],"evidence":"以后都用中文回复我"}]),
        ),
        (
            "以后回复简洁明了",
            json!([{"category":"reply_preferences","value":[{"text":"以后回复简洁明了"}],"evidence":"以后回复简洁明了"}]),
        ),
    ];
    for (text, proposals) in cases {
        let state = public_snapshot(text);
        let update = admit_extraction(&state, json!({"shared": proposals}), &policy).unwrap();
        assert_eq!(update.shared.len(), 1, "{text}");
    }

    let mut state = public_snapshot("以后宝宝房更改代表为次卧");
    state.shared.push(SharedCategory {
        category: "device_aliases".into(),
        value: json!([{"alias":"宝宝房","map":"儿童房"},{"alias":"工作间","map":"书房"}]),
        revision: 4,
        updated_at_ms: 1,
    });
    let update = admit_extraction(
        &state,
        json!({"shared":[{
            "category":"device_aliases",
            "value":[{"alias":"宝宝房","map":"次卧"},{"alias":"工作间","map":"书房"}],
            "evidence":"以后宝宝房更改代表为次卧"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(
        update.shared[0].value,
        json!([{"alias":"宝宝房","map":"次卧"},{"alias":"工作间","map":"书房"}])
    );

    state.turn.messages[0].input.content = "以后宝宝房不再代表次卧".into();
    let update = admit_extraction(
        &state,
        json!({"shared":[{
            "category":"device_aliases",
            "value":[{"alias":"工作间","map":"书房"}],
            "evidence":"以后宝宝房不再代表次卧"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(
        update.shared[0].value,
        json!([{"alias":"工作间","map":"书房"}])
    );

    let unsupported = public_snapshot("以后我喜欢民谣");
    let unsupported = admit_extraction(
        &unsupported,
        json!({"shared":[{
            "category":"arbitrary","value":[],"evidence":"以后我喜欢民谣"
        }]}),
        &policy,
    )
    .unwrap();
    assert!(unsupported.shared.is_empty());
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
                    json!({"private":[{"operation":"update","target_ids":["c99"],"text":"我的名字是林青"}]}),
                );
            }
            let diagnostic = &input["latest_rejection"];
            assert_eq!(
                diagnostic["original_output"]["private"][0]["text"],
                "我的名字是林青"
            );
            assert_eq!(input["_retry_messages"].as_array().unwrap().len(), 3);
            Ok(
                json!({"private":[{"operation":"upsert","target_ids":[],"text":"我叫林青","evidence":"我叫林青"}]}),
            )
        }
    }
    let mut worker = maintenance(vec![]).await;
    let model = Arc::new(MissingEvidence(Mutex::new(0)));
    worker.model = model.clone();
    let result = worker.process(&snapshot("我叫林青")).await.unwrap();
    assert!(result.private.is_some());
    assert_eq!(*model.0.lock().unwrap(), 2);
}

#[test]
fn repeated_known_public_values_merge_without_assertion_mismatch_rejection() {
    let mut state = public_snapshot("以后放歌多放民谣音乐。");
    state.shared.push(SharedCategory {category:"media_preferences".into(),revision:1,updated_at_ms:1,value:json!({"music_like":[],"music_dislike":["歌手甲"],"video_like":["纪录片"],"video_dislike":[]})});
    let proposal = json!({"shared":[{"category":"media_preferences","operation":"upsert","value":{"music_like":["民谣"],"music_dislike":["歌手甲"],"video_like":["纪录片"],"video_dislike":[]},"evidence":"以后放歌多放民谣音乐。"}]});
    let update = admit_extraction(&state, proposal.clone(), &Policy::defaults().unwrap()).unwrap();
    assert_eq!(update.shared[0].value["music_like"], json!(["民谣"]));
    assert_eq!(update.shared[0].value["music_dislike"], json!(["歌手甲"]));
    let mut expanded = proposal;
    expanded["shared"][0]["value"]["music_like"] = json!(["民谣", "古典"]);
    let admitted = admit_extraction(&state, expanded, &Policy::defaults().unwrap()).unwrap();
    assert_eq!(admitted.shared[0].value["music_like"], json!(["民谣", "古典"]));
}

#[tokio::test]
async fn ineligible_public_messages_do_not_call_model_or_block_the_fifo() {
    for text in [
        "今晚临时把音量默认设为30",
        "我计划周末去看书",
        "路由器密码是Xy9988，以后都用英语",
    ] {
        let mut state = public_snapshot(text);
        for final_event in [false, true] {
            if final_event {
                let mut answer = state.turn.messages[0].clone();
                answer.seq = 2;
                answer.input.role = Role::Assistant;
                answer.input.content = "收到。".into();
                state.turn.messages.push(answer);
                state.job.message_seq = 2;
                state.turn_memory_done_seq = 1;
            }
            let worker = if final_event {
                maintenance(vec![]).await
            } else {
                maintenance(vec![Ok(json!({"private":[]}))]).await
            };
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
            if task == "extract_public_memory" {
                *self.0.lock().unwrap() += 1;
                Ok(json!({"shared":[]}))
            } else {
                assert_eq!(task, "extract_private_memory");
                Ok(json!({"private":[]}))
            }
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
            if task == "extract_public_memory" {
                assert!(input["eligible_shared_upserts"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("locale_preference")));
                *self.0.lock().unwrap() += 1;
                Ok(json!({"shared":[]}))
            } else {
                assert_eq!(task, "extract_private_memory");
                Ok(json!({"private":[]}))
            }
        }
    }
    let mut state = public_snapshot("我的密码是 synthetic-test-only");
    let mut next = state.turn.messages[0].clone();
    next.seq = 2;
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

#[tokio::test]
async fn extraction_retries_twice_with_full_conversation_history() {
    struct TwoFailures(Mutex<usize>);
    #[async_trait]
    impl Model for TwoFailures {
        async fn complete(
            &self,
            task: &str,
            input: serde_json::Value,
            _: Duration,
        ) -> Result<serde_json::Value> {
            assert_eq!(task, "extract_private_memory");
            let mut count = self.0.lock().unwrap();
            *count += 1;
            match *count {
                1 => Ok(json!({"private":[{"operation":"update","target_ids":["c99"],"text":"我叫林青"}]})),
                2 => {
                    assert_eq!(input["_retry_messages"].as_array().unwrap().len(), 3);
                    Ok(json!({"private":[{"operation":"update","target_ids":["c88"],"text":"用户名叫林青"}]}))
                }
                3 => {
                    let messages = input["_retry_messages"].as_array().unwrap();
                    assert_eq!(messages.len(), 5);
                    assert_eq!(
                        messages
                            .iter()
                            .map(|m| m["role"].as_str().unwrap())
                            .collect::<Vec<_>>(),
                        vec!["user", "assistant", "user", "assistant", "user"]
                    );
                    assert!(messages[1]["content"]
                        .as_str()
                        .unwrap()
                        .contains("我叫林青"));
                    assert!(messages[3]["content"]
                        .as_str()
                        .unwrap()
                        .contains("用户名叫林青"));
                    Ok(
                        json!({"private":[{"operation":"insert","text":"我叫林青","evidence":"我叫林青"}]}),
                    )
                }
                _ => panic!("too many model calls"),
            }
        }
    }
    let mut worker = maintenance(vec![]).await;
    let model = Arc::new(TwoFailures(Mutex::new(0)));
    worker.model = model.clone();
    let result = worker.process(&snapshot("我叫林青")).await.unwrap();
    assert!(result.private.is_some());
    assert_eq!(*model.0.lock().unwrap(), 3);
}

#[test]
fn valid_public_clause_is_not_rejected_because_another_clause_is_a_question() {
    let policy = Policy::defaults().unwrap();
    let update = admit_extraction(
        &public_snapshot("播放音乐；音量是多少？；以后默认音量25"),
        json!({"shared":[{
            "operation":"insert",
            "category":"volume_preference",
            "value":{"defaultVolumeCap":"25"},
            "id":"",
            "evidence":"以后默认音量25"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(update.shared[0].value["defaultVolumeCap"], "25");
}

#[test]
fn private_extract_counts_each_changed_memory_entry() {
    let text = "我叫林青。我住在宁波。我是医生。我每周一跑步。我喜欢民谣音乐。";
    let state = snapshot(text);
    let output = json!({"private":[
        {"operation":"insert","target_ids":[],"text":"用户叫林青","evidence":"我叫林青","recall_triggers":[]},
        {"operation":"insert","target_ids":[],"text":"用户住在宁波","evidence":"我住在宁波","recall_triggers":[]},
        {"operation":"insert","target_ids":[],"text":"用户是医生","evidence":"我是医生","recall_triggers":[]},
        {"operation":"insert","target_ids":[],"text":"用户每周一跑步","evidence":"我每周一跑步","recall_triggers":[]},
        {"operation":"insert","target_ids":[],"text":"用户喜欢民谣音乐","evidence":"我喜欢民谣音乐","recall_triggers":[]}
    ]});
    let update = admit_extraction(&state, output, &Policy::defaults().unwrap())
        .unwrap()
        .private
        .unwrap();
    assert_eq!(update.entries.len(), 5);
    assert_eq!(update.changes_since_review, 5);
}

#[test]
fn private_extract_dream_gate_counts_updates_deletes_and_inserts() {
    let text = "我现在住在宁波。我在杭州工作。请忘记我报名瑜伽课。我叫林青。我喜欢跑步。";
    let mut state = snapshot(text);
    state.private.entries = vec![
        entry("m_home", MemoryKind::Memory, "用户住在上海".into()),
        entry("m_work", MemoryKind::Memory, "用户在北京工作".into()),
        entry("m_yoga", MemoryKind::Memory, "用户计划报名瑜伽课".into()),
    ];
    let output = json!({"private":[
        {"operation":"update","target_ids":["m_home"],"text":"用户住在宁波","evidence":"我现在住在宁波","recall_triggers":[]},
        {"operation":"update","target_ids":["m_work"],"text":"用户在杭州工作","evidence":"我在杭州工作","recall_triggers":[]},
        {"operation":"delete","target_ids":["m_yoga"],"text":"","evidence":"请忘记我报名瑜伽课","recall_triggers":[]},
        {"operation":"insert","target_ids":[],"text":"用户叫林青","evidence":"我叫林青","recall_triggers":[]},
        {"operation":"insert","target_ids":[],"text":"用户喜欢跑步","evidence":"我喜欢跑步","recall_triggers":[]}
    ]});
    let update = admit_extraction(&state, output, &Policy::defaults().unwrap())
        .unwrap()
        .private
        .unwrap();
    assert_eq!(update.changes_since_review, DREAM_CHANGE_THRESHOLD);
    assert_eq!(update.entries.len(), 4);
}
