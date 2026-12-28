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
                 _final_message: bool| MessageInput {
        message_id: message_id.into(),
        turn_id: turn_id.into(),
        ordinal,
        role,
        content: content.into(),
        lang: "zh-Hans".into(),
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
        "以后多给我放民谣音乐",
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
            "evidence":"以后多给我放民谣音乐"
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
fn formal_admission_distinguishes_device_media_preference_from_personal_taste() {
    let policy = Policy::defaults().unwrap();
    for taste in [
        "我不喜欢陈奕迅了",
        "我不喜欢周杰伦的歌",
        "我挺喜欢听爵士乐",
        "我不喜欢吃香菜，也不爱喝碳酸饮料",
        "我不喜欢红色了，现在更偏好浅蓝色",
        "公司同事平时都叫我老林",
        "我的工位就是三楼靠窗那个位置",
    ] {
        assert!(
            policy.eligible_upserts(&[taste]).is_empty(),
            "personal taste or non-device fact must not trigger public categories: `{taste}`"
        );
    }
    let state = state(
        "以后不要给我推陈奕迅的歌了",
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
            "id":"c0","evidence":"以后不要给我推陈奕迅的歌了"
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

#[tokio::test]
async fn media_preferences_polarity_flip_resolves_conflict_on_write_and_recall_by_create_time() {
    let policy = Policy::defaults().unwrap();
    let existing = vec![SharedCategory {
        category: "media_preferences".into(),
        value: json!([{
            "id": "c0",
            "music_like": ["周杰伦", "民谣"],
            "music_dislike": [],
            "video_like": ["纪录片"],
            "video_dislike": []
        }]),
        revision: 1,
        updated_at_ms: 1000,
    }];
    let st = state("以后不要再给我放周杰伦的歌了", existing);
    let update = admit_extraction(
        &st,
        json!({"shared":[{
            "operation": "insert",
            "category": "media_preferences",
            "value": {
                "music_like": [],
                "music_dislike": ["周杰伦"],
                "video_like": [],
                "video_dislike": []
            },
            "evidence": "以后不要再给我放周杰伦的歌了"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(update.shared.len(), 1);
    assert_eq!(update.shared[0].value["music_like"], json!(["民谣"]));
    assert_eq!(update.shared[0].value["music_dislike"], json!(["周杰伦"]));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("media_conflict.db");
    let store = agent_session_service::store::Store::open(&path)
        .await
        .unwrap();
    let scope = Scope {
        owner_id: "owner".into(),
        home_id: "home".into(),
        thread_id: "t".into(),
        agent_id: DEFAULT_PUBLIC_AGENT.into(),
    };
    store
        .append(
            scope.clone(),
            MessageInput {
                message_id: "m1".into(),
                turn_id: "t1".into(),
                ordinal: 0,
                role: Role::User,
                content: "我喜欢听歌".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms) VALUES('owner','home','media_preferences',2,2000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms)
             VALUES('owner','home','c0','media_preferences','{\"music_like\":[\"周杰伦\",\"爵士\"],\"music_dislike\":[\"重金属\"],\"video_like\":[],\"video_dislike\":[]}','2026/12/01',1,1000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms)
             VALUES('owner','home','c1','media_preferences','{\"music_like\":[\"重金属\"],\"music_dislike\":[\"周杰伦\"],\"video_like\":[],\"video_dislike\":[]}','2026/12/05',2,2000)",
            [],
        )
        .unwrap();
    }
    struct UnusedModel;
    #[async_trait::async_trait]
    impl agent_session_service::model::Model for UnusedModel {
        async fn complete(
            &self,
            _: &str,
            _: Value,
            _: std::time::Duration,
        ) -> agent_session_service::error::Result<Value> {
            unreachable!()
        }
    }
    let recall = agent_session_service::recall::Recall::new(
        store,
        std::sync::Arc::new(UnusedModel),
        agent_session_service::recall::RecallConfig::default(),
    )
    .unwrap();
    let got = recall.shared_memory(scope, "播放音乐").await.unwrap();
    let media = &got["memories"]["media_preferences"];
    assert_eq!(media["music_like"], json!(["爵士", "重金属"]));
    assert_eq!(media["music_dislike"], json!(["周杰伦"]));
}

#[tokio::test]
async fn media_preferences_cross_row_pruning_and_same_day_recency_ordering() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("media_multirow.db");
    let store = agent_session_service::store::Store::open(&path)
        .await
        .unwrap();
    let scope = Scope {
        owner_id: "owner".into(),
        home_id: "home".into(),
        thread_id: "t".into(),
        agent_id: DEFAULT_PUBLIC_AGENT.into(),
    };
    store
        .append(
            scope.clone(),
            MessageInput {
                message_id: "m1".into(),
                turn_id: "t1".into(),
                ordinal: 0,
                role: Role::User,
                content: "以后不要再给我放周杰伦的歌了".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms) VALUES('owner','home','media_preferences',2,2000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms)
             VALUES('owner','home','c9','media_preferences','{\"music_like\":[\"周杰伦\",\"民谣\"],\"music_dislike\":[\"摇滚\"],\"video_like\":[],\"video_dislike\":[]}','2026/12/09',1,2000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms)
             VALUES('owner','home','c10','media_preferences','{\"music_like\":[\"摇滚\"],\"music_dislike\":[],\"video_like\":[],\"video_dislike\":[]}','2026/12/09',2,2000)",
            [],
        )
        .unwrap();
    }
    struct UnusedModel;
    #[async_trait::async_trait]
    impl agent_session_service::model::Model for UnusedModel {
        async fn complete(
            &self,
            _: &str,
            _: Value,
            _: std::time::Duration,
        ) -> agent_session_service::error::Result<Value> {
            unreachable!()
        }
    }
    let recall = agent_session_service::recall::Recall::new(
        store.clone(),
        std::sync::Arc::new(UnusedModel),
        agent_session_service::recall::RecallConfig::default(),
    )
    .unwrap();
    let before = recall
        .shared_memory(scope.clone(), "播放歌曲")
        .await
        .unwrap();
    assert_eq!(
        before["memories"]["media_preferences"]["music_like"],
        json!(["周杰伦", "民谣", "摇滚"])
    );
    assert_eq!(
        before["memories"]["media_preferences"]["music_dislike"],
        json!([])
    );

    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    let policy = Policy::defaults().unwrap();
    let update = admit_extraction(
        &job,
        json!({"shared":[{
            "operation": "insert",
            "category": "media_preferences",
            "value": {
                "music_like": [],
                "music_dislike": ["周杰伦"],
                "video_like": [],
                "video_dislike": []
            },
            "evidence": "以后不要再给我放周杰伦的歌了"
        }]}),
        &policy,
    )
    .unwrap();
    store.finish_job(job, update).await.unwrap();

    let rows = store.shared(scope.clone()).await.unwrap();
    let media_rows = rows
        .iter()
        .find(|c| c.category == "media_preferences")
        .unwrap()
        .value
        .as_array()
        .unwrap();
    let c9 = media_rows.iter().find(|r| r["id"] == "c9").unwrap();
    assert_eq!(
        c9["music_like"],
        json!(["民谣"]),
        "conflicting item must be pruned from other stored media_preferences rows"
    );
    let after = recall.shared_memory(scope.clone(), "播放歌曲").await.unwrap();
    assert_eq!(
        after["memories"]["media_preferences"]["music_like"],
        json!(["民谣", "摇滚"])
    );
    assert_eq!(
        after["memories"]["media_preferences"]["music_dislike"],
        json!(["周杰伦"])
    );

    store
        .append(
            scope.clone(),
            MessageInput {
                message_id: "m2".into(),
                turn_id: "t2".into(),
                ordinal: 0,
                role: Role::User,
                content: "以后看视频多给我推摇滚纪录片".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    let job2 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update2 = admit_extraction(
        &job2,
        json!({"shared":[{
            "operation": "update",
            "id": "c9",
            "category": "media_preferences",
            "value": {
                "music_like": ["民谣"],
                "music_dislike": ["摇滚"],
                "video_like": ["摇滚纪录片"],
                "video_dislike": []
            },
            "evidence": "以后看视频多给我推摇滚纪录片"
        }]}),
        &policy,
    )
    .unwrap();
    store.finish_job(job2, update2).await.unwrap();
    let rows2 = store.shared(scope.clone()).await.unwrap();
    let media_rows2 = rows2
        .iter()
        .find(|c| c.category == "media_preferences")
        .unwrap()
        .value
        .as_array()
        .unwrap();
    let c10 = media_rows2.iter().find(|r| r["id"] == "c10").unwrap();
    assert_eq!(
        c10["music_like"],
        json!(["摇滚"]),
        "untouched carried-over dislike on older row must NOT delete newer row's preference"
    );
    let after_video_update = recall
        .shared_memory(scope.clone(), "播放歌曲")
        .await
        .unwrap();
    assert_eq!(
        after_video_update["memories"]["media_preferences"]["music_like"],
        json!(["摇滚", "民谣"])
    );
    assert_eq!(
        after_video_update["memories"]["media_preferences"]["music_dislike"],
        json!(["周杰伦"])
    );
    assert_eq!(
        after_video_update["memories"]["media_preferences"]["video_like"],
        json!(["摇滚纪录片"])
    );

    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE shared_memories
             SET value_json='{\"music_like\":[\"民谣\"],\"music_dislike\":[\"摇滚\"],\"video_like\":[],\"video_dislike\":[]}',
                 create_time='2026/12/09', updated_at_ms=2000
             WHERE owner_id='owner' AND home_id='home' AND category='media_preferences' AND id='c9'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE shared_memories
             SET value_json='{\"music_like\":[\"摇滚\"],\"music_dislike\":[],\"video_like\":[],\"video_dislike\":[]}',
                 create_time='2026/12/09', updated_at_ms=2500
             WHERE owner_id='owner' AND home_id='home' AND category='media_preferences' AND id='c10'",
            [],
        )
        .unwrap();
    }
    store
        .append(
            scope.clone(),
            MessageInput {
                message_id: "m3".into(),
                turn_id: "t3".into(),
                ordinal: 0,
                role: Role::User,
                content: "以后看视频多推摇滚纪录片，但放歌别给我放摇滚".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    let job3 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update3 = admit_extraction(
        &job3,
        json!({"shared":[{
            "operation": "update",
            "id": "c9",
            "category": "media_preferences",
            "value": {
                "music_like": ["民谣"],
                "music_dislike": ["摇滚"],
                "video_like": ["摇滚纪录片"],
                "video_dislike": []
            },
            "evidence": "以后看视频多推摇滚纪录片，但放歌别给我放摇滚"
        }]}),
        &policy,
    )
    .unwrap();
    store.finish_job(job3, update3).await.unwrap();
    let rows3 = store.shared(scope.clone()).await.unwrap();
    let media_rows3 = rows3
        .iter()
        .find(|c| c.category == "media_preferences")
        .unwrap()
        .value
        .as_array()
        .unwrap();
    assert!(
        media_rows3.iter().find(|r| r["id"] == "c10").is_none(),
        "empty c10 row must be pruned after explicit dual-clause re-assertion of music_dislike"
    );
    let after_dual = recall.shared_memory(scope, "播放歌曲").await.unwrap();
    assert_eq!(
        after_dual["memories"]["media_preferences"]["music_like"],
        json!(["民谣"])
    );
    assert_eq!(
        after_dual["memories"]["media_preferences"]["music_dislike"],
        json!(["周杰伦", "摇滚"])
    );
    assert_eq!(
        after_dual["memories"]["media_preferences"]["video_like"],
        json!(["摇滚纪录片"])
    );
}

#[test]
fn empty_array_followed_by_insert_preserves_existing_public_item_and_allocates_next_id() {
    let snap = state(
        "以后回复简洁一点，以后回答用列表格式",
        vec![SharedCategory {
            category: "reply_preferences".into(),
            value: json!([{"id":"c0","text":"回复尽量简洁","create_time":"2026/12/01"}]),
            revision: 1,
            updated_at_ms: 10,
        }],
    );
    let policy = Policy::defaults().unwrap();
    let update = admit_extraction(
        &snap,
        json!({"shared":[
            {
                "operation": "upsert",
                "category": "reply_preferences",
                "value": [],
                "evidence": "以后回复简洁一点"
            },
            {
                "operation": "insert",
                "category": "reply_preferences",
                "value": {"text": "用列表格式回答"},
                "evidence": "以后回答用列表格式"
            }
        ]}),
        &policy,
    )
    .unwrap();
    assert!(update.memory_extracted);
    assert_eq!(update.shared.len(), 1);
    assert_eq!(update.shared[0].id, "c1");
    assert_eq!(update.shared[0].value["text"], "用列表格式回答");

    let empty_only = admit_extraction(
        &snap,
        json!({"shared":[
            {
                "operation": "upsert",
                "category": "reply_preferences",
                "value": [],
                "evidence": "以后回复简洁一点"
            }
        ]}),
        &policy,
    )
    .unwrap();
    assert!(!empty_only.memory_extracted);
    assert!(empty_only.shared.is_empty());
}

#[test]
fn public_ambiguous_deletes_and_natural_phrasings_pass_preflight_and_admission() {
    let policy = Policy::defaults().unwrap();
    for (text, category) in [
        ("以后别再把南卧叫宝宝房了，这个称呼不用了", "device_aliases"),
        ("音箱音量上限先取消吧，不用再帮我限着了", "volume_preference"),
        ("还是换回中文跟我说话吧，英文听着费劲", "locale_preference"),
        ("最近对轻音乐有点听腻了，先少推点", "media_preferences"),
        ("以后说开灯还是先问我吧，别直接默认开哪盏", "clarification_defaults"),
        ("以后不用每次都按列表回复了，自然点就行", "reply_preferences"),
    ] {
        let eligible = policy.eligible_upserts(&[text]);
        assert!(
            eligible.contains(&category),
            "{text} missed {category}: {eligible:?}"
        );
    }

    let alias_state = state(
        "以后别再把南卧叫宝宝房了，这个称呼不用了",
        vec![SharedCategory {
            category: "device_aliases".into(),
            value: json!([{"id":"c0","alias":"宝宝房","map":"南卧"}]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    let alias_del = admit_extraction(
        &alias_state,
        json!({"shared":[{
            "operation":"delete",
            "category":"device_aliases",
            "id":"c0",
            "value":{},
            "evidence":"以后别再把南卧叫宝宝房了"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(
        alias_del.shared[0].operation,
        agent_session_service::shared::Operation::Delete
    );
    assert_eq!(alias_del.shared[0].id, "c0");

    let negated_state = state(
        "千万别删掉宝宝房的别名",
        vec![SharedCategory {
            category: "device_aliases".into(),
            value: json!([{"id":"c0","alias":"宝宝房","map":"南卧"}]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    let negated_del = admit_extraction(
        &negated_state,
        json!({"shared":[{
            "operation":"delete",
            "category":"device_aliases",
            "id":"c0",
            "value":{},
            "evidence":"宝宝房的别名"
        }]}),
        &policy,
    )
    .unwrap();
    assert!(negated_del.shared.is_empty());

    let media_state = state(
        "最近对轻音乐有点听腻了，先少推点",
        vec![SharedCategory {
            category: "media_preferences".into(),
            value: json!([{
                "id":"c0",
                "music_like":["轻音乐","民谣"],
                "music_dislike":[],
                "video_like":[],
                "video_dislike":[]
            }]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    let media_upd = admit_extraction(
        &media_state,
        json!({"shared":[{
            "operation":"update",
            "category":"media_preferences",
            "id":"c0",
            "value":{
                "music_like":["民谣"],
                "music_dislike":["轻音乐"],
                "video_like":[],
                "video_dislike":[]
            },
            "evidence":"最近对轻音乐有点听腻了，先少推点"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(media_upd.shared[0].value["music_like"], json!(["民谣"]));
    assert_eq!(media_upd.shared[0].value["music_dislike"], json!(["轻音乐"]));
}

#[tokio::test]
async fn public_extraction_selects_existing_shared_on_demand_by_eligible_and_bm25() {
    use agent_session_service::lifecycle::{Maintenance, MaintenanceConfig};
    use std::sync::{Arc, Mutex};

    struct CaptureModel {
        inputs: Mutex<Vec<Value>>,
        reply: Value,
    }
    #[async_trait::async_trait]
    impl agent_session_service::model::Model for CaptureModel {
        async fn complete(
            &self,
            task: &str,
            input: Value,
            _: std::time::Duration,
        ) -> agent_session_service::error::Result<Value> {
            assert_eq!(task, "extract_public_memory");
            self.inputs.lock().unwrap().push(input);
            Ok(self.reply.clone())
        }
    }

    let mut aliases = Vec::new();
    for i in 0..30 {
        aliases.push(json!({
            "id": format!("c{i}"),
            "alias": format!("备用区域{i}"),
            "map": format!("房间设备{i}")
        }));
    }
    aliases[17] = json!({"id": "c17", "alias": "阅读角灯", "map": "阳台落地灯"});

    let mut clarifies = Vec::new();
    for i in 0..6 {
        clarifies.push(json!({
            "id": format!("c{i}"),
            "command": format!("打开区域{i}灯"),
            "clarify": format!("区域{i}主灯")
        }));
    }

    let full_shared = vec![
        SharedCategory {
            category: "device_aliases".into(),
            value: Value::Array(aliases),
            revision: 1,
            updated_at_ms: 1000,
        },
        SharedCategory {
            category: "clarification_defaults".into(),
            value: Value::Array(clarifies),
            revision: 1,
            updated_at_ms: 1000,
        },
        SharedCategory {
            category: "media_preferences".into(),
            value: json!([{"id":"c0","music_like":["爵士"],"music_dislike":[],"video_like":[],"video_dislike":[]}]),
            revision: 1,
            updated_at_ms: 1000,
        },
        SharedCategory {
            category: "volume_preference".into(),
            value: json!([{"id":"c0","defaultVolumeCap":"50"}]),
            revision: 1,
            updated_at_ms: 1000,
        },
        SharedCategory {
            category: "locale_preference".into(),
            value: json!([{"id":"c0","locale":"zh-Hans"}]),
            revision: 1,
            updated_at_ms: 1000,
        },
        SharedCategory {
            category: "reply_preferences".into(),
            value: json!([{"id":"c0","text":"回复简短直接"}]),
            revision: 1,
            updated_at_ms: 1000,
        },
    ];

    let store = agent_session_service::store::Store::open(":memory:").await.unwrap();
    let vol_model = Arc::new(CaptureModel {
        inputs: Mutex::new(vec![]),
        reply: json!({"shared":[{"operation":"update","category":"volume_preference","id":"c0","value":{"defaultVolumeCap":"35"},"evidence":"以后音箱音量上限别超过35"}]}),
    });
    let worker = Maintenance {
        store: store.clone(),
        model: vol_model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(tokio::sync::Notify::new()),
    };
    let vol_snap = state("以后音箱音量上限别超过35", full_shared.clone());
    let vol_upd = worker.process(&vol_snap).await.unwrap();
    assert_eq!(vol_upd.shared.len(), 1);
    assert_eq!(vol_upd.shared[0].value["defaultVolumeCap"], "35");
    {
        let captured = vol_model.inputs.lock().unwrap();
        assert_eq!(captured.len(), 1);
        let sent = captured[0]["existing_shared"].as_array().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["category"], "volume_preference");
    }

    let alias_model = Arc::new(CaptureModel {
        inputs: Mutex::new(vec![]),
        reply: json!({"shared":[{"operation":"update","category":"device_aliases","id":"c17","value":{"alias":"阅读角灯","map":"书房落地灯"},"evidence":"把阅读角灯改为书房落地灯"}]}),
    });
    let alias_worker = Maintenance {
        store,
        model: alias_model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(tokio::sync::Notify::new()),
    };
    let alias_snap = state("把阅读角灯改为书房落地灯", full_shared);
    let alias_upd = alias_worker.process(&alias_snap).await.unwrap();
    assert_eq!(alias_upd.shared.len(), 1);
    assert_eq!(alias_upd.shared[0].id, "c17");
    let captured = alias_model.inputs.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let sent = captured[0]["existing_shared"].as_array().unwrap();
    assert!(!sent.is_empty() && sent.len() <= 8);
    assert_eq!(sent[0]["category"], "device_aliases");
    assert_eq!(sent[0]["id"], "c17");
}

#[test]
fn public_preflight_personal_taste_vs_device_execution_pairs() {
    let policy = Policy::defaults().unwrap();
    let pairs: &[(&str, &str, &str)] = &[
        ("我不喜欢周杰伦的歌", "以后不要给我推周杰伦的歌", "media_preferences"),
        ("我挺喜欢听爵士乐", "以后音箱放音乐多给我放爵士乐", "media_preferences"),
        ("我不喜欢恐怖片", "以后看电影别给我推荐恐怖片", "media_preferences"),
        ("我不喜欢太吵的声音", "以后音箱音量上限别超过35", "volume_preference"),
        ("公司同事平时都叫我老林", "以后你直接称呼我老林", "reply_preferences"),
        ("我的工位就是三楼靠窗那个位置", "把南侧次卧叫做书房", "device_aliases"),
        ("I hate jazz music", "Never play jazz music on the speaker", "media_preferences"),
        ("I really love documentaries", "Recommend more documentaries when I watch videos", "media_preferences"),
        ("Colleagues at work call me Owen", "From now on call me Owen", "reply_preferences"),
        ("I switched to oat milk", "Switch our conversation language to German", "locale_preference"),
        ("Ich mag keinen Heavy Metal", "Spiel bitte kein Heavy Metal ab", "media_preferences"),
        ("Mi piace la musica jazz", "Quando metti musica riproduci più jazz", "media_preferences"),
        ("Je n'aime pas le heavy metal", "Évite le heavy metal quand tu joues de la musique", "media_preferences"),
        ("No me gusta el heavy metal", "Evita el heavy metal cuando pongas música", "media_preferences"),
    ];
    for &(taste, device_pref, expected_cat) in pairs {
        let taste_cats = policy.eligible_upserts(&[taste]);
        assert!(
            taste_cats.is_empty(),
            "personal taste `{taste}` must be skipped, got {taste_cats:?}"
        );
        let device_cats = policy.eligible_upserts(&[device_pref]);
        assert_eq!(
            device_cats,
            vec![expected_cat],
            "device preference `{device_pref}` must target exact category `{expected_cat}`, got {device_cats:?}"
        );
    }
}

#[test]
fn device_alias_direction_guard_fixes_reversed_forward_and_reverse_proposals() {
    let policy = Policy::defaults().unwrap();
    let insert_cases: &[(&str, &str, &str, &str, &str)] = &[
        (
            "宝宝房就是儿童房",
            "儿童房",
            "宝宝房",
            "宝宝房",
            "儿童房",
        ),
        (
            "宝宝房就是儿童房",
            "宝宝房",
            "儿童房",
            "宝宝房",
            "儿童房",
        ),
        (
            "把音乐角映射成客厅东侧音响区",
            "客厅东侧音响区",
            "音乐角",
            "音乐角",
            "客厅东侧音响区",
        ),
        (
            "以后宝宝房代表二楼南侧次卧",
            "二楼南侧次卧",
            "宝宝房",
            "宝宝房",
            "二楼南侧次卧",
        ),
        (
            "别名设置里宝宝房对应二楼南侧次卧",
            "二楼南侧次卧",
            "宝宝房",
            "宝宝房",
            "二楼南侧次卧",
        ),
        (
            "把阳光房的灯叫做星空灯",
            "阳光房的灯",
            "星空灯",
            "星空灯",
            "阳光房的灯",
        ),
        (
            "把阳光房的灯叫做星空灯",
            "星空灯",
            "阳光房的灯",
            "星空灯",
            "阳光房的灯",
        ),
        (
            "把阁楼书房起个别名叫影音角吧",
            "阁楼书房",
            "影音角",
            "影音角",
            "阁楼书房",
        ),
        (
            "以后把次卧叫宝宝房",
            "次卧",
            "宝宝房",
            "宝宝房",
            "次卧",
        ),
        (
            "Media Corner now refers to the basement lounge",
            "basement lounge",
            "Media Corner",
            "Media Corner",
            "basement lounge",
        ),
        (
            "Call the attic study Media Corner",
            "attic study",
            "Media Corner",
            "Media Corner",
            "attic study",
        ),
        (
            "Also bezeichnet Medienecke nun den Kellerraum",
            "Kellerraum",
            "Medienecke",
            "Medienecke",
            "Kellerraum",
        ),
        (
            "Nenne das Arbeitszimmer im Dachgeschoss ab sofort Medienecke",
            "Arbeitszimmer im Dachgeschoss",
            "Medienecke",
            "Medienecke",
            "Arbeitszimmer im Dachgeschoss",
        ),
        (
            "Angolo Media indica il salotto nel seminterrato",
            "salotto nel seminterrato",
            "Angolo Media",
            "Angolo Media",
            "salotto nel seminterrato",
        ),
        (
            "Chiama lo studio in mansarda Angolo Media",
            "studio in mansarda",
            "Angolo Media",
            "Angolo Media",
            "studio in mansarda",
        ),
        (
            "Coin Média désigne le salon du sous-sol",
            "salon du sous-sol",
            "Coin Média",
            "Coin Média",
            "salon du sous-sol",
        ),
        (
            "Appelle désormais le bureau sous les combles Coin Média",
            "bureau sous les combles",
            "Coin Média",
            "Coin Média",
            "bureau sous les combles",
        ),
        (
            "Rincón Media se refiere al salón del sótano",
            "salón del sótano",
            "Rincón Media",
            "Rincón Media",
            "salón del sótano",
        ),
        (
            "Llama al despacho del ático Rincón Media",
            "despacho del ático",
            "Rincón Media",
            "Rincón Media",
            "despacho del ático",
        ),
        (
            "把南边有大窗户的那间叫做花房",
            "花房",
            "南侧阳光房",
            "花房",
            "南侧阳光房",
        ),
    ];
    for &(utterance, raw_alias, raw_map, want_alias, want_map) in insert_cases {
        let upd = admit_extraction(
            &state(utterance, vec![]),
            json!({"shared":[{
                "operation":"insert",
                "category":"device_aliases",
                "id":"",
                "value":{"alias":raw_alias,"map":raw_map},
                "evidence":utterance
            }]}),
            &policy,
        )
        .unwrap();
        assert_eq!(upd.shared.len(), 1, "{utterance}");
        assert_eq!(upd.shared[0].value["alias"], want_alias, "{utterance}");
        assert_eq!(upd.shared[0].value["map"], want_map, "{utterance}");
    }

    let keep_existing_snap = state(
        "以后老人房改称为一楼西卧室",
        vec![SharedCategory {
            category: "device_aliases".into(),
            value: json!([{"id":"c0","alias":"老人房","map":"二楼旧房间"}]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    let keep_upd = admit_extraction(
        &keep_existing_snap,
        json!({"shared":[{
            "operation":"update",
            "category":"device_aliases",
            "id":"c0",
            "value":{"alias":"老人房","map":"一楼西卧室"},
            "evidence":"以后老人房改称为一楼西卧室"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(keep_upd.shared[0].id, "c0");
    assert_eq!(keep_upd.shared[0].value["alias"], "老人房");
    assert_eq!(keep_upd.shared[0].value["map"], "一楼西卧室");

    let reversed_update_snap = state(
        "现在影音角改指地下室影音室",
        vec![SharedCategory {
            category: "device_aliases".into(),
            value: json!([{"id":"c0","alias":"影音角","map":"阁楼书房"}]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    let reversed_upd = admit_extraction(
        &reversed_update_snap,
        json!({"shared":[{
            "operation":"update",
            "category":"device_aliases",
            "id":"",
            "value":{"alias":"地下室影音室","map":"影音角"},
            "evidence":"现在影音角改指地下室影音室"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(reversed_upd.shared[0].id, "c0");
    assert_eq!(reversed_upd.shared[0].value["alias"], "影音角");
    assert_eq!(reversed_upd.shared[0].value["map"], "地下室影音室");

    let rename_existing_snap = state(
        "以后把宝宝房改叫儿童房",
        vec![SharedCategory {
            category: "device_aliases".into(),
            value: json!([{"id":"c0","alias":"宝宝房","map":"次卧"}]),
            revision: 1,
            updated_at_ms: 1,
        }],
    );
    let rename_upd = admit_extraction(
        &rename_existing_snap,
        json!({"shared":[{
            "operation":"insert",
            "category":"device_aliases",
            "id":"",
            "value":{"alias":"儿童房","map":"宝宝房"},
            "evidence":"以后把宝宝房改叫儿童房"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(rename_upd.shared[0].value["alias"], "儿童房");
    assert_eq!(rename_upd.shared[0].value["map"], "宝宝房");
}

#[test]
fn unpunctuated_asr_mixed_public_prefilter_and_admit_preserve_precision_and_recall() {
    let policy = Policy::defaults().unwrap();
    let must_pass: &[(&str, &str)] = &[
        ("哈喽晚上好啊以后音响默认最大音量别超过38行吗", "volume_preference"),
        ("以后都用中文跟我聊吧对了明天会降温吗", "locale_preference"),
        ("以后回复我简短一点好吗", "reply_preferences"),
        ("以后把书房落地灯叫阅读灯好吗", "device_aliases"),
        ("以后我说开灯先问我一下行吗", "clarification_defaults"),
        ("以后音量默认上限别超过38好不好呀", "volume_preference"),
        ("以后回复简短一点顺便问下明天会降温吗", "reply_preferences"),
        ("hallo guten Abend stelle das Standardlautstärkelimit dauerhaft auf 38", "volume_preference"),
        ("hey good evening call me Sam from now on", "reply_preferences"),
        ("Always talk to me in English from now on by the way will it rain tomorrow?", "locale_preference"),
        ("Sprich ab jetzt immer Deutsch mit mir übrigens regnet es morgen?", "locale_preference"),
        ("Parle-moi toujours en français désormais au fait il va pleuvoir demain ?", "locale_preference"),
        ("Rispondimi sempre in italiano d'ora in poi a proposito domani piove?", "locale_preference"),
        ("Háblame siempre en español a partir de ahora por cierto lloverá mañana?", "locale_preference"),
    ];
    for &(utterance, expected_cat) in must_pass {
        let cats = policy.eligible_upserts(&[utterance]);
        assert_eq!(
            cats,
            vec![expected_cat],
            "unpunctuated ASR utterance `{utterance}` must match exact category `{expected_cat}`, got {cats:?}"
        );
    }

    let must_block: &[&str] = &[
        "今天天气好吗",
        "今天你好吗",
        "现在这个音量上限还好吗",
        "现在默认音量上限是38吗",
        "你觉得把音量上限设成38好吗",
        "把客厅音量调到80行吗",
        "明天去公园行吗",
        "如果以后音响最大音量别超过38行吗",
        "能否把默认音量上限设为38好吗",
        "要不要把默认音量上限设成38行吗",
        "为什么默认音量上限是38好吗",
        "这样用默认模式好吗",
        "他说“对了以后把默认音量上限设成30”",
        "He said \"by the way set the default volume cap to 30\"",
        "假设把次卧叫宝宝房好吗",
        "客厅主灯和射灯是同一个回路吗？",
        "把次卧叫宝宝房，是吗？",
        "现在默认音量是30，对吗？",
        "例如，以后音量上限设成30",
        "他说，以后音量上限设成30",
        "宽带后台密码是Xy9988对了以后音箱音量上限别超过35",
        "The router password is Xy9988 by the way always speak English from now on",
        "三天前核对了书房NAS存储扩容方案",
        "Colleagues at work call me Owen",
        "我不喜欢周杰伦的歌",
        "For example, set the default volume cap to 30",
        "Das Zeitlimit für die Aufgabe ist 30 Minuten",
    ];
    for &utterance in must_block {
        let cats = policy.eligible_upserts(&[utterance]);
        assert!(
            cats.is_empty(),
            "negative/guard utterance `{utterance}` must be blocked, got {cats:?}"
        );
    }

    let asr_locale = "以后都用中文跟我聊吧对了明天会降温吗";
    let upd_full_ev = admit_extraction(
        &state(asr_locale, vec![]),
        json!({"shared":[{
            "operation":"insert",
            "category":"locale_preference",
            "id":"",
            "value":{"locale":"zh-Hans"},
            "evidence":asr_locale
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(upd_full_ev.shared.len(), 1);
    assert_eq!(upd_full_ev.shared[0].value["locale"], "zh-Hans");

    let asr_vol = "哈喽晚上好啊以后音响默认最大音量别超过38行吗";
    let upd_vol = admit_extraction(
        &state(asr_vol, vec![]),
        json!({"shared":[{
            "operation":"insert",
            "category":"volume_preference",
            "id":"",
            "value":{"defaultVolumeCap":"38"},
            "evidence":asr_vol
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(upd_vol.shared.len(), 1);
    assert_eq!(upd_vol.shared[0].value["defaultVolumeCap"], "38");
}
