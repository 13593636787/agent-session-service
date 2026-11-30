use agent_session_service::{
    contract::*, error::Result, lifecycle::Maintenance, model::Model, shared::Policy, store::Store,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

fn snapshot(text: &str) -> JobSnapshot {
    JobSnapshot {
        dream: Default::default(),
        job: Job {
            id: 1,
            message_seq: 1,
            scope: Scope {
                owner_id: "owner".into(),
                home_id: "home".into(),
                thread_id: "thread".into(),
                agent_id: "planner".into(),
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
fn memory(id: &str, text: &str, tier: MemoryTier) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        tier,
        created_at_ms: 1,
        updated_at_ms: 1,
        last_accessed_at_ms: 1,
        source_thread_id: "old".into(),
        source_turn_id: "old".into(),
        user_asserted: true,
        evidence: text.into(),
        superseded_by: None,
        usage: Default::default(),
    }
}
struct Proposals {
    output: Value,
    accept: bool,
    calls: Mutex<Vec<(String, Value)>>,
}
#[async_trait]
impl Model for Proposals {
    async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
        self.calls
            .lock()
            .unwrap()
            .push((task.into(), input.clone()));
        Ok(match task {
            "profile_stability" => {
                json!({"classifications":input["candidates"].as_array().unwrap().iter().map(|v|json!({"id":v["id"],"subject":"unknown","persistence":"unknown"})).collect::<Vec<_>>()})
            }
            "profile_maintain" => {
                json!({"promote_ids":[],"remove_ids":[],"demote_ids":[]})
            }
            "extract_private_memory" => self.output.clone(),
            "private_change_verify" => {
                json!({"accepted_ids": if self.accept { input["changes"].as_array().unwrap().iter().map(|v|v["id"].clone()).collect::<Vec<_>>() } else { vec![] }})
            }
            "dream_consolidate" => json!({"merges":[]}),
            "cold_conflicts" => json!({"conflicts":[]}),
            "context_relevance" => json!({"ids":[]}),
            _ => panic!("unexpected model stage: {task}"),
        })
    }
}
async fn worker(model: Arc<Proposals>) -> Maintenance {
    Maintenance {
        store: Store::open(":memory:").await.unwrap(),
        model,
        policy: Arc::new(Policy::defaults().unwrap()),
        config: Default::default(),
        wake: Arc::new(tokio::sync::Notify::new()),
    }
}
#[tokio::test]
async fn extract_reads_current_profile_and_active_and_skips_duplicates() {
    let mut state = snapshot("我每周日去跑步");
    state.private.entries = vec![
        memory("name", "我叫林安", MemoryTier::Profile),
        memory("run", "我每周日去跑步", MemoryTier::Active),
    ];
    let model = Arc::new(Proposals {
        output: json!({"private":[]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let update = worker(model.clone()).await.process(&state).await.unwrap();
    assert!(!update.memory_extracted);
    let calls = model.calls.lock().unwrap();
    let input = &calls
        .iter()
        .find(|(task, _)| task == "extract_private_memory")
        .unwrap()
        .1;
    assert_eq!(input["profile"][0]["text"], "我叫林安");
    assert_eq!(input["active"][0]["text"], "我每周日去跑步");
    assert!(!calls.iter().any(|(task, _)| task == "active_conflicts"));
}
#[tokio::test]
async fn long_message_persists_concise_supported_fact_not_original_paragraph() {
    let text = format!(
        "{}以后制定旅行计划时优先考虑公共交通，因为我不自驾",
        "这段只是重复的讨论背景。".repeat(350)
    );
    let state = snapshot(&text);
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":[],"text":"我不自驾，旅行优先公共交通","evidence":"以后制定旅行计划时优先考虑公共交通，因为我不自驾"}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model)
        .await
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].text, "我不自驾，旅行优先公共交通");
    assert!(memory_bytes(&result.entries, MemoryTier::Active) < 100);
}
#[tokio::test]
async fn rejected_summary_cannot_mutate_memory_or_mark_the_message() {
    let state = snapshot("我不自驾，旅行优先公共交通");
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":[],"text":"我喜欢自驾旅行","evidence":"我不自驾，旅行优先公共交通"}]}),
        accept: false,
        calls: Mutex::new(vec![]),
    });
    assert!(worker(model).await.process(&state).await.is_err());
}

#[tokio::test]
async fn update_keeps_independent_constraints_and_usage_without_second_planner() {
    let mut state = snapshot("聚餐改到周日，其他安排不变。");
    let mut old = memory("dinner", "家庭聚餐周六举行，不吃花生", MemoryTier::Active);
    old.usage.access_count = 8;
    old.usage.recall_count = 7;
    state.private.entries.push(old);
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":["c0"],"text":"家庭聚餐周日举行，不吃花生","evidence":"聚餐改到周日，其他安排不变。"}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model.clone())
        .await
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap();
    let current = result
        .entries
        .iter()
        .find(|m| m.tier == MemoryTier::Active)
        .unwrap();
    assert_eq!(current.text, "家庭聚餐周日举行，不吃花生");
    assert_eq!(current.usage.access_count, 8);
    assert_eq!(current.usage.recall_count, 7);
    let calls = model.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|(task, _)| task == "extract_private_memory")
            .count(),
        1
    );
    assert!(!calls.iter().any(|(task, _)| task == "active_conflicts"));
}

