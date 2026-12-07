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
    for (ordinal, role, text, final_message) in [
        (0, Role::User, user, false),
        (1, Role::Assistant, "已处理", true),
    ] {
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
                    final_message,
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
                    })
                },
                summary: None,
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
    for (ordinal, role, text, final_message) in [
        (0, Role::User, "开卧室灯", false),
        (1, Role::Assistant, "哪一层？", false),
        (2, Role::User, "二楼", false),
        (3, Role::Assistant, "已打开", true),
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
                    final_message,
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
                final_message: false,
            },
        )
        .await
        .unwrap();
    let model = model(json!({}));
    let recall = Recall::new(store.clone(), model.clone(), RecallConfig::default()).unwrap();
    let public = recall.public_context(scope("uclaw")).await.unwrap();
    assert_eq!(public["recent_turns"].as_array().unwrap().len(), 2);
    assert_eq!(public["recent_turns"][0]["turn_id"], "clarify");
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
        2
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
                    "c0": {
                        "text": "我周四去青桐工坊学习木工，需带护目镜。",
                        "create_time": "1970/01/01",
                    }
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
            assert_eq!(candidate["text"], "用户下周有个会议");
            assert_eq!(candidate["create_time"], "2026/09/30");
            assert!(candidate.get("validity_date").is_none());
            assert!(candidate.get("recall_triggers").is_none());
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
            timeout_ms: 600,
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
    assert!(state.entries.len() <= agent_session_service::contract::MEMORY_ITEMS);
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

    // Empty date_term searches globally across all dates, ordered chronologically in output.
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

    // Explicit or inferred "今天" restricts to today only.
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
    for (query, term, degraded) in [
        ("今天说的会议", "今天", false),
        ("上午说的会议", "今天", false),
        ("会议", "今天", true),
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
        assert_eq!(got["degraded"], degraded, "{query}: {got}");
        if !degraded {
            assert_eq!(got["plan"]["date_term"], json!(["今天"]));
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

    // timeout_ms = 0 and negative values bypass the LLM completely and run FTS5+BM25 fallback.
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

    // Timeout on slow model triggers deadline_exceeded fallback and still finds matching turns.
    let timed_out = recall
        .search_private_context_with_timeout(s.clone(), "耶加雪菲咖啡豆", 10, 4096, Some(40))
        .await
        .unwrap();
    assert_eq!(slow.calls.load(Ordering::SeqCst), 1);
    assert_eq!(timed_out["degraded"], true);
    assert_eq!(timed_out["reason"], "deadline_exceeded");
    assert_eq!(timed_out["retrieval_method"], "fts5_bm25_fallback");
    assert_eq!(timed_out["turn_count"], 2, "{timed_out}");

    // max_bytes caps the returned turns cleanly.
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
