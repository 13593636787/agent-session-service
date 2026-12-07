use agent_session_service::{contract::*, lifecycle::admit_extraction, shared::Policy};
use serde_json::{json, Value};

fn state(text: &str, shared: Vec<SharedCategory>) -> JobSnapshot {
    JobSnapshot {
        dream: Default::default(),
        job: Job {
            id: 1,
            message_seq: 1,
            scope: Scope {
                owner_id: "o".into(),
                home_id: "h".into(),
                thread_id: "t".into(),
                agent_id: DEFAULT_PUBLIC_AGENT.into(),
            },
            turn_id: "turn".into(),
            kind: "memory".into(),
            generation: 1,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "turn".into(),
            messages: vec![Message {
                seq: 1,
                memory_extracted: false,
                input: MessageInput {
                    message_id: "m".into(),
                    turn_id: "turn".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: text.into(),
                    lang: "zh-Hans".into(),
                    final_message: false,
                },
                created_at_ms: 1,
            }],
            completed_at_ms: 1,
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared,
        private: MemorySnapshot::default(),
    }
}

#[test]
fn public_memory_uses_incremental_ids_and_accepts_empty_delete_values() {
    let p = Policy::defaults().unwrap();
    let first = state("宝宝房就是次卧", vec![]);
    let added = admit_extraction(&first, json!({"shared":[{"operation":"upsert","category":"device_aliases","value":{"alias":"宝宝房","map":"次卧"},"id":"","evidence":"宝宝房就是次卧"}]}), &p).unwrap();
    assert_eq!(added.shared[0].id, "c0");
    let second = state(
        "以后宝宝房不再代表次卧",
        vec![SharedCategory {
            category: "device_aliases".into(),
            value: json!([{"id":"c0","alias":"宝宝房","map":"次卧"}]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    for value in [json!({}), serde_json::Value::Null, json!("")] {
        let deleted = admit_extraction(&second, json!({"shared":[{"operation":"delete","category":"device_aliases","value":value,"id":"c0","evidence":"以后宝宝房不再代表次卧"}]}), &p).unwrap();
        assert_eq!(
            deleted.shared[0].operation,
            agent_session_service::shared::Operation::Delete
        );
        assert_eq!(deleted.shared[0].id, "c0");
    }
}

#[tokio::test]
async fn sql_keeps_item_ids_and_unreturned_items() {
    let store = agent_session_service::store::Store::open(":memory:")
        .await
        .unwrap();
    let scope = Scope {
        owner_id: "owner".into(),
        home_id: "home".into(),
        thread_id: "thread".into(),
        agent_id: DEFAULT_PUBLIC_AGENT.into(),
    };
    let write = |message_id: &str,
                 turn_id: &str,
                 ordinal: u32,
                 role: Role,
                 content: &str,
                 final_message: bool| MessageInput {
        message_id: message_id.into(),
        turn_id: turn_id.into(),
        ordinal,
        role,
        content: content.into(),
        lang: "zh-Hans".into(),
        final_message,
    };
    store
        .append(
            scope.clone(),
            write("u1", "t1", 0, Role::User, "宝宝房就是次卧", false),
        )
        .await
        .unwrap();
    store
        .append(
            scope.clone(),
            write("a1", "t1", 1, Role::Assistant, "好", true),
        )
        .await
        .unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                shared: vec![SharedUpdate {
                    operation: agent_session_service::shared::Operation::Upsert,
                    category: "device_aliases".into(),
                    id: "".into(),
                    value: json!({"alias":"宝宝房","map":"次卧"}),
                    expected_revision: 0,
                }],
                memory_extracted: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .append(
            scope.clone(),
            write("u2", "t2", 0, Role::User, "工作间就是书房", false),
        )
        .await
        .unwrap();
    store
        .append(
            scope.clone(),
            write("a2", "t2", 1, Role::Assistant, "好", true),
        )
        .await
        .unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                shared: vec![SharedUpdate {
                    operation: agent_session_service::shared::Operation::Upsert,
                    category: "device_aliases".into(),
                    id: "".into(),
                    value: json!({"alias":"工作间","map":"书房"}),
                    expected_revision: 1,
                }],
                memory_extracted: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let values = store.shared(scope.clone()).await.unwrap();
    assert_eq!(values[0].value.as_array().unwrap().len(), 2);
    assert_eq!(values[0].value[0]["id"], "c0");
    assert_eq!(values[0].value[1]["id"], "c1");
    store
        .append(
            scope.clone(),
            write("u3", "t3", 0, Role::User, "以后宝宝房不再代表次卧", false),
        )
        .await
        .unwrap();
    store
        .append(
            scope.clone(),
            write("a3", "t3", 1, Role::Assistant, "好", true),
        )
        .await
        .unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                shared: vec![SharedUpdate {
                    operation: agent_session_service::shared::Operation::Delete,
                    category: "device_aliases".into(),
                    id: "c0".into(),
                    value: Value::Null,
                    expected_revision: 2,
                }],
                memory_extracted: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let values = store.shared(scope).await.unwrap();
    assert_eq!(values[0].value.as_array().unwrap().len(), 1);
    assert_eq!(values[0].value[0]["id"], "c1");
}

#[test]
fn update_without_id_infers_existing_item_by_category_identity() {
    let policy = Policy::defaults().unwrap();
    let cases = [
        (
            "以后宝宝房更改代表为主卧",
            SharedCategory {
                category: "device_aliases".into(),
                value: json!([{"id":"c0","alias":"宝宝房","map":"次卧"}]),
                revision: 1,
                updated_at_ms: 1,
            },
            json!({"operation":"update","category":"device_aliases","value":{"alias":"宝宝房","map":"主卧"},"evidence":"以后宝宝房更改代表为主卧"}),
        ),
        (
            "以后我说打开卧室灯光默认打开二楼的卧室灯",
            SharedCategory {
                category: "clarification_defaults".into(),
                value: json!([{"id":"c0","command":"打开卧室灯光","clarify":"一楼"}]),
                revision: 1,
                updated_at_ms: 1,
            },
            json!({"operation":"update","category":"clarification_defaults","value":{"command":"打开卧室灯光","clarify":"二楼"},"evidence":"以后我说打开卧室灯光默认打开二楼的卧室灯"}),
        ),
        (
            "以后音响音量默认调到40",
            SharedCategory {
                category: "volume_preference".into(),
                value: json!([{"id":"c0","defaultVolumeCap":"30"}]),
                revision: 1,
                updated_at_ms: 1,
            },
            json!({"operation":"update","category":"volume_preference","value":{"defaultVolumeCap":"40"},"evidence":"以后音响音量默认调到40"}),
        ),
        (
            "以后都使用中文回复我",
            SharedCategory {
                category: "locale_preference".into(),
                value: json!([{"id":"c0","locale":"en"}]),
                revision: 1,
                updated_at_ms: 1,
            },
            json!({"operation":"update","category":"locale_preference","value":{"locale":"zh-Hans"},"evidence":"以后都使用中文回复我"}),
        ),
    ];
    for (text, category, proposal) in cases {
        let update = admit_extraction(
            &state(text, vec![category]),
            json!({"shared":[proposal]}),
            &policy,
        )
        .unwrap();
        assert_eq!(update.shared[0].id, "c0");
        assert_eq!(
            update.shared[0].operation,
            agent_session_service::shared::Operation::Upsert
        );
    }
}

#[test]
fn explicit_forget_restores_omitted_evidence_and_maps_update_to_delete() {
    let policy = Policy::defaults().unwrap();
    let state = state(
        "取消默认音量设置",
        vec![SharedCategory {
            category: "volume_preference".into(),
            value: json!([{"id":"c0","defaultVolumeCap":"40"}]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    let update = admit_extraction(
        &state,
        json!({"shared":[{
            "operation":"update",
            "category":"volume_preference",
            "value":{"defaultVolumeCap":"40"},
            "id":"c0",
            "evidence":""
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(
        update.shared[0].operation,
        agent_session_service::shared::Operation::Delete
    );
    assert_eq!(update.shared[0].id, "c0");
}

#[test]
fn media_insert_targets_single_aggregate_and_preserves_independent_lists() {
    let policy = Policy::defaults().unwrap();
    let state = state(
        "我喜欢民谣",
        vec![SharedCategory {
            category: "media_preferences".into(),
            value: json!([{
                "id":"c0",
                "music_like":["摇滚"],
                "music_dislike":["周杰伦"],
                "video_like":["纪录片"],
                "video_dislike":[]
            }]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    let update = admit_extraction(
        &state,
        json!({"shared":[{
            "operation":"insert",
            "category":"media_preferences",
            "value":{"music_like":["民谣"]},
            "id":"",
            "evidence":"我喜欢民谣"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(update.shared[0].id, "c0");
    assert_eq!(
        update.shared[0].value,
        json!({
            "music_like":["摇滚","民谣"],
            "music_dislike":["周杰伦"],
            "video_like":["纪录片"],
            "video_dislike":[]
        })
    );
}

#[test]
fn model_extraction_from_hypothetical_questions_and_general_facts_is_rejected() {
    let policy = Policy::defaults().unwrap();
    let cases = [
        (
            "如果宝宝房就是次卧呢？",
            json!({"shared":[{"operation":"insert","category":"device_aliases","value":{"alias":"宝宝房","map":"次卧"},"id":"","evidence":"如果宝宝房就是次卧呢？"}]}),
        ),
        (
            "如果音量默认40呢？",
            json!({"shared":[{"operation":"insert","category":"volume_preference","value":{"defaultVolumeCap":"40"},"id":"","evidence":"如果音量默认40呢？"}]}),
        ),
        (
            "我平时说中文",
            json!({"shared":[{"operation":"insert","category":"locale_preference","value":{"locale":"zh-Hans"},"id":"","evidence":"我平时说中文"}]}),
        ),
        (
            "中文是中国的语言",
            json!({"shared":[{"operation":"insert","category":"locale_preference","value":{"locale":"zh-Hans"},"id":"","evidence":"中文是中国的语言"}]}),
        ),
        (
            "为什么回复这么长？",
            json!({"shared":[{"operation":"insert","category":"reply_preferences","value":{"text":"回复简洁"},"id":"","evidence":"为什么回复这么长？"}]}),
        ),
        (
            "这句回复是中文",
            json!({"shared":[{"operation":"insert","category":"locale_preference","value":{"locale":"zh-Hans"},"id":"","evidence":"这句回复是中文"}]}),
        ),
        (
            "我可以要求简洁吗？",
            json!({"shared":[{"operation":"insert","category":"reply_preferences","value":{"text":"回复简洁"},"id":"","evidence":"我可以要求简洁吗？"}]}),
        ),
        (
            "卧室灯应该默认开哪一盏？",
            json!({"shared":[{"operation":"insert","category":"clarification_defaults","value":{"command":"打开卧室灯","clarify":"主灯"},"id":"","evidence":"卧室灯应该默认开哪一盏？"}]}),
        ),
        (
            "音量现在是30吗？",
            json!({"shared":[{"operation":"insert","category":"volume_preference","value":{"defaultVolumeCap":"30"},"id":"","evidence":"音量现在是30吗？"}]}),
        ),
    ];
    for (text, output) in cases {
        assert!(policy.eligible_upserts(&[text]).is_empty(), "{text}");
        // If a caller bypasses preflight, admission must still never return a
        // persisted mutation for the rejected model proposal.
        if let Ok(update) = admit_extraction(&state(text, vec![]), output, &policy) {
            assert!(update.shared.is_empty(), "{text}");
            assert!(!update.memory_extracted, "{text}");
        }
    }
}

#[test]
fn public_preflight_keeps_a_valid_clause_next_to_a_question() {
    let policy = Policy::defaults().unwrap();
    for text in ["音量是多少？以后默认音量25", "以后默认音量25；音量是多少？"]
    {
        assert!(
            policy
                .eligible_upserts(&[text])
                .contains(&"volume_preference"),
            "{text}"
        );
    }
}

#[test]
fn public_preflight_covers_every_expected_category_in_the_120_case_contract() {
    let policy = Policy::defaults().unwrap();
    let fixture = include_str!("../evaluation/public_memory_120.jsonl");
    for line in fixture.lines().filter(|line| !line.trim().is_empty()) {
        let case: Value = serde_json::from_str(line).unwrap();
        let message = case["input"]["messages"][0]["content"].as_str().unwrap();
        let eligible = policy.eligible_upserts(&[message]);
        let operations = case["expected"]["operations"].as_array().unwrap();
        if operations.is_empty() {
            assert!(
                eligible.is_empty(),
                "{} invalid input reached model categories: {eligible:?}",
                case["id"]
            );
        }
        for operation in operations {
            let category = operation["category"].as_str().unwrap();
            assert!(
                eligible.contains(&category),
                "{} preflight missed {category}: {eligible:?}",
                case["id"]
            );
        }
    }
}

#[test]
fn formal_admission_accepts_media_negative_without_generic_media_noun() {
    let policy = Policy::defaults().unwrap();
    let state = state(
        "我不喜欢陈奕迅了",
        vec![SharedCategory {
            category: "media_preferences".into(),
            value: json!([{
                "id":"c0","music_like":[],"music_dislike":["旧偏好"],
                "video_like":[],"video_dislike":[]
            }]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    let update = admit_extraction(
        &state,
        json!({"shared":[{
            "operation":"update","category":"media_preferences",
            "value":{"music_like":[],"music_dislike":["陈奕迅"],"video_like":[],"video_dislike":[]},
            "id":"c0","evidence":"我不喜欢陈奕迅了"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(update.shared[0].value["music_dislike"], json!(["陈奕迅"]));
}

#[test]
fn formal_admission_treats_not_exceed_cap_as_positive_constraint() {
    let policy = Policy::defaults().unwrap();
    let update = admit_extraction(
        &state("以后声音最大不要超过60", vec![]),
        json!({"shared":[{
            "operation":"insert","category":"volume_preference",
            "value":{"defaultVolumeCap":"60"},"id":"",
            "evidence":"以后声音最大不要超过60"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(update.shared[0].value["defaultVolumeCap"], "60");
}

#[test]
fn formal_admission_preserves_independent_media_lists_when_adding_dislike() {
    let policy = Policy::defaults().unwrap();
    let state = state(
        "以后不要推荐喜剧片",
        vec![SharedCategory {
            category: "media_preferences".into(),
            value: json!([{
                "id":"c0","music_like":[],"music_dislike":["旧偏好"],
                "video_like":[],"video_dislike":["旧视频"]
            }]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    let update = admit_extraction(
        &state,
        json!({"shared":[{
            "operation":"update","category":"media_preferences",
            "value":{"music_like":[],"music_dislike":["旧偏好"],"video_like":[],"video_dislike":["喜剧片"]},
            "id":"c0","evidence":"以后不要推荐喜剧片"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(update.shared[0].value["music_dislike"], json!(["旧偏好"]));
    assert_eq!(update.shared[0].value["video_dislike"], json!(["喜剧片"]));
}

#[test]
fn invalid_candidate_is_skipped_when_same_turn_has_a_valid_public_change() {
    let policy = Policy::defaults().unwrap();
    let state = state("打开客厅灯；以后音响音量默认30", vec![]);
    let update = admit_extraction(
        &state,
        json!({"shared":[
            {
                "operation":"insert","category":"clarification_defaults",
                "value":{"command":"打开客厅灯","clarify":""},"id":"",
                "evidence":"打开客厅灯"
            },
            {
                "operation":"insert","category":"volume_preference",
                "value":{"defaultVolumeCap":"30"},"id":"",
                "evidence":"以后音响音量默认30"
            }
        ]}),
        &policy,
    )
    .unwrap();
    assert_eq!(update.shared.len(), 1);
    assert_eq!(update.shared[0].category, "volume_preference");
}

#[test]
fn no_need_default_expression_is_an_asserted_public_forget() {
    let policy = Policy::defaults().unwrap();
    let state = state(
        "以后设置影院模式不需要默认关闭窗帘",
        vec![SharedCategory {
            category: "clarification_defaults".into(),
            value: json!([{"id":"c0","command":"设置影院模式","clarify":"关闭窗帘"}]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    let update = admit_extraction(
        &state,
        json!({"shared":[{
            "operation":"update",
            "category":"clarification_defaults",
            "value":{"command":"设置影院模式","clarify":""},
            "id":"c0",
            "evidence":"以后设置影院模式不需要默认关闭窗帘"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(
        update.shared[0].operation,
        agent_session_service::shared::Operation::Delete
    );
}