#[tokio::test]
async fn incomplete_update_is_rejected_atomically() {
    let mut state = snapshot("聚餐改到周日。");
    state.private.entries.push(memory(
        "dinner",
        "家庭聚餐周六举行，不吃花生",
        MemoryTier::Active,
    ));
    let before = state.private.clone();
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":["c0"],"text":"家庭聚餐周日举行","evidence":"聚餐改到周日。"}]}),
        accept: false,
        calls: Mutex::new(vec![]),
    });
    assert!(worker(model).await.process(&state).await.is_err());
    assert_eq!(state.private.entries, before.entries);
}

#[tokio::test]
async fn evidence_bound_rejects_whole_long_message_without_silent_truncation() {
    let text = format!("我长期关注{}", "室内植物养护".repeat(150));
    let state = snapshot(&text);
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":[],"text":"我长期关注室内植物养护","evidence":text}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    assert!(worker(model).await.process(&state).await.is_err());
}

struct DreamReview {
    approve: bool,
}
#[async_trait]
impl Model for DreamReview {
    async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
        Ok(match task {
            "profile_stability" => {
                json!({"classifications":input["candidates"].as_array().unwrap().iter().map(|v|json!({"id":v["id"],"subject":"unknown","persistence":"unknown"})).collect::<Vec<_>>()})
            }
            "profile_maintain" => {
                json!({"promote_ids":[],"remove_ids":[],"demote_ids":[]})
            }
            "dream_consolidate" => {
                assert!(input.get("recent_context").is_none());
                let sources = input["memories"].as_array().unwrap();
                json!({"merges":[{"source_ids":sources.iter().map(|s|s["id"].clone()).collect::<Vec<_>>(),"text":"我的露营帐篷在阁楼，露营炉具在车库"}],"conflicts":[]})
            }
            "note_verify" => json!({"accepted_ids":if self.approve {vec!["s0"]}else{vec![]}}),
            _ => panic!("unexpected task {task}"),
        })
    }
}

#[tokio::test]
async fn dream_merges_related_facts_within_or_across_tiers_after_review() {
    for tiers in [
        [MemoryTier::Active, MemoryTier::Active],
        [MemoryTier::Outdated, MemoryTier::Outdated],
        [MemoryTier::Active, MemoryTier::Outdated],
    ] {
        let state = snapshot("我准备检查露营装备");
        let original = MemorySnapshot {
            entries: vec![
                memory("tent", "我的露营帐篷收纳在阁楼", tiers[0].clone()),
                memory("stove", "我的露营炉具收纳在车库", tiers[1].clone()),
            ],
            ..Default::default()
        };
        for approve in [false, true] {
            let mut result = original.clone();
            agent_session_service::memory_stages::dream::maintain(
                &DreamReview { approve },
                &state,
                &mut result,
                tokio::time::Instant::now() + Duration::from_secs(2),
            )
            .await
            .unwrap();
            if !approve {
                assert_eq!(result.entries, original.entries);
                continue;
            }
            let live = result
                .entries
                .iter()
                .filter(|m| m.superseded_by.is_none())
                .collect::<Vec<_>>();
            assert_eq!(live.len(), 1);
            assert_eq!(live[0].text, "我的露营帐篷在阁楼，露营炉具在车库");
            assert_eq!(
                live[0].tier,
                if tiers.contains(&MemoryTier::Active) {
                    MemoryTier::Active
                } else {
                    MemoryTier::Outdated
                }
            );
            assert!(live[0].evidence.contains("帐篷"));
            assert!(live[0].evidence.contains("炉具"));
        }
    }
}

#[tokio::test]
async fn extraction_preserves_compound_facts_until_dream_semantically_classifies_them() {
    let state = snapshot("我叫许岚，是一名护士，住在宁波。");
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":[],"text":"我叫许岚，是一名护士，住在宁波。","evidence":"我叫许岚，是一名护士，住在宁波。"}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model)
        .await
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].tier, MemoryTier::Active);
    assert_eq!(result.entries[0].text, "我叫许岚，是一名护士，住在宁波。");
}

