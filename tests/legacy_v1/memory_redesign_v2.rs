mod extraction_support;
use agent_session_service::{contract::*, shared::Policy};
use extraction_support::admit_extraction;
use serde_json::json;
fn state(agent: &str) -> JobSnapshot {
    JobSnapshot {
        dream: Default::default(),
        job: Job {
            message_seq: 1,
            id: 1,
            scope: Scope {
                owner_id: "owner".into(),
                home_id: "home".into(),
                thread_id: "thread".into(),
                agent_id: agent.into(),
            },
            turn_id: "turn".into(),
            kind: "memory".into(),
            generation: 0,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "turn".into(),
            completed_at_ms: now_ms(),
            messages: vec![Message {
                seq: 1,
                created_at_ms: now_ms(),
                memory_extracted: false,
                input: MessageInput {
                    message_id: "message".into(),
                    turn_id: "turn".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: "宝宝房就是次卧。我每周三去游泳。".into(),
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
fn extract_routes_cannot_cross_memory_ownership() {
    let p = Policy::defaults().unwrap();
    let shared = json!({"shared":[{"category":"device_aliases","operation":"upsert","value":[{"alias":"宝宝房","map":"次卧"}],"evidence":"宝宝房就是次卧","replaces":[]}]});
    let private = json!({"private":[{"operation":"upsert","text":"我每周三去游泳","evidence":"我每周三去游泳","target_ids":[]}]});
    assert!(admit_extraction(&state("uclaw"), shared.clone(), &p).is_err());
    assert!(admit_extraction(&state(DEFAULT_PUBLIC_AGENT), private.clone(), &p).is_err());
    let public = admit_extraction(&state(DEFAULT_PUBLIC_AGENT), shared, &p).unwrap();
    assert_eq!(public.shared.len(), 1);
    assert!(public.private.is_none());
    let private = admit_extraction(&state("uclaw"), private, &p).unwrap();
    assert!(private.shared.is_empty());
    assert_eq!(private.private.unwrap().entries.len(), 1);
}

#[test]
fn complete_user_statement_survives_model_added_terminal_punctuation() {
    let mut snapshot = state("uclaw");
    snapshot.turn.messages[0].input.content = "我准备学习园艺".into();
    let update = admit_extraction(
        &snapshot,
        json!({"private":[{"operation":"upsert","text":"我准备学习园艺。","evidence":"我准备学习园艺。","target_ids":[]}]}),
        &Policy::defaults().unwrap(),
    ).unwrap();
    assert!(update.memory_extracted);
    let private = update.private.unwrap();
    assert_eq!(private.entries.len(), 1);
    assert_eq!(private.entries[0].text, "我准备学习园艺。");
    assert_eq!(private.entries[0].evidence, "我准备学习园艺");
}

fn entry(id: &str, text: &str, tier: MemoryTier, now: i64, age: i64, access: u64) -> MemoryEntry {
    let at = now - age * 86_400_000;
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        tier,
        created_at_ms: at,
        updated_at_ms: at,
        last_accessed_at_ms: at,
        source_thread_id: "thread".into(),
        source_turn_id: "turn".into(),
        user_asserted: true,
        evidence: text.into(),
        superseded_by: None,
        usage: MemoryUsage {
            access_count: access,
            ..Default::default()
        },
    }
}
#[test]
fn decay_score_and_both_capacity_limits_follow_frequency_times_age() {
    use agent_session_service::tiering::{enforce_at, score};
    let now = 50 * 86_400_000;
    let old = entry(
        "frequent",
        &"x".repeat(1000),
        MemoryTier::Active,
        now,
        10,
        10,
    );
    assert!((score(&old, now) - 10.0 * (-1.0_f64).exp()).abs() < 1e-10);
    let recent = entry("new", &"y".repeat(1000), MemoryTier::Active, now, 0, 1);
    let weak = entry("weak", &"z".repeat(1000), MemoryTier::Active, now, 5, 1);
    let mut memory = MemorySnapshot {
        entries: vec![old, recent, weak],
        ..Default::default()
    };
    enforce_at(&mut memory, now);
    assert_eq!(
        memory.entries.iter().find(|m| m.id == "weak").unwrap().tier,
        MemoryTier::Outdated
    );
    assert!(memory_bytes(&memory.entries, MemoryTier::Active) <= 2048);
    memory.entries.clear();
    for i in 0..11 {
        memory.entries.push(entry(
            &format!("cold-{i}"),
            &"a".repeat(1000),
            MemoryTier::Outdated,
            now,
            if i == 0 { 20 } else { 1 },
            if i == 0 { 100 } else { 1 },
        ));
    }
    enforce_at(&mut memory, now);
    assert!(memory.entries.iter().any(|m| m.id == "cold-0"));
    assert_eq!(memory.entries.len(), 10);
    assert!(memory_bytes(&memory.entries, MemoryTier::Outdated) <= 10240);
    assert_eq!(MemoryUsage::default().access_count, 1);
}
#[test]
fn bm25_and_hybrid_never_return_unmatched_or_superseded_memories() {
    use agent_session_service::retrieval::rank;
    let now = now_ms();
    let mut entries = vec![
        entry(
            "relevant",
            "我的相机保修凭证在蓝色文件夹",
            MemoryTier::Outdated,
            now,
            3,
            1,
        ),
        entry(
            "popular",
            "我每周六去攀岩",
            MemoryTier::Active,
            now,
            0,
            10000,
        ),
    ];
    assert_eq!(rank("相机保修", &entries, false, now, 5)[0].id, "relevant");
    assert_eq!(rank("相机保修", &entries, true, now, 5).len(), 1);
    assert!(rank("量子纠缠", &entries, true, now, 5).is_empty());
    entries[0].superseded_by = Some("replacement".into());
    assert!(rank("相机保修", &entries, true, now, 5).is_empty());
}

use agent_session_service::{
    error::{Error, Result},
    model::Model,
    recall::{Recall, RecallConfig},
    store::Store,
};
use async_trait::async_trait;
use serde_json::Value;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
struct Capture {
    input: Mutex<Option<Value>>,
    delay: Duration,
}
#[async_trait]
impl Model for Capture {
    async fn complete(&self, task: &str, input: Value, _budget: Duration) -> Result<Value> {
        assert_eq!(task, "select_memory");
        *self.input.lock().unwrap() = Some(input);
        tokio::time::sleep(self.delay).await;
        if self.delay.is_zero() {
            Ok(json!({"ids":[]}))
        } else {
            Err(Error::Model)
        }
    }
}
async fn seeded(entries: Vec<MemoryEntry>) -> (Store, Scope) {
    let store = Store::open(":memory:").await.unwrap();
    let s = state("uclaw");
    let scope = s.job.scope;
    store
        .append(scope.clone(), s.turn.messages[0].input.clone())
        .await
        .unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    (store, scope)
}
#[tokio::test]
async fn model_receives_all_active_and_only_five_bm25_cold_entries() {
    let now = now_ms();
    let mut entries = vec![];
    for i in 0..40 {
        entries.push(entry(
            &format!("hot{i}"),
            &format!("长期项目资料归档位置 {i}"),
            MemoryTier::Active,
            now,
            0,
            1,
        ));
    }
    for i in 0..9 {
        entries.push(entry(
            &format!("cold{i}"),
            &format!("相机保修凭证放在编号 {i} 文件夹"),
            MemoryTier::Outdated,
            now,
            0,
            1,
        ));
    }
    let (store, scope) = seeded(entries).await;
    let model = Arc::new(Capture {
        input: Mutex::new(None),
        delay: Duration::ZERO,
    });
    let recall = Recall::new(store, model.clone(), RecallConfig::default()).unwrap();
    recall
        .private_memory(scope, "相机保修凭证在哪里")
        .await
        .unwrap();
    let input = model.input.lock().unwrap();
    let candidates = input.as_ref().unwrap()["candidates"].as_object().unwrap();
    assert_eq!(candidates.len(), 45);
    assert_eq!(
        candidates
            .values()
            .filter(|v| v.as_str().unwrap().contains("长期项目"))
            .count(),
        40
    );
}
#[tokio::test]
async fn timeout_hybrid_uses_whole_cold_store_and_increments_access_once() {
    let now = now_ms();
    let mut entries = vec![];
    for i in 0..8 {
        entries.push(entry(
            &format!("cold{i}"),
            &format!("相机保修凭证编号 {i}"),
            MemoryTier::Outdated,
            now,
            0,
            if i == 7 { 100 } else { 1 },
        ));
    }
    let (store, scope) = seeded(entries).await;
    let model = Arc::new(Capture {
        input: Mutex::new(None),
        delay: Duration::from_secs(10),
    });
    let recall = Recall::new(
        store.clone(),
        model,
        RecallConfig {
            timeout_ms: 100,
            ..Default::default()
        },
    )
    .unwrap();
    let start = std::time::Instant::now();
    let result = recall
        .private_memory(scope.clone(), "相机保修凭证在哪里")
        .await
        .unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(result["degraded"], true);
    assert_eq!(result["memories"].as_array().unwrap().len(), 5);
    assert_eq!(result["memories"][0]["id"], "cold7");
    let memory = store.private(scope).await.unwrap();
    let selected = memory.entries.iter().find(|m| m.id == "cold7").unwrap();
    assert_eq!(selected.usage.access_count, 101);
    assert_eq!(selected.usage.recall_count, 1);
    assert_eq!(selected.tier, MemoryTier::Active);
}

struct Dream {
    verify: bool,
}
#[async_trait]
impl Model for Dream {
    async fn complete(&self, task: &str, _input: Value, _budget: Duration) -> Result<Value> {
        match task {
            "cold_conflicts" => Ok(json!({"conflicts":[{"outdated_id":"c0","active_id":"a0"}]})),
            "cold_conflict_verify" => {
                Ok(json!({"accepted_ids":if self.verify {vec!["p0"]}else{vec![]}}))
            }
            "context_relevance" => Ok(json!({"ids":["c0"]})),
            _ => Err(Error::Model),
        }
    }
}
#[tokio::test]
async fn dream_conflict_cleanup_requires_review_and_respects_update_order() {
    use agent_session_service::memory_stages::cold_conflicts;
    let now = now_ms();
    let mut memory = MemorySnapshot {
        entries: vec![
            entry("cold", "项目预算是五百元", MemoryTier::Outdated, now, 5, 1),
            entry("hot", "项目预算改为八百元", MemoryTier::Active, now, 0, 1),
        ],
        ..Default::default()
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    cold_conflicts::maintain(&Dream { verify: false }, &mut memory, deadline)
        .await
        .unwrap();
    assert_eq!(memory.entries.len(), 2);
    cold_conflicts::maintain(&Dream { verify: true }, &mut memory, deadline)
        .await
        .unwrap();
    assert_eq!(memory.entries.len(), 1);
    assert_eq!(memory.entries[0].id, "hot");
    memory.entries.push(entry(
        "newer-cold",
        "项目预算改为一千元",
        MemoryTier::Outdated,
        now + 1,
        0,
        1,
    ));
    cold_conflicts::maintain(&Dream { verify: true }, &mut memory, deadline)
        .await
        .unwrap();
    assert_eq!(memory.entries.len(), 2);
}
#[test]
fn context_promotion_retains_age_and_increments_global_accesses() {
    use agent_session_service::memory_stages::thermal;
    let now = now_ms();
    let mut memory = MemorySnapshot {
        entries: vec![entry(
            "cold",
            "相机保修凭证",
            MemoryTier::Outdated,
            now,
            20,
            3,
        )],
        ..Default::default()
    };
    thermal::apply(&mut memory, &["cold".into()], json!({"ids":["c0"]}), now).unwrap();
    let m = &memory.entries[0];
    assert_eq!(m.tier, MemoryTier::Active);
    assert_eq!(m.usage.access_count, 4);
    assert_eq!(m.usage.recall_count, 0);
    assert!((agent_session_service::tiering::score(m, now) - 4.0 * (-2.0f64).exp()).abs() < 1e-12);
}

#[tokio::test]
async fn persistence_rejects_cross_route_writes_without_partial_commit() {
    for agent in ["uclaw", DEFAULT_PUBLIC_AGENT] {
        let store = Store::open(":memory:").await.unwrap();
        let state = state(agent);
        let scope = state.job.scope;
        store
            .append(scope.clone(), state.turn.messages[0].input.clone())
            .await
            .unwrap();
        let job = store.claim_job_kind("memory").await.unwrap().unwrap();
        let invalid = if agent == DEFAULT_PUBLIC_AGENT {
            MaintenanceUpdate {
                private: Some(MemorySnapshot::default()),
                ..Default::default()
            }
        } else {
            MaintenanceUpdate {
                shared: vec![SharedUpdate {
                    category: "locale_preference".into(),
                    value: json!({"locale":"en"}),
                    expected_revision: 0,
                }],
                ..Default::default()
            }
        };
        assert!(store.finish_job(job, invalid).await.is_err());
        assert!(store.shared(scope.clone()).await.unwrap().is_empty());
        assert!(store.private(scope).await.unwrap().entries.is_empty());
    }
}
#[tokio::test]
async fn default_model_deadline_falls_back_at_two_seconds() {
    let now = now_ms();
    let (store, scope) = seeded(vec![entry(
        "fact",
        "相机保修凭证放在蓝色文件夹",
        MemoryTier::Active,
        now,
        0,
        1,
    )])
    .await;
    let model = Arc::new(Capture {
        input: Mutex::new(None),
        delay: Duration::from_secs(30),
    });
    let recall = Recall::new(store, model, RecallConfig::default()).unwrap();
    let start = std::time::Instant::now();
    let result = recall.private_memory(scope, "相机保修凭证").await.unwrap();
    assert!(start.elapsed() >= Duration::from_millis(1950));
    assert!(start.elapsed() < Duration::from_millis(2400));
    assert_eq!(result["retrieval_method"], "bm25_decay_fallback");
    assert_eq!(result["memories"][0]["id"], "fact");
}
#[test]
fn two_hundred_writes_preserve_exact_score_order_during_capacity_pressure() {
    use agent_session_service::tiering::{compare, enforce_at};
    let now = 200 * 86_400_000;
    let mut memory = MemorySnapshot::default();
    for i in 0..200 {
        memory.entries.push(entry(
            &format!("m{i:03}"),
            &format!("档案 {i} {}", "可验证事实".repeat(15)),
            MemoryTier::Active,
            now,
            i % 30,
            1 + (i % 7) as u64,
        ));
        let before = memory.clone();
        enforce_at(&mut memory, now);
        assert!(memory_bytes(&memory.entries, MemoryTier::Active) <= 2048);
        assert!(memory_bytes(&memory.entries, MemoryTier::Outdated) <= 10240);
        for demoted in before.entries.iter().filter(|m| {
            m.tier == MemoryTier::Active
                && memory
                    .entries
                    .iter()
                    .all(|new| new.id != m.id || new.tier != MemoryTier::Active)
        }) {
            assert!(memory
                .entries
                .iter()
                .filter(|m| m.tier == MemoryTier::Active)
                .all(|hot| compare(hot, demoted, now).is_ge()));
        }
        for deleted in before
            .entries
            .iter()
            .filter(|m| memory.entries.iter().all(|new| new.id != m.id))
        {
            assert!(memory
                .entries
                .iter()
                .filter(|m| m.tier == MemoryTier::Outdated)
                .all(|cold| compare(cold, deleted, now).is_ge()));
        }
    }
}
#[tokio::test]
async fn migration_initializes_access_count_from_actual_recalls_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.sqlite");
    let store = Store::open(&path).await.unwrap();
    drop(store);
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute(
            "INSERT INTO private_state(owner_id,home_id,agent_id) VALUES('owner','home','uclaw')",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,tier,created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,usage_json) VALUES('owner','home','uclaw','fact','每周游泳','active',1,1,1,'thread','turn',1,'每周游泳','{\"recall_count\":4}')",[]).unwrap();
        db.execute_batch("ALTER TABLE private_state DROP COLUMN dream_cursor; ALTER TABLE jobs DROP COLUMN extraction_done; ALTER TABLE jobs DROP COLUMN dream_through_seq; DROP INDEX public_dream; PRAGMA user_version=6;").unwrap();
    }
    let scope = state("uclaw").job.scope;
    let store = Store::open(&path).await.unwrap();
    let memory = store.private(scope.clone()).await.unwrap();
    assert_eq!(memory.entries[0].usage.access_count, 5);
    drop(store);
    let reopened = Store::open(&path).await.unwrap();
    assert_eq!(
        reopened.private(scope).await.unwrap().entries[0]
            .usage
            .access_count,
        5
    );
    assert!(state("master_agent").job.scope.validate().is_err());
}

#[test]
fn deterministic_reconcile_cannot_discard_uncovered_clauses_of_old_fact() {
    let now = now_ms();
    let mut memory = MemorySnapshot {
        entries: vec![
            entry(
                "old",
                "银杏项目的预算是六百元，验收负责人是周宁",
                MemoryTier::Outdated,
                now,
                1,
                1,
            ),
            entry(
                "current",
                "银杏项目的预算改为九百元",
                MemoryTier::Active,
                now,
                0,
                1,
            ),
        ],
        ..Default::default()
    };
    agent_session_service::private_policy::rules()
        .unwrap()
        .reconcile(&mut memory);
    assert!(
        memory.entries[0].superseded_by.is_none(),
        "whole-row supersession must not discard an independent responsible-person fact"
    );
}

#[tokio::test]
async fn semantic_merge_retains_maximum_source_access_frequency() {
    struct Verify;
    #[async_trait]
    impl Model for Verify {
        async fn complete(&self, task: &str, _input: Value, _budget: Duration) -> Result<Value> {
            assert_eq!(task, "note_verify");
            Ok(json!({"accepted_ids":["s0"]}))
        }
    }
    let now = now_ms();
    let mut memory = MemorySnapshot {
        entries: vec![
            entry("a", "我周六去工坊学习木工", MemoryTier::Active, now, 0, 2),
            entry(
                "b",
                "我去工坊学习木工要带护目镜",
                MemoryTier::Active,
                now,
                0,
                9,
            ),
        ],
        ..Default::default()
    };
    agent_session_service::memory_stages::merge::apply(
        &Verify,
        &mut memory,
        vec![agent_session_service::memory_stages::merge::Merge {
            source_ids: vec!["a".into(), "b".into()],
            text: "我周六去工坊学习木工，要带护目镜".into(),
        }],
        tokio::time::Instant::now() + Duration::from_secs(5),
    )
    .await
    .unwrap();
    let merged = memory
        .entries
        .iter()
        .find(|m| m.tier == MemoryTier::Active)
        .unwrap();
    assert_eq!(merged.usage.access_count, 9);
}

#[tokio::test]
async fn maintenance_calls_exactly_one_owned_extraction_task() {
    struct RouteModel {
        public: bool,
        calls: Mutex<Vec<String>>,
    }
    #[async_trait]
    impl Model for RouteModel {
        async fn complete(&self, task: &str, input: Value, _budget: Duration) -> Result<Value> {
            self.calls.lock().unwrap().push(task.into());
            if self.public {
                assert_eq!(task, "extract_public_memory");
                assert!(input.get("existing_shared").is_some());
                Ok(json!({"shared":[]}))
            } else {
                assert_eq!(task, "extract_private_memory");
                assert!(input.get("existing_shared").is_none());
                assert!(input.get("eligible_shared_upserts").is_none());
                Ok(json!({"private":[]}))
            }
        }
    }
    for agent in [DEFAULT_PUBLIC_AGENT, "uclaw"] {
        let model = Arc::new(RouteModel {
            public: agent == DEFAULT_PUBLIC_AGENT,
            calls: Mutex::new(vec![]),
        });
        let worker = agent_session_service::lifecycle::Maintenance {
            store: Store::open(":memory:").await.unwrap(),
            model: model.clone(),
            policy: Arc::new(Policy::defaults().unwrap()),
            config: Default::default(),
            wake: Arc::new(tokio::sync::Notify::new()),
        };
        let update = worker.process(&state(agent)).await.unwrap();
        assert!(update.private.is_none());
        assert!(update.shared.is_empty());
        assert_eq!(model.calls.lock().unwrap().len(), 1);
    }
}
#[tokio::test]
async fn private_queue_is_not_canceled_by_public_memory_clear() {
    let store = Store::open(":memory:").await.unwrap();
    let private = state("uclaw");
    let public = state(DEFAULT_PUBLIC_AGENT);
    store
        .append(
            private.job.scope.clone(),
            private.turn.messages[0].input.clone(),
        )
        .await
        .unwrap();
    store
        .append(
            public.job.scope.clone(),
            public.turn.messages[0].input.clone(),
        )
        .await
        .unwrap();
    store
        .clear_memory(public.job.scope.clone(), true)
        .await
        .unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job.job.scope.agent_id, "uclaw");
    assert_eq!(
        job.turn.messages[0].input.content,
        private.turn.messages[0].input.content
    );
}

#[tokio::test]
async fn agreement_by_two_models_cannot_delete_similar_plans_at_different_places() {
    let now = now_ms();
    let mut memory = MemorySnapshot {
        entries: vec![
            entry(
                "cold",
                "我计划在北辰书院参加书法课程，每周三练习楷书",
                MemoryTier::Outdated,
                now,
                5,
                1,
            ),
            entry(
                "hot",
                "我计划在南溪书院参加书法课程，每周三练习楷书",
                MemoryTier::Active,
                now,
                0,
                1,
            ),
        ],
        ..Default::default()
    };
    agent_session_service::memory_stages::cold_conflicts::maintain(
        &Dream { verify: true },
        &mut memory,
        tokio::time::Instant::now() + Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(
        memory.entries.len(),
        2,
        "semantic agreement is not evidence of a same-subject replacement"
    );
}

#[tokio::test]
async fn cold_delete_preserves_uncovered_constraints_even_when_both_models_agree() {
    let now = now_ms();
    let mut memory = MemorySnapshot {
        entries: vec![
            entry(
                "cold",
                "我的备用电池放在客厅柜子，充电时不能使用快充模式",
                MemoryTier::Outdated,
                now,
                5,
                1,
            ),
            entry(
                "hot",
                "我的备用电池现在改放在书房抽屉",
                MemoryTier::Active,
                now,
                0,
                1,
            ),
        ],
        ..Default::default()
    };
    agent_session_service::memory_stages::cold_conflicts::maintain(
        &Dream { verify: true },
        &mut memory,
        tokio::time::Instant::now() + Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(memory.entries.len(), 2);
}

#[tokio::test]
async fn timeout_fallback_handles_full_hot_and_cold_byte_windows() {
    let now = now_ms();
    let mut entries = vec![];
    for (tier, count, bytes) in [
        (MemoryTier::Active, 16, 128),
        (MemoryTier::Outdated, 64, 160),
    ] {
        for i in 0..count {
            let mut text = if i == 0 {
                "相机保修凭证在蓝色文件夹".to_owned()
            } else {
                format!("档案项目编号{i}的长期记录")
            };
            text.push_str(&"x".repeat(bytes - 1 - text.len()));
            entries.push(entry(
                &format!("{tier:?}{i}"),
                &text,
                tier.clone(),
                now,
                0,
                1,
            ));
        }
    }
    assert_eq!(memory_bytes(&entries, MemoryTier::Active), 2048);
    assert_eq!(memory_bytes(&entries, MemoryTier::Outdated), 10240);
    let (store, scope) = seeded(entries).await;
    let model = Arc::new(Capture {
        input: Mutex::new(None),
        delay: Duration::from_secs(30),
    });
    let recall = Recall::new(
        store,
        model,
        RecallConfig {
            timeout_ms: 100,
            ..Default::default()
        },
    )
    .unwrap();
    let start = std::time::Instant::now();
    let response = recall
        .private_memory(scope, "相机保修凭证在哪里")
        .await
        .unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(response["retrieval_method"], "bm25_decay_fallback");
    assert_eq!(response["memories"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn explicit_query_disambiguates_near_identical_memory_subjects() {
    struct SelectBoth;
    #[async_trait]
    impl Model for SelectBoth {
        async fn complete(&self, _: &str, _: Value, _: Duration) -> Result<Value> {
            Ok(json!({"ids":["c0","c1"]}))
        }
    }
    let now = now_ms();
    let (store, scope) = seeded(vec![
        entry(
            "a",
            "我在北辰书院参加书法课程，每周三练习",
            MemoryTier::Active,
            now,
            0,
            1,
        ),
        entry(
            "b",
            "我在南溪书院参加书法课程，每周三练习",
            MemoryTier::Active,
            now,
            0,
            1,
        ),
    ])
    .await;
    let recall = Recall::new(store, Arc::new(SelectBoth), RecallConfig::default()).unwrap();
    assert_eq!(
        recall
            .private_memory(scope.clone(), "北辰书法课程有什么安排")
            .await
            .unwrap()["memories"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        recall
            .private_memory(scope.clone(), "北辰和南溪书法课程的安排")
            .await
            .unwrap()["memories"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        recall
            .private_memory(scope, "书法课程都有什么安排")
            .await
            .unwrap()["memories"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
