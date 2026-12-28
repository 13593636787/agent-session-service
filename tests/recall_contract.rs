use agent_session_service::{
    contract::{
        now_ms, MaintenanceUpdate, MemoryEntry, MemoryKind, MemorySnapshot, MessageInput, Role,
        Scope, SharedUpdate,
    },
    error::Result,
    model::Model,
    recall::{Recall, RecallConfig},
    store::Store,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

struct ReplyModel {
    reply: Value,
    calls: AtomicUsize,
    delay: Duration,
}
#[async_trait]
impl Model for ReplyModel {
    async fn complete(&self, _task: &str, _input: Value, _budget: Duration) -> Result<Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        Ok(self.reply.clone())
    }
}
fn scope(agent: &str) -> Scope {
    Scope {
        owner_id: "owner-a".into(),
        home_id: "home-a".into(),
        thread_id: "thread-a".into(),
        agent_id: agent.into(),
    }
}
async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("memory.sqlite")).await.unwrap();
    (dir, store)
}
async fn turn(store: &Store, scope: &Scope, id: &str, user: &str) {
    for (ordinal, role, text) in [(0, Role::User, user), (1, Role::Assistant, "已处理")] {
        store
            .append(
                scope.clone(),
                MessageInput {
                    message_id: format!("{id}-{ordinal}"),
                    turn_id: id.into(),
                    ordinal,
                    role,
                    content: text.into(),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
    }
}
fn model(reply: Value) -> Arc<ReplyModel> {
    Arc::new(ReplyModel {
        reply,
        calls: AtomicUsize::new(0),
        delay: Duration::ZERO,
    })
}
fn memory(id: &str, text: &str, kind: MemoryKind) -> MemoryEntry {
    let now = now_ms();
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        kind,
        created_at_ms: now,
        create_time: "1970/01/01".into(),
        validity_date: String::new(),
        updated_at_ms: now,
        last_accessed_at_ms: 0,
        source_thread_id: "thread-a".into(),
        source_turn_id: "one".into(),
        user_asserted: true,
        evidence: text.into(),
        recall_triggers: vec![],
        usage: Default::default(),
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
    }
}
async fn seed_memories(
    store: &Store,
    s: &Scope,
    entries: Vec<MemoryEntry>,
    shared: Vec<SharedUpdate>,
) {
    turn(store, s, "one", "我是工程师，音乐喜欢民谣，宝宝房就是次卧").await;
    let job = store.claim_job().await.unwrap().unwrap();
    assert_eq!(job.job.kind, "memory");
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                dream_cursor: None,
                memory_extracted: false,
                shared,
                private: if s.agent_id == "master-agent" {
                    None
                } else {
                    Some(MemorySnapshot {
                        revision: 0,
                        changes_since_review: 0,
                        entries,
                        ..Default::default()
                    })
                },
                summary: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn recent_returns_complete_turns_including_clarification_and_never_calls_model() {
    let (_dir, store) = store().await;
    let master = scope("master-agent");
    turn(&store, &master, "old", "旧记录").await;
    turn(&store, &master, "next", "第二轮").await;
    for (ordinal, role, text) in [
        (0, Role::User, "开卧室灯"),
        (1, Role::Assistant, "哪一层？"),
        (2, Role::User, "二楼"),
        (3, Role::Assistant, "已打开"),
    ] {
        store
            .append(
                master.clone(),
                MessageInput {
                    message_id: format!("clarify-{ordinal}"),
                    turn_id: "clarify".into(),
                    ordinal,
                    role,
                    content: text.into(),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
    }
    store
        .append(
            master.clone(),
            MessageInput {
                message_id: "pending-0".into(),
                turn_id: "pending".into(),
                ordinal: 0,
                role: Role::User,
                content: "未完成轮次".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    let model = model(json!({}));
    let recall = Recall::new(store.clone(), model.clone(), RecallConfig::default()).unwrap();
    let public = recall.public_context(scope("uclaw")).await.unwrap();
    assert_eq!(public["recent_turns"].as_array().unwrap().len(), 2);
    assert_eq!(public["recent_turns"][0]["turn_id"], "next");
    assert_eq!(
        public["recent_turns"][0]["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(public["recent_turns"][1]["turn_id"], "clarify");
    assert_eq!(
        public["recent_turns"][1]["messages"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let private = recall.private_recent(scope("uclaw"), 2).await.unwrap();
    assert!(private["recent_turns"].as_array().unwrap().is_empty());
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn selection_uses_compact_candidate_map_without_changing_ids_or_text() {
    struct Inspect;
    #[async_trait]
    impl Model for Inspect {
        async fn complete(&self, task: &str, input: Value, _budget: Duration) -> Result<Value> {
            assert_eq!(task, "select_memory");
            assert_eq!(
                input["candidates"],
                json!({
                    "c0": "[1970/01/01] 我周四去青桐工坊学习木工，需带护目镜。"
                })
            );
            assert!(input["current_time"].get("timezone").is_none());
            assert!(input["current_time"].get("datetime").is_none());
            assert_eq!(input["current_time"]["date"].as_str().unwrap().len(), 10);
            Ok(json!({"ids":["c0"]}))
        }
    }
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    seed_memories(
        &store,
        &s,
        vec![memory(
            "fact",
            "我周四去青桐工坊学习木工，需带护目镜。",
            MemoryKind::Memory,
        )],
        vec![],
    )
    .await;
    let recall = Recall::new(store, Arc::new(Inspect), RecallConfig::default()).unwrap();
    let result = recall
        .private_memory(s, "我的木工课要准备什么？")
        .await
        .unwrap();
    assert_eq!(result["memories"][0]["id"], "fact");
    assert_eq!(result["degraded"], false);
}

#[tokio::test]
async fn selection_input_omits_validity_triggers_timezone_and_datetime() {
    struct Inspect;
    #[async_trait]
    impl Model for Inspect {
        async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
            assert_eq!(task, "select_memory");
            assert!(input["current_time"].get("timezone").is_none());
            assert!(input["current_time"].get("datetime").is_none());
            assert_eq!(input["current_time"]["date"].as_str().unwrap().len(), 10);
            let candidate = &input["candidates"]["c0"];
            assert_eq!(candidate, "[2026/09/30] 用户下周有个会议");
            assert!(candidate.is_string());
            Ok(json!({"ids":[]}))
        }
    }
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    let mut entry = memory("temporal", "用户下周有个会议", MemoryKind::Memory);
    entry.create_time = "2026/09/30".into();
    entry.recall_triggers = vec!["日程".into()];
    seed_memories(&store, &s, vec![entry], vec![]).await;
    let recall = Recall::new(store, Arc::new(Inspect), RecallConfig::default()).unwrap();
    let result = recall
        .private_memory(s, "会议安排在什么时候？")
        .await
        .unwrap();
    assert!(result["memories"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn recall_excludes_expired_validity_but_keeps_today_and_future_entries() {
    struct ValidCandidates;
    #[async_trait]
    impl Model for ValidCandidates {
        async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
            assert_eq!(task, "select_memory");
            let encoded = serde_json::to_string(&input["candidates"]).unwrap();
            assert!(!encoded.contains("昨天到期"));
            assert!(encoded.contains("今天有效"));
            assert!(encoded.contains("下月有效"));
            Ok(json!({"ids": []}))
        }
    }
    let today = chrono::Local::now().date_naive();
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    let mut expired = memory("expired", "用户的通行证昨天到期", MemoryKind::Memory);
    expired.validity_date = (today - chrono::Days::new(1))
        .format("%Y/%m/%d")
        .to_string();
    let mut valid_today = memory("today", "用户的通行证今天有效", MemoryKind::Memory);
    valid_today.validity_date = today.format("%Y/%m/%d").to_string();
    let mut future = memory("future", "用户的通行证下月有效", MemoryKind::Memory);
    future.validity_date = (today + chrono::Days::new(30))
        .format("%Y/%m/%d")
        .to_string();
    seed_memories(&store, &s, vec![expired, valid_today, future], vec![]).await;
    let recall = Recall::new(store, Arc::new(ValidCandidates), RecallConfig::default()).unwrap();
    let result = recall
        .private_memory(s, "我的通行证什么时候有效？")
        .await
        .unwrap();
    assert_eq!(result["degraded"], false);
    assert!(result["memories"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn sql_search_is_literal_scoped_timestamped_and_empty_plan_does_not_search() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    turn(&store, &s, "literal", "保存名字 %_ 的文件").await;
    turn(&store, &s, "other", "其他记录").await;
    let mut other = s.clone();
    other.owner_id = "owner-b".into();
    turn(&store, &other, "literal", "别人的 %_ 秘密").await;
    other = s.clone();
    other.agent_id = "ha".into();
    turn(&store, &other, "literal", "另一agent的 %_ 秘密").await;
    other = s.clone();
    other.thread_id = "thread-b".into();
    turn(&store, &other, "literal", "另一个线程 %_ 秘密").await;
    let recall = Recall::new(
        store.clone(),
        model(json!({"date_term":[],"keywords":["%_"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let result = recall
        .search_private_context(s.clone(), "之前名字 %_ 的文件", 10, 4096)
        .await
        .unwrap();
    assert_eq!(result["messages"].as_array().unwrap().len(), 2);
    assert_eq!(result["messages"][0]["content"], "保存名字 %_ 的文件");
    assert!(result["messages"][0]["created_at_ms"].as_i64().unwrap() > 0);
    let injection = Recall::new(
        store.clone(),
        model(json!({"date_term":[],"keywords":["' OR 1=1 --"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let result = injection
        .search_private_context(s.clone(), "查一下那个名字", 10, 4096)
        .await
        .unwrap();
    assert!(result["messages"].as_array().unwrap().is_empty());
    let recall = Recall::new(
        store,
        model(json!({"date_term":[],"keywords":[]})),
        RecallConfig::default(),
    )
    .unwrap();
    let result = recall
        .search_private_context(s, "今天你好吗", 10, 4096)
        .await
        .unwrap();
    assert_eq!(result["retrieval_required"], false);
    assert_eq!(result["degraded"], false);
}

#[tokio::test]
async fn date_plan_cannot_invent_or_broaden_requested_date() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    turn(&store, &s, "one", "项目记录").await;
    for output in [
        json!({"date_term":["去年"],"keywords":["项目"]}),
        json!({"date_term":[],"keywords":["项目"]}),
    ] {
        let recall = Recall::new(store.clone(), model(output), RecallConfig::default()).unwrap();
        let result = recall
            .search_private_context(s.clone(), "去年十一月三日项目记录", 10, 4096)
            .await
            .unwrap();
        assert_eq!(result["degraded"], true);
        assert!(result["messages"].as_array().unwrap().is_empty());
    }
}

#[tokio::test]
async fn memory_is_cross_thread_but_private_to_agent_and_owner_and_updates_only_selected_lru() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    seed_memories(
        &store,
        &s,
        vec![
            memory("profile", "我是工程师", MemoryKind::Memory),
            memory("music", "用户喜欢民谣音乐", MemoryKind::Memory),
            memory("files", "文件按年份归档", MemoryKind::Memory),
            memory("old", "用户曾喜欢摇滚", MemoryKind::Memory),
        ],
        vec![],
    )
    .await;
    let recall = Recall::new(
        store.clone(),
        model(json!({"ids":["c0"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let mut another = s.clone();
    another.thread_id = "thread-b".into();
    let result = recall
        .private_memory(another, "民谣音乐偏好")
        .await
        .unwrap();
    assert!(result.get("profile").is_none());
    assert_eq!(result["memories"][0]["id"], "music");
    let snapshot = store.private(s.clone()).await.unwrap();
    assert!(
        snapshot
            .entries
            .iter()
            .find(|m| m.id == "music")
            .unwrap()
            .last_accessed_at_ms
            > 0
    );
    assert_eq!(
        snapshot
            .entries
            .iter()
            .find(|m| m.id == "files")
            .unwrap()
            .last_accessed_at_ms,
        0
    );
    let mut other_owner = s.clone();
    other_owner.owner_id = "owner-b".into();
    let mut other_home = s.clone();
    other_home.home_id = "home-b".into();
    for isolated in [other_owner, other_home] {
        let result = recall
            .private_memory(isolated, "民谣音乐偏好")
            .await
            .unwrap();
        assert!(result["memories"].as_array().unwrap().is_empty());
    }
    let mut isolated = s.clone();
    isolated.agent_id = "ha".into();
    let result = recall
        .private_memory(isolated, "民谣音乐偏好")
        .await
        .unwrap();
    assert!(result.get("profile").is_none());
}

#[tokio::test]
async fn invalid_model_ids_are_rejected_and_timeout_is_bounded_and_explicit() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    seed_memories(
        &store,
        &s,
        vec![memory("music", "用户喜欢民谣音乐", MemoryKind::Memory)],
        vec![],
    )
    .await;
    let recall = Recall::new(
        store.clone(),
        model(json!({"ids":["foreign-memory"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let result = recall
        .private_memory(s.clone(), "民谣音乐偏好")
        .await
        .unwrap();
    assert_eq!(result["degraded"], true);
    assert_eq!(result["reason"], "invalid_model_output");
    assert_ne!(result["memories"][0]["id"], "foreign-memory");
    let slow = Arc::new(ReplyModel {
        reply: json!({"ids":[]}),
        calls: AtomicUsize::new(0),
        delay: Duration::from_secs(5),
    });
    let recall = Recall::new(
        store,
        slow,
        RecallConfig {
            timeout_ms: 150,
            private_memory_timeout_ms: 150,
            ..RecallConfig::default()
        },
    )
    .unwrap();
    let started = std::time::Instant::now();
    let result = recall.private_memory(s, "民谣音乐偏好").await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(result["degraded"], true);
    assert_eq!(result["reason"], "deadline_exceeded");
    let search = recall
        .search_private_context(scope("uclaw"), "查以前的民谣记录", 10, 4096)
        .await
        .unwrap();
    assert_eq!(search["degraded"], true);
    assert_eq!(search["reason"], "deadline_exceeded");
    assert_eq!(search["retrieval_method"], "fts5_bm25_fallback");
}

#[tokio::test]
async fn configured_recall_budget_above_two_seconds_is_respected() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    seed_memories(
        &store,
        &s,
        vec![memory("music", "用户喜欢民谣音乐", MemoryKind::Memory)],
        vec![],
    )
    .await;
    let model = Arc::new(ReplyModel {
        reply: json!({"ids":["c0"]}),
        calls: AtomicUsize::new(0),
        delay: Duration::from_millis(250),
    });
    let recall = Recall::new(
        store,
        model,
        RecallConfig {
            private_memory_timeout_ms: 600,
            ..RecallConfig::default()
        },
    )
    .unwrap();
    let result = recall.private_memory(s, "民谣音乐偏好").await.unwrap();
    assert_eq!(result["degraded"], false);
    assert_eq!(result["retrieval_method"], "model");
    assert_eq!(result["memories"][0]["id"], "music");
}

#[tokio::test]
async fn public_memory_filters_entities_and_loads_media_preferences_only_for_media_terms() {
    let (_dir, store) = store().await;
    let s = scope("master-agent");
    let entries = [
        (
            "device_aliases",
            json!([{"alias":"宝宝房","map":"次卧"},{"alias":"书房","map":"工作间"}]),
        ),
        (
            "clarification_defaults",
            json!([{"command":"打开卧室灯光","clarify":"一楼"}]),
        ),
        (
            "media_preferences",
            json!([{"music_like":["民谣"],"music_dislike":[],"video_like":[],"video_dislike":[]}]),
        ),
        ("volume_preference", json!([{"defaultVolumeCap":"40"}])),
        ("locale_preference", json!([{"locale":"zh-Hans"}])),
        ("reply_preferences", json!([{"text":"回复简洁"}])),
    ]
    .into_iter()
    .map(|(category, value)| SharedUpdate {
        operation: agent_session_service::shared::Operation::Upsert,
        id: String::new(),
        category: category.into(),
        value,
        expected_revision: 0,
    })
    .collect();
    seed_memories(&store, &s, vec![], entries).await;
    let m = model(json!({}));
    let recall = Recall::new(store, m.clone(), RecallConfig::default()).unwrap();
    let result = recall
        .shared_memory(scope("ha"), "打开宝宝房")
        .await
        .unwrap();
    assert_eq!(
        result["memories"]["device_aliases"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        result["memories"]["media_preferences"],
        json!({"music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[]})
    );
    assert!(result["memories"].get("locale_preference").is_some());
    let result = recall.shared_memory(s, "播放适合我的歌曲").await.unwrap();
    assert_eq!(
        result["memories"]["volume_preference"][0]["defaultVolumeCap"],
        "40"
    );
    assert_eq!(
        result["memories"]["media_preferences"]["music_like"],
        json!(["民谣"])
    );
    assert_eq!(m.calls.load(Ordering::SeqCst), 0);
}

struct DeletingModel {
    store: Store,
    scope: Scope,
}
#[async_trait]
impl Model for DeletingModel {
    async fn complete(&self, _task: &str, _input: Value, _budget: Duration) -> Result<Value> {
        self.store.clear_memory(self.scope.clone(), false).await?;
        Ok(json!({"ids":["c0"]}))
    }
}
#[tokio::test]
async fn deletion_while_model_runs_does_not_return_deleted_memories_or_profile() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    seed_memories(
        &store,
        &s,
        vec![
            memory("music", "用户喜欢民谣音乐", MemoryKind::Memory),
            memory("profile", "我是工程师", MemoryKind::Memory),
        ],
        vec![],
    )
    .await;
    let recall = Recall::new(
        store.clone(),
        Arc::new(DeletingModel {
            store,
            scope: s.clone(),
        }),
        RecallConfig::default(),
    )
    .unwrap();
    let result = recall.private_memory(s, "音乐偏好").await.unwrap();
    assert_eq!(result["degraded"], true);
    assert!(result["memories"].as_array().unwrap().is_empty());
    assert!(result.get("profile").is_none());
}

#[tokio::test]
async fn full_window_recall_does_not_return_generic_topic_distractors_when_model_fails() {
    struct Fail;
    #[async_trait::async_trait]
    impl Model for Fail {
        async fn complete(
            &self,
            _: &str,
            _: serde_json::Value,
            _: Duration,
        ) -> Result<serde_json::Value> {
            Err(agent_session_service::error::Error::Model)
        }
    }
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    let topics = [
        "书法", "国画", "游泳", "篮球", "摄影", "木工", "陶艺", "围棋", "烘焙", "钢琴", "编程",
        "写作",
    ];
    seed_memories(
        &store,
        &s,
        topics
            .iter()
            .enumerate()
            .map(|(i, t)| {
                memory(
                    &format!("m{i}"),
                    &format!("我的{t}学习资料每月整理一次，相关清单统一保存在书柜中。"),
                    MemoryKind::Memory,
                )
            })
            .collect(),
        vec![],
    )
    .await;
    let recall = Recall::new(store, Arc::new(Fail), RecallConfig::default()).unwrap();
    let result = recall
        .private_memory(s, "我的摄影学习资料多久整理一次？")
        .await
        .unwrap();
    assert_eq!(result["memories"].as_array().unwrap().len(), 1);
    assert_eq!(result["memories"][0]["id"], "m4");
    assert_eq!(result["degraded"], true);
}

#[tokio::test]
async fn cold_fact_larger_than_active_window_remains_recallable_without_truncation() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    let text = format!("我的航海计划资料：{}。", "航海记录".repeat(180));
    assert!(text.len() > 2048 && text.len() + 1 < 4096);
    seed_memories(
        &store,
        &s,
        vec![memory("cold", &text, MemoryKind::Memory)],
        vec![],
    )
    .await;
    let model = model(json!({"ids":["c0"]}));
    let recall = Recall::new(store.clone(), model.clone(), RecallConfig::default()).unwrap();
    let response = recall
        .private_memory(s.clone(), "我的航海计划资料是什么？")
        .await
        .unwrap();
    assert_eq!(response["memories"][0]["id"], "cold");
    assert_eq!(response["memories"][0]["text"], text);
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    let state = store.private(s).await.unwrap();
    assert_eq!(state.entries[0].kind, MemoryKind::Memory);
    assert_eq!(state.entries[0].usage.recall_count, 1);
    assert_eq!(state.entries.len(), 1);
}

#[tokio::test]
async fn undated_search_is_global_ordered_and_explicit_dates_still_filter() {
    use chrono::{DateTime, TimeZone, Utc};
    let (dir, store) = store().await;
    let s = scope("uclaw");
    turn(&store, &s, "old", "星海项目预算200元").await;
    turn(&store, &s, "today", "星海项目预算300元").await;
    let local = Utc::now()
        .with_timezone(&chrono_tz::Asia::Shanghai)
        .date_naive();
    let midnight = chrono_tz::Asia::Shanghai
        .from_local_datetime(&local.and_hms_opt(0, 0, 0).unwrap())
        .single()
        .unwrap()
        .timestamp_millis();
    let sql = rusqlite::Connection::open(dir.path().join("memory.sqlite")).unwrap();
    sql.execute(
        "UPDATE private_messages SET created_at_ms=?1 WHERE turn_id='old'",
        [midnight - 1],
    )
    .unwrap();
    sql.execute(
        "UPDATE turns SET created_at_ms=?1, completed_at_ms=?1 WHERE turn_id='old'",
        [midnight - 1],
    )
    .unwrap();

    let recall = Recall::new(
        store.clone(),
        model(json!({"date_term":[],"keywords":["星海项目"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let result = recall
        .search_private_context(s.clone(), "星海项目预算是多少", 10, 4096)
        .await
        .unwrap();
    assert_eq!(result["degraded"], false, "{result}");
    assert_eq!(result["turn_count"], 2, "{result}");
    let turns = result["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["turn_id"], "old");
    assert_eq!(turns[1]["turn_id"], "today");
    for item in turns {
        let create_time = item["create_time"].as_str().unwrap();
        assert!(
            DateTime::parse_from_rfc3339(create_time).is_ok(),
            "{create_time}"
        );
        assert!(create_time.ends_with("+08:00"), "{create_time}");
    }

    for query in ["今天星海项目预算是多少", "上午星海项目预算是多少"] {
        let recall = Recall::new(
            store.clone(),
            model(json!({"date_term":["今天"],"keywords":["星海项目"]})),
            RecallConfig::default(),
        )
        .unwrap();
        let result = recall
            .search_private_context(s.clone(), query, 10, 4096)
            .await
            .unwrap();
        assert_eq!(result["degraded"], false, "{query}: {result}");
        assert_eq!(result["turn_count"], 1, "{query}: {result}");
        assert_eq!(result["turns"][0]["turn_id"], "today");
        assert_eq!(result["messages"][0]["turn_id"], "today");
    }

    let recall = Recall::new(
        store,
        model(json!({"date_term":["昨天"],"keywords":["星海项目"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let result = recall
        .search_private_context(s, "昨天星海项目预算", 10, 4096)
        .await
        .unwrap();
    assert_eq!(result["turn_count"], 1, "{result}");
    assert_eq!(result["turns"][0]["turn_id"], "old");
    assert_eq!(result["messages"][0]["turn_id"], "old");
}

#[tokio::test]
async fn obvious_context_noise_does_not_consume_model_budget() {
    let (_dir, store) = store().await;
    let m = model(json!({"date_term":[],"keywords":["不应该被使用"]}));
    let recall = Recall::new(store, m.clone(), RecallConfig::default()).unwrap();
    for query in [
        "你好",
        "打开窗帘",
        "播放音乐",
        "什么是光合作用",
        "回放昨天摄像头录像",
        "查看客厅摄像头画面",
    ] {
        let got = recall
            .search_private_context(scope("uclaw"), query, 10, 4096)
            .await
            .unwrap();
        assert_eq!(got["retrieval_required"], false, "{query}: {got}");
    }
    assert_eq!(m.calls.load(Ordering::SeqCst), 0);
    let got = recall
        .search_private_context(scope("uclaw"), "我之前说的窗帘安装位置是什么", 10, 4096)
        .await
        .unwrap();
    assert_eq!(got["retrieval_required"], true);
    assert_eq!(m.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn today_plan_is_preserved_for_literal_or_same_day_cues_and_rejected_otherwise() {
    let (_dir, store) = store().await;
    for (query, term, expect_kept) in [
        ("今天说的会议", "今天", true),
        ("上午说的会议", "今天", true),
        ("会议", "今天", false),
    ] {
        let recall = Recall::new(
            store.clone(),
            model(json!({"date_term":[term],"keywords":["会议"]})),
            RecallConfig::default(),
        )
        .unwrap();
        let got = recall
            .search_private_context(scope("uclaw"), query, 10, 4096)
            .await
            .unwrap();
        assert_eq!(got["degraded"], false, "{query}: {got}");
        if expect_kept {
            assert_eq!(got["plan"]["date_term"], json!(["今天"]));
        } else {
            assert_eq!(got["plan"]["date_term"], json!([]));
            assert_eq!(got["plan"]["keywords"], json!(["会议"]));
        }
    }
}

#[tokio::test]
async fn entity_attribute_search_requires_both_parts_in_the_same_message() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    for (id, text) in [
        ("yes", "青溪项目讨论后决定预算800元"),
        ("other", "柏舟项目预算900元"),
        ("no_attribute", "青溪项目会议在西楼"),
    ] {
        turn(&store, &s, id, text).await;
    }
    let recall = Recall::new(
        store,
        model(json!({"date_term":[],"keywords":["青溪项目预算"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let got = recall
        .search_private_context(s, "青溪项目预算是多少", 10, 4096)
        .await
        .unwrap();
    assert_eq!(got["turn_count"], 1, "{got}");
    assert_eq!(got["messages"][0]["turn_id"], "yes");
}

#[tokio::test]
async fn separate_entity_and_attribute_keywords_do_not_match_unrelated_budgets() {
    let (_dir, store) = store().await;
    let scope = scope("uclaw");
    turn(&store, &scope, "other", "柏舟项目预算900元").await;
    let recall = Recall::new(
        store,
        model(json!({"date_term":[],"keywords":["青溪项目","预算"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let got = recall
        .search_private_context(scope, "青溪项目预算是多少", 10, 4096)
        .await
        .unwrap();
    assert_eq!(got["turn_count"], 0, "{got}");
}

#[tokio::test]
async fn private_search_timeout_bypass_and_deadline_use_date_dedup_fts5_bm25_fallback() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    turn(&store, &s, "coffee", "今天买了手冲耶加雪菲咖啡豆").await;
    turn(&store, &s, "repair", "昨天修好了阳台的洗衣机进水管").await;
    turn(&store, &s, "coffee2", "耶加雪菲咖啡豆冲泡水温92度").await;

    let slow = Arc::new(ReplyModel {
        reply: json!({"date_term":[],"keywords":["不可能命中"]}),
        calls: AtomicUsize::new(0),
        delay: Duration::from_secs(5),
    });
    let recall = Recall::new(store.clone(), slow.clone(), RecallConfig::default()).unwrap();

    let zero = recall
        .search_private_context_with_timeout(
            s.clone(),
            "今天说的耶加雪菲咖啡豆怎么冲？",
            1,
            4096,
            Some(0),
        )
        .await
        .unwrap();
    assert_eq!(slow.calls.load(Ordering::SeqCst), 0);
    assert_eq!(zero["degraded"], true);
    assert_eq!(zero["reason"], "model_bypassed");
    assert_eq!(zero["retrieval_method"], "fts5_bm25_fallback");
    assert_eq!(zero["plan"]["date_term"], json!(["今天"]));
    assert_eq!(zero["turn_count"], 1, "{zero}");
    assert!(zero["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["content"].as_str().unwrap().contains("耶加雪菲")));

    let neg_param = agent_session_service::recall::parse_model_timeout_ms(Some(&json!(-5)));
    assert_eq!(neg_param, Some(0));
    let negative = recall
        .search_private_context_with_timeout(
            s.clone(),
            "上上周和上周说的洗衣机进水管",
            10,
            4096,
            neg_param,
        )
        .await
        .unwrap();
    assert_eq!(slow.calls.load(Ordering::SeqCst), 0);
    assert_eq!(negative["degraded"], true);
    assert_eq!(negative["reason"], "model_bypassed");
    assert_eq!(negative["retrieval_method"], "fts5_bm25_fallback");
    assert_eq!(negative["plan"]["date_term"], json!(["上上周"]));

    let timed_out = recall
        .search_private_context_with_timeout(s.clone(), "耶加雪菲咖啡豆", 10, 4096, Some(40))
        .await
        .unwrap();
    assert_eq!(slow.calls.load(Ordering::SeqCst), 1);
    assert_eq!(timed_out["degraded"], true);
    assert_eq!(timed_out["reason"], "deadline_exceeded");
    assert_eq!(timed_out["retrieval_method"], "fts5_bm25_fallback");
    assert_eq!(timed_out["turn_count"], 2, "{timed_out}");

    let tight = recall
        .search_private_context_with_timeout(s, "耶加雪菲咖啡豆", 10, 60, Some(0))
        .await
        .unwrap();
    assert_eq!(tight["turn_count"], 1, "{tight}");
    assert_eq!(tight["truncated"], true, "{tight}");
    assert_eq!(tight["limit_reason"], "max_bytes", "{tight}");
}

#[tokio::test]
async fn private_memory_timeout_zero_or_negative_bypasses_model() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    seed_memories(
        &store,
        &s,
        vec![
            memory("coffee", "用户喜欢手冲耶加雪菲咖啡豆", MemoryKind::Memory),
            memory("music", "用户喜欢民谣音乐", MemoryKind::Memory),
        ],
        vec![],
    )
    .await;
    let spy = Arc::new(ReplyModel {
        reply: json!({"ids":[]}),
        calls: AtomicUsize::new(0),
        delay: Duration::from_secs(5),
    });
    let recall = Recall::new(store, spy.clone(), RecallConfig::default()).unwrap();
    for raw in [json!(0), json!(-1), json!(-100)] {
        let timeout = agent_session_service::recall::parse_model_timeout_ms(Some(&raw));
        assert_eq!(timeout, Some(0));
        let got = recall
            .private_memory_with_timeout(s.clone(), "我喜欢什么咖啡豆？", timeout)
            .await
            .unwrap();
        assert_eq!(got["degraded"], true);
        assert_eq!(got["reason"], "model_bypassed");
        assert_eq!(got["retrieval_method"], "bm25_decay_fallback");
        assert_eq!(got["memories"][0]["id"], "coffee");
    }
    assert_eq!(spy.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn model_path_zero_hit_compound_keyword_uses_fts5_supplement_without_cross_entity_leaks() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    turn(
        &store,
        &s,
        "qinghe",
        "今天早上核对青禾项目二期预算核对：硬件9.5万、云资源3.5万、测试5万，合计18万。",
    )
    .await;
    turn(
        &store,
        &s,
        "camera",
        "客厅摄像头安装在电视墙右侧书架上方，并配置陌生人告警。",
    )
    .await;
    turn(&store, &s, "other", "柏舟项目预算900元").await;

    let recall_date = Recall::new(
        store.clone(),
        model(json!({"date_term":["今天早上"],"keywords":["青禾项目二期预算拆分"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let hit_date = recall_date
        .search_private_context(s.clone(), "今天早上核对的青禾项目二期预算拆分是多少？", 10, 4096)
        .await
        .unwrap();
    assert_eq!(hit_date["degraded"], false, "{hit_date}");
    assert_eq!(
        hit_date["retrieval_method"], "model_fts5_supplement",
        "{hit_date}"
    );
    assert_eq!(hit_date["turn_count"], 1, "{hit_date}");
    assert_eq!(hit_date["turns"][0]["turn_id"], "qinghe");

    let recall_global = Recall::new(
        store.clone(),
        model(json!({"date_term":[],"keywords":["客厅摄像头安装位置"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let hit_global = recall_global
        .search_private_context(s.clone(), "之前说过的客厅摄像头安装位置在哪？", 10, 4096)
        .await
        .unwrap();
    assert_eq!(hit_global["degraded"], false, "{hit_global}");
    assert_eq!(
        hit_global["retrieval_method"], "model_fts5_supplement",
        "{hit_global}"
    );
    assert_eq!(hit_global["turn_count"], 1, "{hit_global}");
    assert_eq!(hit_global["turns"][0]["turn_id"], "camera");

    let recall_unrelated = Recall::new(
        store,
        model(json!({"date_term":[],"keywords":["星河项目","预算"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let miss = recall_unrelated
        .search_private_context(s, "星河项目预算是多少？", 10, 4096)
        .await
        .unwrap();
    assert_eq!(miss["turn_count"], 0, "{miss}");
    assert_eq!(miss["retrieval_method"], "model", "{miss}");
}

#[tokio::test]
async fn skip_recall_does_not_block_personal_ownership_and_habit_queries() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    seed_memories(
        &store,
        &s,
        vec![
            memory(
                "filter",
                "厨房净水器滤芯型号MRO-800G，每12个月更换。",
                MemoryKind::Memory,
            ),
            memory(
                "coffee",
                "用户只喝浅烘耶加雪菲手冲咖啡豆，水温92度。",
                MemoryKind::Memory,
            ),
            memory(
                "album",
                "家庭相册统一按年份-月份-地点结构归档。",
                MemoryKind::Memory,
            ),
        ],
        vec![],
    )
    .await;
    let spy = Arc::new(ReplyModel {
        reply: json!({"ids":["c0"]}),
        calls: AtomicUsize::new(0),
        delay: Duration::ZERO,
    });
    let recall = Recall::new(store, spy, RecallConfig::default()).unwrap();
    for (query, expect_id) in [
        ("我家厨房净水器滤芯型号MRO-800G多久换？", "filter"),
        ("我平时的手冲饮品偏好是什么？", "coffee"),
        ("我家的家庭相册归档结构是什么？", "album"),
    ] {
        let got = recall
            .private_memory_with_timeout(s.clone(), query, Some(0))
            .await
            .unwrap();
        assert_eq!(got["degraded"], true, "{query}: {got}");
        assert_eq!(got["reason"], "model_bypassed", "{query}: {got}");
        assert!(
            got["memories"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["id"] == expect_id),
            "{query}: {got}"
        );
    }
}

#[tokio::test]
async fn recall_circuit_breaker_fast_degrades_and_recovers_with_async_batched_touch() {
    use agent_session_service::model::ModelCircuitBreaker;
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    turn(&store, &s, "t1", "明天去杭州西湖开产品评审会").await;
    seed_memories(
        &store,
        &s,
        vec![memory("m_trip", "用户明天去杭州西湖开产品评审会", MemoryKind::Memory)],
        vec![],
    )
    .await;

    struct FlakyModel {
        hang: std::sync::atomic::AtomicBool,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl Model for FlakyModel {
        async fn complete(&self, task: &str, _: Value, _: Duration) -> Result<Value> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.hang.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            if task == "search_plan" {
                Ok(json!({"date_term":[],"keywords":["杭州西湖"]}))
            } else {
                Ok(json!({"ids":["c0"]}))
            }
        }
    }

    let model = Arc::new(FlakyModel {
        hang: std::sync::atomic::AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    });
    let breaker = Arc::new(ModelCircuitBreaker::new(
        2,
        Duration::from_millis(200),
        Duration::from_millis(400),
    ));
    let cfg = RecallConfig {
        timeout_ms: 60,
        private_memory_timeout_ms: 60,
        ..Default::default()
    };
    let recall = Recall::new(store.clone(), model.clone(), cfg)
        .unwrap()
        .with_circuit_breaker(breaker);

    let r1 = recall
        .private_memory(s.clone(), "明天去杭州西湖干嘛？")
        .await
        .unwrap();
    assert_eq!(r1["degraded"], true);
    assert_eq!(r1["reason"], "deadline_exceeded");
    let r2 = recall
        .search_private_context(s.clone(), "杭州西湖评审会", 5, 4096)
        .await
        .unwrap();
    assert_eq!(r2["degraded"], true);
    assert_eq!(r2["reason"], "deadline_exceeded");
    assert_eq!(model.calls.load(Ordering::SeqCst), 2);

    let t_fast = std::time::Instant::now();
    let r3 = recall
        .private_memory(s.clone(), "明天去杭州西湖干嘛？")
        .await
        .unwrap();
    let r4 = recall
        .search_private_context(s.clone(), "杭州西湖评审会", 5, 4096)
        .await
        .unwrap();
    assert!(t_fast.elapsed() < Duration::from_millis(50));
    assert_eq!(r3["reason"], "model_circuit_open");
    assert_eq!(r4["reason"], "model_circuit_open");
    assert_eq!(r4["retrieval_method"], "fts5_bm25_fallback");
    assert_eq!(model.calls.load(Ordering::SeqCst), 2);

    let overlaid = store.private(s.clone()).await.unwrap();
    assert_eq!(overlaid.entries[0].usage.recall_count, 2);
    store.flush_touches().await.unwrap();
    let persisted = store.private(s.clone()).await.unwrap();
    assert_eq!(persisted.entries[0].usage.recall_count, 2);

    model.hang.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(220)).await;
    let r5 = recall
        .private_memory(s.clone(), "明天去杭州西湖干嘛？")
        .await
        .unwrap();
    assert_eq!(r5["degraded"], false);
    assert_eq!(model.calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn model_fts5_supplement_rejects_wrong_attribute_on_same_entity() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    turn(&store, &s, "owner_info", "青禾项目的负责人是小李，每周三汇报进度。").await;
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: "stitch_u".into(),
                turn_id: "stitch_turn".into(),
                ordinal: 0,
                role: Role::User,
                content: "青禾项目的负责人是小李".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: "stitch_a".into(),
                turn_id: "stitch_turn".into(),
                ordinal: 1,
                role: Role::Assistant,
                content: "明白，另外白鹭项目的预算是十万元。".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();

    for plan in [
        json!({"date_term":[],"keywords":["青禾项目","预算"]}),
        json!({"date_term":[],"keywords":["青禾项目预算"]}),
    ] {
        let recall = Recall::new(store.clone(), model(plan), RecallConfig::default()).unwrap();
        let res = recall
            .search_private_context(s.clone(), "青禾项目的预算是多少？", 10, 4096)
            .await
            .unwrap();
        assert_eq!(
            res["turn_count"], 0,
            "supplement must not return wrong attribute or cross-message stitch for 预算 query: {res}"
        );
        assert_eq!(res["retrieval_method"], "model", "{res}");
    }
}

#[tokio::test]
async fn circuit_breaker_epoch_ignores_stale_permits_and_probe_disarm_releases_slot() {
    use agent_session_service::model::ModelCircuitBreaker;

    let breaker = ModelCircuitBreaker::new(
        3,
        Duration::from_millis(120),
        Duration::from_millis(400),
    );
    let p1 = breaker.try_acquire().unwrap();
    let p2 = breaker.try_acquire().unwrap();
    let p3 = breaker.try_acquire().unwrap();
    let p_late_success = breaker.try_acquire().unwrap();
    let p_late_fail = breaker.try_acquire().unwrap();

    p1.record_infra_failure();
    p2.record_infra_failure();
    p3.record_infra_failure();
    assert!(breaker.is_open(), "3 failures must open circuit");

    p_late_success.record_success();
    assert!(
        breaker.is_open(),
        "stale success from earlier epoch must not prematurely close circuit"
    );
    p_late_fail.record_infra_failure();
    assert!(breaker.try_acquire().is_none());

    tokio::time::sleep(Duration::from_millis(140)).await;
    let probe1 = breaker
        .try_acquire()
        .expect("cooldown must not have been escalated by stale epoch failure");
    assert!(
        breaker.try_acquire().is_none(),
        "only one concurrent half-open probe allowed"
    );
    probe1.disarm();
    let probe2 = breaker
        .try_acquire()
        .expect("disarmed probe must release half-open probe slot");
    probe2.record_success();
    assert!(!breaker.is_open());
}

#[tokio::test]
async fn concurrent_touch_flush_and_private_read_never_double_or_under_count() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    seed_memories(
        &store,
        &s,
        vec![memory("m_touch", "用户每天早上喝黑咖啡", MemoryKind::Memory)],
        vec![],
    )
    .await;

    let total_touches: u64 = 40;
    let s_reader = s.clone();
    let store_reader = store.clone();
    let reader_task = tokio::spawn(async move {
        let mut prev = 0u64;
        for _ in 0..80 {
            let snap = store_reader.private(s_reader.clone()).await.unwrap();
            let count = snap.entries[0].usage.recall_count;
            assert!(
                count >= prev,
                "recall_count regressed during concurrent flush: {count} < {prev}"
            );
            assert!(
                count <= total_touches,
                "recall_count double-counted above total queued touches: {count} > {total_touches}"
            );
            prev = count;
            tokio::task::yield_now().await;
        }
    });

    for i in 0..total_touches {
        assert!(store.queue_touch(s.clone(), vec!["m_touch".into()], now_ms() + i as i64));
        if i % 5 == 0 {
            store.flush_touches().await.unwrap();
        }
    }
    reader_task.await.unwrap();
    store.flush_touches().await.unwrap();
    let final_snap = store.private(s).await.unwrap();
    assert_eq!(final_snap.entries[0].usage.recall_count, total_touches);
}

#[tokio::test]
async fn context_search_falls_back_on_model_output_errors_and_skips_no_personal_attribute_queries() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    turn(&store, &s, "approve", "报销审批单需要财务总监林总签字。").await;
    turn(&store, &s, "filter", "厨房净水器滤芯型号是MRO-800G。").await;

    let rules = agent_session_service::private_policy::rules().unwrap();
    for query in [
        "想买包新的手冲豆，平时顺手的水温是多少？",
        "净水器滤芯型号是什么？",
        "车位号是多少？",
        "前几天说报销审批找谁签字来着？",
        "青禾项目预算是多少？",
    ] {
        assert!(!rules.skip_recall(query), "skip_recall blocked: {query}");
        assert!(
            !rules.skip_context_recall(query),
            "skip_context_recall blocked: {query}"
        );
    }
    for blocked in [
        "什么是量子力学",
        "水的沸点是多少",
        "打开客厅灯",
        "我的WiFi密码是什么",
    ] {
        assert!(rules.skip_recall(blocked), "skip_recall missed: {blocked}");
    }

    let bad_date = Recall::new(
        store.clone(),
        model(json!({"date_term":["前几天"],"keywords":["报销审批","签字"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let res = bad_date
        .search_private_context(s.clone(), "前几天说报销审批找谁签字来着？", 10, 4096)
        .await
        .unwrap();
    assert_eq!(res["degraded"], false, "{res}");
    assert_eq!(res["retrieval_method"], "model", "{res}");
    assert_eq!(res["plan"]["date_term"], json!([]), "{res}");
    assert_eq!(res["turn_count"], 1, "{res}");
    assert_eq!(res["turns"][0]["turn_id"], "approve", "{res}");

    let malformed = Recall::new(
        store,
        model(json!({"keywords":["", "", "", "", "", "", "", "", "too_many"]})),
        RecallConfig::default(),
    )
    .unwrap();
    let res2 = malformed
        .search_private_context(s, "净水器滤芯型号是什么？", 10, 4096)
        .await
        .unwrap();
    assert_eq!(res2["degraded"], true, "{res2}");
    assert_eq!(res2["reason"], "invalid_model_output", "{res2}");
    assert_eq!(res2["retrieval_method"], "fts5_bm25_fallback", "{res2}");
    assert_eq!(res2["turn_count"], 1, "{res2}");
    assert_eq!(res2["turns"][0]["turn_id"], "filter", "{res2}");
}

#[tokio::test]
async fn private_memory_implicit_reference_works_on_model_and_degraded_without_score_reinforce() {
    struct CaptureSelectModel {
        captured: std::sync::Mutex<Vec<serde_json::Value>>,
    }
    #[async_trait::async_trait]
    impl Model for CaptureSelectModel {
        async fn complete(
            &self,
            task: &str,
            input: serde_json::Value,
            _: Duration,
        ) -> Result<serde_json::Value> {
            assert_eq!(task, "select_memory");
            let mut ids = Vec::new();
            if let Some(cands) = input["candidates"].as_object() {
                for (k, v) in cands {
                    let txt = v.as_str().unwrap_or_default();
                    if txt.contains("不吃辣") || txt.contains("花生") {
                        ids.push(k.clone());
                    }
                }
            }
            self.captured.lock().unwrap().push(input);
            Ok(json!({"ids": ids}))
        }
    }

    let (_dir, store) = store().await;
    let s = scope("uclaw");
    let mut entries = Vec::new();
    for i in 0..30 {
        let mut m = memory(
            &format!("hot_{i}"),
            &format!("用户平时喜欢第{i}款手工陶瓷杯"),
            MemoryKind::Memory,
        );
        m.usage.access_count = 50;
        entries.push(m);
    }
    let mut spice = memory("diet_spice", "爸爸完全不吃辣", MemoryKind::Memory);
    spice.recall_triggers = vec!["火锅".into(), "聚餐".into(), "点餐".into()];
    spice.usage.access_count = 1;
    let mut allergy = memory("diet_allergy", "孩子对花生严重过敏", MemoryKind::Memory);
    allergy.recall_triggers = vec!["火锅".into(), "聚餐".into(), "忌口".into()];
    allergy.usage.access_count = 1;
    let mut insurance = memory(
        "car_ins",
        "家用车车险每年十月十五日到期需要续保",
        MemoryKind::Memory,
    );
    insurance.recall_triggers = vec!["保单".into(), "车辆".into()];
    insurance.usage.access_count = 1;
    entries.push(spice);
    entries.push(allergy);
    entries.push(insurance);
    seed_memories(&store, &s, entries, vec![]).await;

    turn(&store, &s, "t_hotpot", "周末我们全家一起去吃火锅吧").await;

    let capture = Arc::new(CaptureSelectModel {
        captured: std::sync::Mutex::new(Vec::new()),
    });
    let recall = Recall::new(store.clone(), capture.clone(), RecallConfig::default()).unwrap();

    let model_res = recall
        .private_memory(s.clone(), "有什么要注意的吗？")
        .await
        .unwrap();
    assert_eq!(model_res["degraded"], false, "{model_res}");
    let model_ids: Vec<&str> = model_res["memories"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(model_ids.contains(&"diet_spice"), "{model_res}");
    assert!(model_ids.contains(&"diet_allergy"), "{model_res}");
    assert!(
        model_res["model_candidate_count"].as_u64().unwrap() <= 7,
        "{model_res}"
    );

    store.flush_touches().await.unwrap();
    let before_degraded = store.private(s.clone()).await.unwrap();
    let spice_before = before_degraded
        .entries
        .iter()
        .find(|m| m.id == "diet_spice")
        .unwrap()
        .clone();
    assert_eq!(spice_before.usage.recall_count, 1);
    assert_eq!(spice_before.usage.access_count, 2);

    let degraded_res = recall
        .private_memory_with_timeout(s.clone(), "有什么要注意的吗？", Some(0))
        .await
        .unwrap();
    assert_eq!(degraded_res["degraded"], true, "{degraded_res}");
    let deg_ids: Vec<&str> = degraded_res["memories"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(deg_ids.contains(&"diet_spice"), "{degraded_res}");
    assert!(deg_ids.contains(&"diet_allergy"), "{degraded_res}");

    store.flush_touches().await.unwrap();
    let after_degraded = store.private(s.clone()).await.unwrap();
    let spice_after = after_degraded
        .entries
        .iter()
        .find(|m| m.id == "diet_spice")
        .unwrap();
    assert_eq!(spice_after.usage.recall_count, 2);
    assert_eq!(spice_after.usage.access_count, 2);
    assert_eq!(
        spice_after.last_accessed_at_ms,
        spice_before.last_accessed_at_ms
    );

    let topic_switch = recall
        .private_memory_with_timeout(s, "我车险什么时候到期？", Some(0))
        .await
        .unwrap();
    let switch_ids: Vec<&str> = topic_switch["memories"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(switch_ids, vec!["car_ins"], "{topic_switch}");
}

#[tokio::test]
async fn private_context_degraded_fallback_resolves_implicit_references_without_topic_leak() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    turn(
        &store,
        &s,
        "hz_budget",
        "杭州出差酒店预算定在每晚600元，优先选西湖边的静谧酒店。",
    )
    .await;
    turn(
        &store,
        &s,
        "reno_budget",
        "客厅装修预算总计3万元，含地板和吊顶。",
    )
    .await;
    turn(
        &store,
        &s,
        "hz_followup",
        "刚才说的杭州出差酒店方案我们再核对一下。",
    )
    .await;

    let recall = Recall::new(
        store,
        model(json!({"date_term":[],"keywords":[]})),
        RecallConfig::default(),
    )
    .unwrap();

    let attr_ref = recall
        .search_private_context_with_timeout(s.clone(), "上次预算定多少来着？", 5, 4096, Some(0))
        .await
        .unwrap();
    assert_eq!(attr_ref["degraded"], true, "{attr_ref}");
    let attr_turn_ids: Vec<&str> = attr_ref["turns"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["turn_id"].as_str())
        .collect();
    assert!(attr_turn_ids.contains(&"hz_budget"), "{attr_ref}");
    assert!(!attr_turn_ids.contains(&"reno_budget"), "{attr_ref}");

    let pronoun_ref = recall
        .search_private_context_with_timeout(
            s.clone(),
            "刚才那个后来怎么定的？",
            5,
            4096,
            Some(0),
        )
        .await
        .unwrap();
    assert_eq!(pronoun_ref["degraded"], true, "{pronoun_ref}");
    let pro_turn_ids: Vec<&str> = pronoun_ref["turns"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["turn_id"].as_str())
        .collect();
    assert!(pro_turn_ids.contains(&"hz_budget"), "{pronoun_ref}");
    assert!(!pro_turn_ids.contains(&"reno_budget"), "{pronoun_ref}");

    let explicit_switch = recall
        .search_private_context_with_timeout(s, "客厅装修预算多少？", 5, 4096, Some(0))
        .await
        .unwrap();
    let sw_turn_ids: Vec<&str> = explicit_switch["turns"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["turn_id"].as_str())
        .collect();
    assert_eq!(sw_turn_ids, vec!["reno_budget"], "{explicit_switch}");
}

#[tokio::test]
async fn private_context_subday_date_expressions_isolate_target_day_in_model_and_fallback() {
    use chrono::{Datelike, Days, Local, Months, TimeZone};

    let (dir, store) = store().await;
    let s = scope("agent-subday");

    turn(&store, &s, "t_last_wed", "上周三上午联系宽带客服报价199元").await;
    turn(&store, &s, "t_last_mon_5", "上月五号上午确认客厅装修预算八万元").await;
    turn(&store, &s, "t_today", "今天上午整理了周末买菜清单").await;

    let today = Local::now().date_naive();
    let last_wed = today
        .checked_sub_days(Days::new(
            7 + u64::from(today.weekday().num_days_from_monday()),
        ))
        .unwrap()
        .checked_add_days(Days::new(2))
        .unwrap();
    let last_mon_5 = today
        .with_day(1)
        .unwrap()
        .checked_sub_months(Months::new(1))
        .unwrap()
        .with_day(5)
        .unwrap();

    let day_mid_ms = |d: chrono::NaiveDate, hour: u32| -> i64 {
        let dt = d.and_hms_opt(hour, 30, 0).unwrap();
        Local
            .from_local_datetime(&dt)
            .earliest()
            .unwrap()
            .timestamp_millis()
    };

    let conn = rusqlite::Connection::open(dir.path().join("memory.sqlite")).unwrap();
    for (tid, ts) in [
        ("t_last_wed", day_mid_ms(last_wed, 9)),
        ("t_last_mon_5", day_mid_ms(last_mon_5, 10)),
        ("t_today", day_mid_ms(today, 9)),
    ] {
        conn.execute(
            "UPDATE private_messages SET created_at_ms=?1 WHERE turn_id=?2",
            rusqlite::params![ts, tid],
        )
        .unwrap();
        conn.execute(
            "UPDATE turns SET created_at_ms=?1, completed_at_ms=?1 WHERE turn_id=?2",
            rusqlite::params![ts, tid],
        )
        .unwrap();
    }
    drop(conn);

    for model_term in ["上周三上午九点半", "上周三上午", "上周三"] {
        let m = model(json!({
            "date_term": [model_term],
            "keywords": ["宽带"]
        }));
        let recall = Recall::new(store.clone(), m, RecallConfig::default()).unwrap();
        let res = recall
            .search_private_context(s.clone(), "上周三上午九点半说的宽带报价是多少？", 5, 4096)
            .await
            .unwrap();
        assert_eq!(res["degraded"], false, "term={model_term} res={res}");
        let ids: Vec<&str> = res["turns"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["turn_id"].as_str())
            .collect();
        assert_eq!(ids, vec!["t_last_wed"], "term={model_term} res={res}");
    }

    let fb_recall = Recall::new(
        store.clone(),
        model(json!({"invalid": true})),
        RecallConfig::default(),
    )
    .unwrap();

    let fb_wed = fb_recall
        .search_private_context_with_timeout(
            s.clone(),
            "上周三上午和下午都聊了什么？",
            5,
            4096,
            Some(0),
        )
        .await
        .unwrap();
    assert_eq!(fb_wed["degraded"], true, "{fb_wed}");
    let wed_ids: Vec<&str> = fb_wed["turns"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["turn_id"].as_str())
        .collect();
    assert_eq!(wed_ids, vec!["t_last_wed"], "{fb_wed}");

    let fb_m5 = fb_recall
        .search_private_context_with_timeout(
            s.clone(),
            "上月五号上午十点聊的装修预算多少？",
            5,
            4096,
            Some(0),
        )
        .await
        .unwrap();
    assert_eq!(fb_m5["degraded"], true, "{fb_m5}");
    let m5_ids: Vec<&str> = fb_m5["turns"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["turn_id"].as_str())
        .collect();
    assert_eq!(m5_ids, vec!["t_last_mon_5"], "{fb_m5}");
}

#[tokio::test]
async fn fused_recall_never_invokes_model_across_all_four_channels() {
    let (_dir, store) = store().await;
    let s = scope("uclaw");
    seed_memories(
        &store,
        &s,
        vec![memory(
            "pm_fused_01",
            "大金中央空调夜间睡眠模式设定26度低风静音。",
            MemoryKind::Memory,
        )],
        vec![],
    )
    .await;
    turn(
        &store,
        &s,
        "t_fused_hist",
        "大金中央空调保修期6年，售后电话400-820-1081。",
    )
    .await;
    turn(&store, &s, "t_fused_lead", "刚聊到大金中央空调制冷。").await;
    let spy = Arc::new(ReplyModel {
        reply: json!({"ids":["c0"]}),
        calls: AtomicUsize::new(0),
        delay: Duration::ZERO,
    });
    let recall = Recall::new(store, spy.clone(), RecallConfig::default()).unwrap();
    let res = recall
        .fused_recall_with_options(
            s,
            "它的保修期和夜间睡眠设定是多少？",
            2,
            5,
            4096,
            Some(agent_session_service::lang::Lang::ZhHans),
        )
        .await
        .unwrap();
    assert_eq!(spy.calls.load(Ordering::SeqCst), 0, "fused recall must never call LLM");
    assert_eq!(res["model_free"], true, "{res}");
    assert_eq!(res["model_invocations"], 0, "{res}");
    assert_eq!(res["degraded"], false, "{res}");
    assert!(
        res["private_memory"]["memories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "pm_fused_01"),
        "{res}"
    );
    assert!(
        res["private_context"]["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["turn_id"] == "t_fused_hist"),
        "{res}"
    );
    assert!(
        !res["private_context"]["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["turn_id"] == "t_fused_lead"),
        "{res}"
    );
}