#[tokio::test]
async fn compound_profile_with_unrecognized_qualifier_cannot_drop_that_qualifier() {
    let text = "我叫许岚，是一名护士，但目前暂停执业";
    let state = snapshot(text);
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":[],"text":text,"evidence":text}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model)
        .await
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap();
    assert!(result
        .entries
        .iter()
        .any(|m| m.text == text && m.tier == MemoryTier::Active));
    assert!(result.entries.iter().all(|m| m.tier != MemoryTier::Profile));
}

#[tokio::test]
async fn same_assertion_fragments_remain_one_self_contained_memory() {
    let text = "我负责社区图书整理，每月盘点一次，借阅记录存电子表格";
    let state = snapshot(text);
    let model = Arc::new(Proposals {
        output: json!({"private":[
            {"operation":"upsert","target_ids":[],"text":"我负责社区图书整理","evidence":"我负责社区图书整理"},
            {"operation":"upsert","target_ids":[],"text":"每月盘点一次","evidence":"每月盘点一次"},
            {"operation":"upsert","target_ids":[],"text":"借阅记录存电子表格","evidence":"借阅记录存电子表格"}
        ]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model)
        .await
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap();
    let live = result
        .entries
        .iter()
        .filter(|m| m.superseded_by.is_none())
        .collect::<Vec<_>>();
    assert_eq!(live.len(), 1);
    for term in ["社区图书", "每月", "电子表格"] {
        assert!(live[0].text.contains(term));
    }
}

#[tokio::test]
async fn factual_rejection_reason_reaches_the_same_extract_retry() {
    struct Corrected;
    #[async_trait]
    impl Model for Corrected {
        async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
            Ok(match task {
                "profile_stability" => {
                    json!({"classifications":input["candidates"].as_array().unwrap().iter().map(|v|json!({"id":v["id"],"subject":"unknown","persistence":"unknown"})).collect::<Vec<_>>()})
                }
                "profile_maintain" => {
                    json!({"promote_ids":[],"remove_ids":[],"demote_ids":[]})
                }
                "extract_private_memory" if input.get("first_rejection").is_none() => {
                    json!({"private":[{"operation":"upsert","target_ids":[],"text":"我每天跑步","evidence":"我每周跑步"}]})
                }
                "private_change_verify" => {
                    json!({"accepted_ids":[],"rejections":[{"id":"p0","reason":"unsupported_fact"}]})
                }
                "extract_private_memory" => {
                    assert_eq!(
                        input["first_rejection"]["original_error"],
                        "private_change_unsupported_fact"
                    );
                    json!({"private":[{"operation":"upsert","target_ids":[],"text":"我每周跑步","evidence":"我每周跑步"}]})
                }
                _ => panic!("unexpected task {task}"),
            })
        }
    }
    let mut w = worker(Arc::new(Proposals {
        output: json!({}),
        accept: false,
        calls: Mutex::new(vec![]),
    }))
    .await;
    w.model = Arc::new(Corrected);
    let result = w
        .process(&snapshot("我每周跑步"))
        .await
        .unwrap()
        .private
        .unwrap();
    assert_eq!(result.entries[0].text, "我每周跑步");
}

#[tokio::test]
async fn independently_named_facts_cannot_be_erased_by_a_similar_update() {
    let old = "我负责北岸图书馆的盘点，每月核对库存，记录保存在电子表格";
    let new = "我负责南岸图书馆的盘点，每月核对库存，记录保存在电子表格";
    let mut state = snapshot(new);
    state
        .private
        .entries
        .push(memory("north", old, MemoryTier::Active));
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":["c0"],"text":new,"evidence":new}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model)
        .await
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap();
    assert!(result
        .entries
        .iter()
        .any(|m| m.id == "north" && m.superseded_by.is_none()));
    assert!(result
        .entries
        .iter()
        .any(|m| m.text == new && m.superseded_by.is_none()));
}

#[tokio::test]
async fn explicit_correction_can_replace_a_similarly_named_fact() {
    let old = "我负责北岸图书馆的盘点，每月核对库存，记录保存在电子表格";
    let new = "我负责南岸图书馆的盘点，每月核对库存，记录保存在电子表格";
    let input = format!("更正，{new}");
    let mut state = snapshot(&input);
    state
        .private
        .entries
        .push(memory("north", old, MemoryTier::Active));
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":["c0"],"text":new,"evidence":input}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model)
        .await
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap();
    assert!(!result
        .entries
        .iter()
        .any(|m| m.id == "north" && m.superseded_by.is_none()));
    assert!(result
        .entries
        .iter()
        .any(|m| m.text == new && m.superseded_by.is_none()));
}

#[tokio::test]
async fn same_subject_scalar_update_still_replaces_old_value() {
    let old = "家庭旅行预算是2000元";
    let new = "家庭旅行预算是3000元";
    let mut state = snapshot(new);
    state
        .private
        .entries
        .push(memory("budget", old, MemoryTier::Active));
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":["c0"],"text":new,"evidence":new}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model)
        .await
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap();
    assert!(!result
        .entries
        .iter()
        .any(|m| m.id == "budget" && m.superseded_by.is_none()));
    assert!(result
        .entries
        .iter()
        .any(|m| m.text == new && m.superseded_by.is_none()));
}

#[tokio::test]
async fn private_layer_labels_are_contiguous_and_resolve_the_presented_profile() {
    let mut state = snapshot("忘记我的职业信息。");
    state.private.entries = vec![
        memory("hobby", "我每周参加读书会", MemoryTier::Outdated),
        memory("plan", "我计划暑假去旅行", MemoryTier::Active),
        memory("job", "我是一名律师", MemoryTier::Profile),
    ];
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"delete","target_ids":["c0"],"text":"","evidence":"忘记我的职业信息。"}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model.clone())
        .await
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap();
    let calls = model.calls.lock().unwrap();
    let input = &calls
        .iter()
        .find(|(task, _)| task == "extract_private_memory")
        .unwrap()
        .1;
    assert_eq!(input["profile"][0]["id"], "c0");
    assert_eq!(input["active"][0]["id"], "c1");
    assert_eq!(input["outdated"][0]["id"], "c2");
    assert!(!result.entries.iter().any(|m| m.id == "job"));
    assert!(result.entries.iter().any(|m| m.id == "plan"));
    assert!(result.entries.iter().any(|m| m.id == "hobby"));
}

#[tokio::test]
async fn new_independent_assertion_cannot_replace_a_multi_subject_summary() {
    let old = "我参与河滨和城南两个社区的图书整理，每月核对库存并备份电子记录";
    let new = "我在城东社区整理图书，按月盘点，电子记录定期备份";
    let mut state = snapshot(new);
    state
        .private
        .entries
        .push(memory("communities", old, MemoryTier::Active));
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":["c0"],"text":new,"evidence":new}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model)
        .await
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap();
    assert!(result
        .entries
        .iter()
        .any(|m| m.id == "communities" && m.superseded_by.is_none()));
    assert!(result
        .entries
        .iter()
        .any(|m| m.text == new && m.superseded_by.is_none()));
}

#[tokio::test]
async fn supplement_that_retains_previous_text_can_update_the_same_memory() {
    let old = "我每周去社区图书馆整理图书";
    let input = "整理图书时也会备份电子借阅记录";
    let new = format!("{old}，整理图书时也会备份电子借阅记录");
    let mut state = snapshot(input);
    state
        .private
        .entries
        .push(memory("library", old, MemoryTier::Active));
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":["c0"],"text":new,"evidence":input}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model)
        .await
        .process(&state)
        .await
        .unwrap()
        .private
        .unwrap();
    assert!(!result
        .entries
        .iter()
        .any(|m| m.id == "library" && m.superseded_by.is_none()));
    assert!(result
        .entries
        .iter()
        .any(|m| m.text == new && m.superseded_by.is_none()));
}

#[tokio::test]
async fn verbatim_new_assertion_can_recover_omitted_evidence_from_exact_user_message() {
    let text = "我每周日参加社区绘画课";
    let model = Arc::new(Proposals {
        output: json!({"private":[{"operation":"upsert","target_ids":[],"text":text}]}),
        accept: true,
        calls: Mutex::new(vec![]),
    });
    let result = worker(model.clone())
        .await
        .process(&snapshot(text))
        .await
        .unwrap()
        .private
        .unwrap();
    assert_eq!(result.entries[0].evidence, text);
    assert_eq!(
        model
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(task, _)| task == "extract_private_memory")
            .count(),
        1
    );
}

#[tokio::test]
async fn paraphrase_or_targeted_change_cannot_invent_missing_evidence() {
    for proposal in [
        json!({"private":[{"operation":"upsert","target_ids":[],"text":"用户周末参加绘画课"}]}),
        json!({"private":[{"operation":"upsert","target_ids":["c0"],"text":"我每周日参加社区绘画课"}]}),
    ] {
        let mut state = snapshot("我每周日参加社区绘画课");
        state
            .private
            .entries
            .push(memory("old", "我每周六参加社区绘画课", MemoryTier::Active));
        let model = Arc::new(Proposals {
            output: proposal,
            accept: true,
            calls: Mutex::new(vec![]),
        });
        assert!(worker(model).await.process(&state).await.is_err());
    }
}
