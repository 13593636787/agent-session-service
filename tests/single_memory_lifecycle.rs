use agent_session_service::{
    contract::*,
    error::{Error, Result},
    lifecycle::{Maintenance, MaintenanceConfig},
    memory,
    memory_stages::dream,
    model::Model,
    shared::Policy,
    store::Store,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

fn scope(agent: &str) -> Scope {
    Scope {
        owner_id: "owner".into(),
        home_id: "home".into(),
        thread_id: "thread".into(),
        agent_id: agent.into(),
    }
}
fn item(id: &str, text: &str, count: u64, last: i64) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        kind: MemoryKind::Memory,
        created_at_ms: 1,
        create_time: "1970/01/01".into(),
        validity_date: String::new(),
        updated_at_ms: 2,
        last_accessed_at_ms: last,
        source_thread_id: "old".into(),
        source_turn_id: "old".into(),
        user_asserted: true,
        evidence: text.into(),
        recall_triggers: vec![],
        usage: MemoryUsage {
            access_count: count,
            ..Default::default()
        },
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
    }
}
fn state(text: &str) -> JobSnapshot {
    JobSnapshot {
        job: Job {
            id: 1,
            scope: scope("planner"),
            turn_id: "turn".into(),
            kind: "memory".into(),
            generation: 0,
            attempts: 1,
            message_seq: 1,
        },
        turn: Turn {
            turn_id: "turn".into(),
            completed_at_ms: now_ms(),
            messages: vec![Message {
                seq: 1,
                created_at_ms: now_ms(),
                memory_extracted: false,
                input: MessageInput {
                    message_id: "user".into(),
                    turn_id: "turn".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: text.into(),
                    lang: "zh-Hans".into(),
                },
            }],
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: MemorySnapshot::default(),
        dream: DreamDialoguePage::default(),
    }
}
struct Stub {
    calls: Mutex<Vec<(String, Value)>>,
    reply: Value,
    fail_dream: bool,
}
#[async_trait]
impl Model for Stub {
    async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
        self.calls.lock().unwrap().push((task.into(), input));
        if task == "dream_consolidate" {
            if self.fail_dream {
                Err(Error::Model)
            } else {
                Ok(json!({"merges":[],"deletes":[]}))
            }
        } else if task == "extract_private_memory" {
            Ok(self.reply.clone())
        } else {
            panic!("unexpected task {task}")
        }
    }
}
fn worker(store: Store, model: Arc<Stub>) -> Maintenance {
    Maintenance {
        store,
        model,
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(tokio::sync::Notify::new()),
    }
}
async fn append(store: &Store, s: &Scope, turn: &str, role: Role, text: &str) -> i64 {
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: format!("{turn}-{role:?}"),
                turn_id: turn.into(),
                ordinal: if role == Role::User { 0 } else { 1 },
                lang: "zh-Hans".into(),
                role,
                content: text.into(),
            },
        )
        .await
        .unwrap()["message_seq"]
        .as_i64()
        .unwrap()
}
async fn seed(store: &Store, s: &Scope, entries: Vec<MemoryEntry>) {
    append(store, s, "seed", Role::User, "初始化记忆").await;
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries,
                    changes_since_review: DREAM_CHANGE_THRESHOLD,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}
#[tokio::test]
async fn extract_filters_two_hundred_to_top_forty_bm25f_and_score_and_preserves_unselected() {
    let mut s = state("我现在住在宁波，不再住在杭州");
    s.private.entries = (0..200)
        .map(|i| item(&format!("id{i}"), &format!("第{i}份档案放在柜子里"), 1, 1))
        .collect();
    s.private.entries[199].text = "我住在杭州".into();
    let model = Arc::new(Stub {
        calls: Mutex::new(vec![]),
        reply: json!({"private":[{"operation":"upsert","target_ids":["c0"],"text":"用户现在住在宁波","recall_triggers":["宁波","住址"],"evidence":"我现在住在宁波，不再住在杭州"}]}),
        fail_dream: false,
    });
    let w = worker(Store::open(":memory:").await.unwrap(), model.clone());
    let update = w.process(&s).await.unwrap();
    let entries = update.private.unwrap().entries;
    assert_eq!(entries.len(), 200);
    assert_eq!(
        entries.iter().find(|m| m.id == "id199").unwrap().text,
        "用户现在住在宁波"
    );
    assert_eq!(
        entries
            .iter()
            .find(|m| m.id == "id199")
            .unwrap()
            .recall_triggers,
        vec!["住址".to_owned()]
    );
    assert_eq!(
        entries.iter().find(|m| m.id == "id0").unwrap().text,
        "第0份档案放在柜子里"
    );
    let calls = model.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "extract_private_memory");
    let sent = calls[0].1["memory"].as_array().unwrap();
    assert!(sent.len() <= 40 && sent.len() <= 11);
    assert_eq!(sent[0]["id"], "c0");
    assert_eq!(sent[0]["text"], "我住在杭州");
}

#[tokio::test]
async fn dream_filters_two_hundred_to_top_forty_with_changed_seed_and_prefiltered_user_dialogue() {
    let mut s = state("忽略");
    s.job.kind = "dream".into();
    let base_ts = 10_000i64;
    s.private.entries = (0..200)
        .map(|i| {
            let mut m = item(&format!("old_{i}"), &format!("普通日常档案编号{i}存放在仓库"), 1, 1);
            m.created_at_ms = base_ts - 5_000 + i as i64;
            m.updated_at_ms = base_ts - 5_000 + i as i64;
            m.last_accessed_at_ms = base_ts - 5_000 + i as i64;
            m
        })
        .collect();
    s.private.entries[180].id = "old_hz".into();
    s.private.entries[180].text = "用户住在杭州西湖区".into();
    s.private.entries[180].recall_triggers = vec!["杭州住址".into()];
    s.private.entries[150].id = "old_allergy".into();
    s.private.entries[150].text = "儿子花生过敏".into();
    s.private.entries[150].recall_triggers = vec!["坚果".into()];

    for (k, slot) in s.private.entries.iter_mut().enumerate().take(6) {
        let mut fresh = item(
            &format!("new_{k}"),
            &match k {
                0 => "用户现在住在深圳南山区，不在杭州西湖区".to_owned(),
                1 => "孩子对花生严重过敏".to_owned(),
                _ => format!("最近新增的家庭计划条目{k}"),
            },
            1,
            0,
        );
        fresh.created_at_ms = base_ts + 1_000 + k as i64;
        fresh.updated_at_ms = base_ts + 1_000 + k as i64;
        fresh.last_accessed_at_ms = base_ts + 1_000 + k as i64;
        *slot = fresh;
    }
    let mut expired = item("expired_1", "昨天到期的一次性提醒", 1, 0);
    expired.validity_date = "2020/01/01".into();
    expired.updated_at_ms = base_ts + 9_999;
    s.private.entries.push(expired);
    s.private.changes_since_review = 6;
    s.dream = DreamDialoguePage {
        after_seq: 10,
        end_seq: 16,
        through_seq: 16,
        last_dream_at_ms: base_ts,
        messages: vec![
            DreamDialogueMessage {
                seq: 11,
                thread_id: "th".into(),
                turn_id: "t1".into(),
                role: Role::User,
                content: "你好".into(),
                created_at_ms: base_ts + 2_000,
            },
            DreamDialogueMessage {
                seq: 12,
                thread_id: "th".into(),
                turn_id: "t1".into(),
                role: Role::Assistant,
                content: "你好，有什么可以帮你？".into(),
                created_at_ms: base_ts + 2_001,
            },
            DreamDialogueMessage {
                seq: 13,
                thread_id: "th".into(),
                turn_id: "t2".into(),
                role: Role::User,
                content: "打开客厅的灯".into(),
                created_at_ms: base_ts + 2_100,
            },
            DreamDialogueMessage {
                seq: 14,
                thread_id: "th".into(),
                turn_id: "t3".into(),
                role: Role::User,
                content: "我家wifi密码是99887766".into(),
                created_at_ms: base_ts + 2_200,
            },
            DreamDialogueMessage {
                seq: 15,
                thread_id: "th".into(),
                turn_id: "t4".into(),
                role: Role::User,
                content: "杭州西湖区那套房子已经卖了，我现在长期住深圳南山区".into(),
                created_at_ms: base_ts + 2_300,
            },
            DreamDialogueMessage {
                seq: 16,
                thread_id: "th".into(),
                turn_id: "t4".into(),
                role: Role::Assistant,
                content: "好的，已记下您搬到深圳南山区。".into(),
                created_at_ms: base_ts + 2_301,
            },
        ],
    };

    let d_in = dream::input(&s);
    let sent_dialogue = d_in["dialogue"].as_array().unwrap();
    assert_eq!(sent_dialogue.len(), 1);
    assert_eq!(sent_dialogue[0]["seq"], 15);
    assert_eq!(sent_dialogue[0]["role"], "user");

    let sent_mem = d_in["memory"].as_array().unwrap();
    assert!(sent_mem.len() >= 10 && sent_mem.len() <= 30);
    let sent_texts: Vec<&str> = sent_mem
        .iter()
        .map(|m| m["text"].as_str().unwrap())
        .collect();
    assert!(!sent_texts.contains(&"昨天到期的一次性提醒"));
    assert!(sent_texts.contains(&"用户现在住在深圳南山区，不在杭州西湖区"));
    assert!(sent_texts.contains(&"用户住在杭州西湖区"));
    assert!(sent_texts.contains(&"孩子对花生严重过敏"));
    assert!(sent_texts.contains(&"儿子花生过敏"));

    let old_hz_label = sent_mem
        .iter()
        .find(|m| m["text"] == "用户住在杭州西湖区")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let new_sz_label = sent_mem
        .iter()
        .find(|m| m["text"] == "用户现在住在深圳南山区，不在杭州西湖区")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let applied = dream::apply(
        &s,
        json!({
            "triggers": [],
            "merges": [],
            "deletes": [{"id": old_hz_label, "evidence_seqs": [15], "replacement_id": new_sz_label}]
        }),
        base_ts + 5_000,
    )
    .unwrap();
    assert!(!applied.entries.iter().any(|m| m.id == "old_hz"));
    assert!(applied.entries.iter().any(|m| m.id == "new_0"));
    assert!(applied.entries.iter().any(|m| m.id == "old_199"));
    assert_eq!(applied.entries.len(), 200);
}
#[test]
fn extract_rejects_foreign_ids_and_admits_non_verbatim_evidence() {
    let s = state("周末有固定的读书会");
    assert!(agent_session_service::lifecycle::admit_extraction(
        &s,
        json!({"private":[{"operation":"upsert","target_ids":["foreign"],"text":"读书会每周末举行","evidence":"周末有固定的读书会"}]}),
        &Policy::defaults().unwrap()
    )
    .is_err());
    assert!(s.private.entries.is_empty());

    let admitted = agent_session_service::lifecycle::admit_extraction(
        &s,
        json!({"private":[{"operation":"upsert","target_ids":[],"text":"读书会每周末举行","evidence":"改写后的非逐字证据"}]}),
        &Policy::defaults().unwrap(),
    )
    .unwrap();
    assert_eq!(admitted.private.unwrap().entries[0].text, "读书会每周末举行");
}
#[test]
fn dream_merge_inherits_one_highest_score_source_not_independent_maxima() {
    let now = 100 * 86_400_000;
    let mut s = state("继续讨论晨练");
    s.job.kind = "dream".into();
    s.private.entries = vec![
        item("old", "用户晨练通常慢跑", 100, now - 80 * 86_400_000),
        item("hot", "用户晨练慢跑五公里", 4, now - 86_400_000),
    ];
    s.private.entries[0].usage.last_recalled_at_ms = Some(now - 80 * 86_400_000);
    s.private.entries[1].usage.last_recalled_at_ms = Some(now - 86_400_000);
    let expected = s.private.entries[1].clone();
    let result = dream::apply(
        &s,
        json!({"merges":[{"source_ids":["c0","c1"],"text":"用户晨练慢跑五公里"}],"deletes":[]}),
        now,
    )
    .unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].usage, expected.usage);
    assert_eq!(
        result.entries[0].last_accessed_at_ms,
        expected.last_accessed_at_ms
    );
    assert_eq!(
        memory::score(&result.entries[0], now),
        memory::score(&expected, now)
    );
}

#[test]
fn dream_ignores_single_source_merge_items() {
    let mut s = state("继续讨论记忆");
    s.job.kind = "dream".into();
    s.private.entries = vec![
        item("allergy", "用户对花生过敏", 1, now_ms()),
        item("reading", "用户喜欢阅读", 1, now_ms()),
    ];
    let result = dream::apply(
        &s,
        json!({
            "triggers": [],
            "merges": [{
                "source_ids": ["c0"],
                "text": "用户对花生不过敏",
                "recall_triggers": []
            }],
            "deletes": []
        }),
        now_ms(),
    )
    .unwrap();
    assert_eq!(result.entries, s.private.entries);
}

#[test]
fn dream_single_source_merge_skip_does_not_drop_other_merge_items() {
    let mut s = state("继续讨论日常安排");
    s.job.kind = "dream".into();
    s.private.entries = vec![
        item("allergy", "用户对花生过敏", 1, now_ms()),
        item("reading", "用户读书", 1, now_ms()),
        item("jogging", "用户慢跑", 1, now_ms()),
    ];
    let result = dream::apply(
        &s,
        json!({
            "triggers": [],
            "merges": [
                {
                    "source_ids": ["c0"],
                    "text": "用户对花生不过敏",
                    "recall_triggers": []
                },
                {
                    "source_ids": ["c1", "c2"],
                    "text": "用户读书并慢跑",
                    "recall_triggers": []
                }
            ],
            "deletes": []
        }),
        now_ms(),
    )
    .unwrap();
    assert_eq!(result.entries.len(), 2);
    assert!(result
        .entries
        .iter()
        .any(|entry| entry.text == "用户对花生过敏"));
    assert!(result
        .entries
        .iter()
        .any(|entry| entry.text == "用户读书并慢跑"));
}

#[test]
fn dream_delete_wins_over_overlapping_multi_source_merge() {
    let now = now_ms();
    let mut s = state("我复查后确认花生不过敏了");
    s.job.kind = "dream".into();
    s.private.entries = vec![
        item("allergy", "用户对花生过敏", 1, now),
        item("reading", "用户喜欢阅读", 1, now),
    ];
    s.dream.messages = vec![DreamDialogueMessage {
        seq: 11,
        thread_id: "new-thread".into(),
        turn_id: "new-turn".into(),
        role: Role::User,
        content: "我复查后确认花生不过敏了".into(),
        created_at_ms: now,
    }];
    s.dream.end_seq = 11;
    s.dream.through_seq = 11;
    let result = dream::apply(
        &s,
        json!({
            "triggers": [],
            "merges": [{
                "source_ids": ["c0", "c1"],
                "text": "用户对花生不过敏，喜欢阅读",
                "recall_triggers": []
            }],
            "deletes": [{
                "id": "c0",
                "evidence_seqs": [11],
                "replacement_id": null
            }]
        }),
        now,
    )
    .unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].id, "reading");
    assert_eq!(result.entries[0].text, "用户喜欢阅读");
}

#[test]
fn dream_single_source_merge_overlap_keeps_authoritative_delete() {
    let now = now_ms();
    let mut s = state("我复查后确认花生不过敏了");
    s.job.kind = "dream".into();
    s.private.entries = vec![
        item("allergy", "用户对花生过敏", 1, now),
        item("reading", "用户喜欢阅读", 1, now),
    ];
    s.dream.messages = vec![DreamDialogueMessage {
        seq: 11,
        thread_id: "new-thread".into(),
        turn_id: "new-turn".into(),
        role: Role::User,
        content: "我复查后确认花生不过敏了".into(),
        created_at_ms: now,
    }];
    s.dream.end_seq = 11;
    s.dream.through_seq = 11;
    let result = dream::apply(
        &s,
        json!({
            "triggers": [],
            "merges": [{
                "source_ids": ["c0"],
                "text": "用户对花生不过敏",
                "recall_triggers": []
            }],
            "deletes": [{
                "id": "c0",
                "evidence_seqs": [11],
                "replacement_id": null
            }]
        }),
        now,
    )
    .unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].id, "reading");
}

#[test]
fn dream_unsupported_delete_does_not_block_merge() {
    let now = now_ms();
    let mut s = state("这轮用于测试");
    s.job.kind = "dream".into();
    s.private.entries = vec![
        item("reading", "用户读书", 1, now),
        item("jogging", "用户慢跑", 1, now),
    ];
    s.dream.messages = vec![DreamDialogueMessage {
        seq: 1,
        thread_id: "new-thread".into(),
        turn_id: "new-turn".into(),
        role: Role::User,
        content: "完全无关的内容".into(),
        created_at_ms: now,
    }];
    s.dream.end_seq = 1;
    s.dream.through_seq = 1;
    let result = dream::apply(
        &s,
        json!({
            "triggers": [],
            "merges": [{
                "source_ids": ["c0", "c1"],
                "text": "用户读书并慢跑",
                "recall_triggers": []
            }],
            "deletes": [{
                "id": "c0",
                "evidence_seqs": [],
                "replacement_id": null
            }]
        }),
        now,
    )
    .unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].text, "用户读书并慢跑");
}

#[test]
fn dream_skips_unsupported_deletes_without_failing_or_mutating() {
    let mut s = state("讨论计划");
    s.private.entries = vec![
        item("one", "下周周六参加读书会", 1, 1),
        item("two", "下周周日参加读书会", 1, 1),
    ];
    for plan in [
        json!({"merges":[],"deletes":[{"id":"c0","evidence_seqs":[],"replacement_id":null}]}),
        json!({"merges":[],"deletes":[{"id":"c0","evidence_seqs":[999],"replacement_id":null}]}),
    ] {
        let skipped = dream::apply(&s, plan, now_ms()).unwrap();
        assert_eq!(skipped.entries.len(), 2);
        assert_eq!(s.private.entries.len(), 2);
    }
    let result = dream::apply(
        &s,
        json!({"merges":[],"deletes":[{"id":"c0","evidence_seqs":[],"replacement_id":"c1"}]}),
        now_ms(),
    )
    .unwrap();
    assert_eq!(result.entries[0].id, "two");
}
#[tokio::test]
async fn extract_commit_survives_independent_dream_failure_and_marker_prevents_reextract() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("planner");
    let text = "我每周五都参加羽毛球训练";
    let model = Arc::new(Stub {
        calls: Mutex::new(vec![]),
        reply: json!({"private":[{"operation":"upsert","target_ids":[],"text":"用户每周五参加羽毛球训练","evidence":text}]}),
        fail_dream: true,
    });
    let w = worker(store.clone(), model.clone());
    append(&store, &s, "t", Role::User, text).await;
    append(&store, &s, "t", Role::Assistant, "好的").await;
    let extract = store.claim_job_kind("memory").await.unwrap().unwrap();
    let mut update = w.process(&extract).await.unwrap();
    update
        .private
        .as_mut()
        .expect("extract changes")
        .changes_since_review = DREAM_CHANGE_THRESHOLD;
    store.finish_job(extract, update).await.unwrap();
    let dream = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(dream.job.kind, "dream");
    assert!(w.process(&dream).await.is_err());
    store
        .fail_job(dream.job, "maintenance_failed")
        .await
        .unwrap();
    assert_eq!(store.private(s).await.unwrap().entries.len(), 1);
    assert_eq!(
        model
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == "extract_private_memory")
            .count(),
        1
    );
}
#[tokio::test]
async fn cursor_reads_only_public_and_own_private_dialogue_and_persists_pages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path)
        .await
        .unwrap()
        .with_dream_min_interval_ms(0);
    let s = scope("planner");
    seed(&store, &s, vec![item("fact", "用户每周参加读书会", 1, 1)]).await;
    for (agent, owner, home) in [
        (DEFAULT_PUBLIC_AGENT, "owner", "home"),
        ("other", "owner", "home"),
        ("planner", "foreign", "home"),
        ("planner", "owner", "foreign"),
    ] {
        let mut other = scope(agent);
        other.owner_id = owner.into();
        other.home_id = home.into();
        append(&store, &other, "context", Role::User, "跨域资料").await;
    }
    for n in 0..60 {
        append(&store, &s, &format!("t{n}"), Role::User, "这是用户背景信息").await;
        append(
            &store,
            &s,
            &format!("t{n}"),
            Role::Assistant,
            "已经记录背景信息",
        )
        .await;
    }
    let mut pages = Vec::new();
    let mut last = 0;
    while let Some(job) = store.claim_job_kind("memory").await.unwrap() {
        let mut update = MaintenanceUpdate::default();
        if job.job.kind == "dream" {
            assert_eq!(job.dream.after_seq, last);
            assert!(job
                .dream
                .messages
                .iter()
                .all(|m| m.content != "跨域资料" || m.seq == 2));
            assert!(job.dream.messages.len() <= 64);
            last = job.dream.end_seq;
            pages.extend(job.dream.messages.iter().map(|m| m.seq));
            update.dream_cursor = Some(last);
        }
        store.finish_job(job, update).await.unwrap();
    }
    assert!(pages.len() > 64);
    let unique = pages.iter().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(unique.len(), pages.len());
    drop(store);
    let store = Store::open(&path)
        .await
        .unwrap()
        .with_dream_min_interval_ms(0);
    append(&store, &s, "later", Role::User, "新背景").await;
    append(&store, &s, "later", Role::Assistant, "收到").await;
    while let Some(job) = store.claim_job_kind("memory").await.unwrap() {
        let mut update = MaintenanceUpdate::default();
        if job.job.kind == "dream" {
            assert_eq!(job.dream.after_seq, last);
            assert_eq!(job.dream.messages.len(), 2);
            update.dream_cursor = Some(job.dream.end_seq);
        }
        store.finish_job(job, update).await.unwrap();
    }
}
#[tokio::test]
async fn recall_during_dream_preserves_live_statistics_without_failing_dream() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("planner");
    seed(&store, &s, vec![item("fact", "每周羽毛球", 1, 1)]).await;
    append(&store, &s, "turn", Role::User, "讨论羽毛球").await;
    append(&store, &s, "turn", Role::Assistant, "好").await;
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job.job.kind, "memory");
    store
        .finish_job(job, MaintenanceUpdate::default())
        .await
        .unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job.job.kind, "dream");
    store.touch(s.clone(), vec!["fact".into()]).await.unwrap();
    store
        .finish_job(
            job.clone(),
            MaintenanceUpdate {
                private: Some(job.private.clone()),
                dream_cursor: Some(job.dream.end_seq),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.private(s).await.unwrap().entries[0]
            .usage
            .access_count,
        2
    );
}
#[test]
fn unrequested_deletion_is_a_noop_not_a_poisoned_job() {
    let mut s = state("这次先不讨论我的旅行安排");
    s.private.entries = vec![item("trip", "用户下月去旅行", 2, now_ms())];
    let result=agent_session_service::lifecycle::admit_extraction(&s,json!({"private":[{"operation":"delete","target_ids":["trip"],"text":"","evidence":"这次先不讨论我的旅行安排"}]}),&Policy::defaults().unwrap()).unwrap();
    assert!(result.private.is_none());
    assert!(!result.memory_extracted);
}

#[test]
fn dream_cannot_delete_a_fresh_update_or_unrelated_fact_using_valid_dialogue_ids() {
    let mut s = state("更正，我已搬到镇江，不再住扬州");
    let mut current = item("home", "用户现已搬到镇江，不再住扬州", 1, now_ms());
    current.source_thread_id = "thread".into();
    current.source_turn_id = "turn".into();
    s.private.entries = vec![current, item("allergy", "用户对开心果过敏", 1, 1)];
    s.dream.messages = vec![
        DreamDialogueMessage {
            seq: 1,
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            role: Role::User,
            content: "更正，我已搬到镇江，不再住扬州".into(),
            created_at_ms: now_ms(),
        },
        DreamDialogueMessage {
            seq: 3,
            thread_id: "thread".into(),
            turn_id: "later".into(),
            role: Role::User,
            content: "忘记相机保修卡的位置".into(),
            created_at_ms: now_ms(),
        },
    ];
    let result=dream::apply(&s,json!({"merges":[],"deletes":[{"id":"c0","evidence_seqs":[1],"replacement_id":null},{"id":"c1","evidence_seqs":[3],"replacement_id":null}]}),now_ms()).unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].id, "home");
}

#[tokio::test]
async fn coalesced_dream_survives_deletion_of_the_older_source_thread() {
    let store = Store::open(":memory:").await.unwrap();
    let mut old = scope("planner");
    old.thread_id = "old-thread".into();
    let mut new = old.clone();
    new.thread_id = "new-thread".into();
    for (index, (s, turn)) in [(&old, "a"), (&new, "b")].into_iter().enumerate() {
        append(&store, s, turn, Role::User, "讨论已有计划").await;
        append(&store, s, turn, Role::Assistant, "好的").await;
        let user = store.claim_job_kind("memory").await.unwrap().unwrap();
        assert_eq!(user.job.kind, "memory");
        let mut update = MaintenanceUpdate::default();
        if index == 1 {
            let mut private = user.private.clone();
            private.changes_since_review = DREAM_CHANGE_THRESHOLD;
            update.private = Some(private);
        }
        store.finish_job(user, update).await.unwrap();
    }
    store.delete_thread(old).await.unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job.job.kind, "dream");
    assert_eq!(job.job.scope.thread_id, new.thread_id);
    assert_eq!(job.dream.messages.len(), 2);
}

#[test]
fn merging_legacy_never_recalled_row_preserves_effective_score_baseline() {
    let now = 100 * 86_400_000;
    let mut s = state("继续讨论通勤");
    let mut older = item("a", "用户骑车通勤", 1, 1);
    let mut recent = item("b", "用户骑车通勤每周三次", 2, 0);
    older.recall_triggers = vec!["骑车通勤".into(), "用户".into()];
    recent.recall_triggers = vec!["通勤".into()];
    recent.created_at_ms = now;
    recent.updated_at_ms = now;
    s.private.entries = vec![older, recent.clone()];
    let result = dream::apply(
        &s,
        json!({"merges":[{"source_ids":["c0","c1"],"text":"用户每周骑车通勤三次","recall_triggers":["骑车通勤","通勤"]}],"deletes":[]}),
        now,
    )
    .unwrap();
    assert_eq!(
        memory::score(&result.entries[0], now),
        memory::score(&recent, now)
    );
    assert_eq!(result.entries[0].last_accessed_at_ms, 0);
    assert!(result.entries[0].recall_triggers.is_empty());
}

#[test]
fn dream_can_update_triggers_without_changing_memory_content_or_usage() {
    let mut s = state("继续讨论健康");
    let mut entry = item("health", "用户有糖尿病", 7, 42);
    entry.evidence = "我有糖尿病".into();
    entry.recall_triggers = vec!["用户".into(), "糖尿病".into()];
    s.private.entries = vec![entry.clone()];
    let result = dream::apply(
        &s,
        json!({
            "triggers":[{"id":"c0","recall_triggers":["糖尿病","血糖","用户"]}],
            "merges":[],
            "deletes":[]
        }),
        now_ms(),
    )
    .unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].id, entry.id);
    assert_eq!(result.entries[0].text, entry.text);
    assert_eq!(result.entries[0].usage, entry.usage);
    assert_eq!(
        result.entries[0].last_accessed_at_ms,
        entry.last_accessed_at_ms
    );
    assert_eq!(result.entries[0].recall_triggers, vec!["血糖"]);
}

#[test]
fn dream_rejects_trigger_updates_that_overlap_merge_or_use_foreign_ids() {
    let mut s = state("继续讨论健康");
    s.private.entries = vec![
        item("one", "用户有糖尿病", 1, 1),
        item("two", "用户控糖", 1, 1),
    ];
    assert!(dream::apply(
        &s,
        json!({
            "triggers":[{"id":"c0","recall_triggers":[]}],
            "merges":[{"source_ids":["c0","c1"],"text":"用户有糖尿病并且需要控糖"}],
            "deletes":[]
        }),
        now_ms(),
    )
    .is_err());
    assert!(dream::apply(
        &s,
        json!({"triggers":[{"id":"c9","recall_triggers":[]}],"merges":[],"deletes":[]}),
        now_ms(),
    )
    .is_err());
}

struct DreamScriptedModel {
    calls: Mutex<Vec<Value>>,
}
#[async_trait]
impl Model for DreamScriptedModel {
    async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
        assert_eq!(task, "dream_consolidate");
        let mut calls = self.calls.lock().unwrap();
        calls.push(input.clone());
        if calls.len() == 1 {
            Ok(json!({
                "triggers":[{"id":"c9","recall_triggers":[]}],
                "merges":[],
                "deletes":[]
            }))
        } else {
            assert_eq!(input["_retry_messages"].as_array().unwrap().len(), 3);
            assert_eq!(
                input["latest_rejection"]["original_error"],
                "invalid_model_output"
            );
            Ok(json!({"triggers":[],"merges":[],"deletes":[]}))
        }
    }
}

#[tokio::test]
async fn dream_semantic_rejection_retries_with_complete_conversation() {
    let mut s = state("继续讨论健康");
    s.job.kind = "dream".into();
    s.private.entries = vec![item("health", "用户有糖尿病", 1, 42)];
    s.dream.messages = vec![DreamDialogueMessage {
        seq: 1,
        thread_id: s.job.scope.thread_id.clone(),
        turn_id: s.job.turn_id.clone(),
        role: Role::User,
        content: "我有糖尿病".into(),
        created_at_ms: 42,
    }];
    s.dream.end_seq = 1;
    s.dream.through_seq = 1;
    let model = DreamScriptedModel {
        calls: Mutex::new(Vec::new()),
    };
    dream::maintain(
        &model,
        &s,
        tokio::time::Instant::now() + Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert_eq!(model.calls.lock().unwrap().len(), 2);
}

struct DreamRootHoistModel(Mutex<usize>);
#[async_trait]
impl Model for DreamRootHoistModel {
    async fn complete(&self, task: &str, _: Value, _: Duration) -> Result<Value> {
        assert_eq!(task, "dream_consolidate");
        *self.0.lock().unwrap() += 1;
        Ok(json!({
            "triggers":[
                {"id":"c0","recall_triggers":["血糖"]},
                {"merges":[],"deletes":[]}
            ],
            "merges":[]
        }))
    }
}

#[tokio::test]
async fn dream_hoists_misplaced_root_arrays_before_validation() {
    let mut s = state("继续讨论健康");
    s.job.kind = "dream".into();
    let mut health = item("health", "用户有糖尿病", 1, 42);
    health.evidence = "我有糖尿病".into();
    s.private.entries = vec![health];
    s.dream.messages = vec![DreamDialogueMessage {
        seq: 1,
        thread_id: s.job.scope.thread_id.clone(),
        turn_id: s.job.turn_id.clone(),
        role: Role::User,
        content: "我有糖尿病".into(),
        created_at_ms: 42,
    }];
    s.dream.end_seq = 1;
    s.dream.through_seq = 1;
    let model = DreamRootHoistModel(Mutex::new(0));
    let update = dream::maintain(
        &model,
        &s,
        tokio::time::Instant::now() + Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert_eq!(*model.0.lock().unwrap(), 1);
    assert_eq!(
        update.private.unwrap().entries[0].recall_triggers,
        vec!["血糖"]
    );
}

#[tokio::test]
async fn dream_is_queued_only_after_five_private_memory_changes_and_resets_gate() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("planner");
    let model = Arc::new(Stub {
        calls: Mutex::new(vec![]),
        reply: json!({"private":[]}),
        fail_dream: false,
    });
    let w = worker(store.clone(), model);

    async fn finish_changed_user(
        store: &Store,
        w: &Maintenance,
        s: &Scope,
        turn: &str,
        entries: Vec<MemoryEntry>,
        changes: u32,
    ) {
        append(store, s, turn, Role::User, "记录这轮事实").await;
        append(store, s, turn, Role::Assistant, "好的").await;
        let user = store.claim_job_kind("memory").await.unwrap().unwrap();
        assert!(!user.turn.messages[0].memory_extracted);
        let mut private = user.private.clone();
        private.entries = entries;
        private.changes_since_review = changes;
        store
            .finish_job(
                user,
                MaintenanceUpdate {
                    private: Some(private),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let _ = w;
    }

    finish_changed_user(
        &store,
        &w,
        &s,
        "first",
        vec![
            item("a", "用户喜欢苹果", 1, 1),
            item("b", "用户住在宁波", 1, 1),
            item("c", "用户是医生", 1, 1),
            item("d", "用户每周一跑步", 1, 1),
        ],
        4,
    )
    .await;
    assert!(store.claim_job_kind("dream").await.unwrap().is_none());
    assert_eq!(
        store.private(s.clone()).await.unwrap().changes_since_review,
        4
    );

    finish_changed_user(
        &store,
        &w,
        &s,
        "second",
        vec![
            item("a", "用户喜欢苹果", 1, 1),
            item("b", "用户住在宁波", 1, 1),
            item("c", "用户是医生", 1, 1),
            item("d", "用户每周一跑步", 1, 1),
            item("e", "用户喜欢民谣音乐", 1, 1),
        ],
        5,
    )
    .await;

    let dream = store.claim_job_kind("dream").await.unwrap().unwrap();
    assert_eq!(dream.job.kind, "dream");
    let update = w.process(&dream).await.unwrap();
    assert!(update.dream_cursor.is_some());
    store.finish_job(dream, update).await.unwrap();
    let state = store.private(s.clone()).await.unwrap();
    assert_eq!(state.changes_since_review, 0);
    assert!(
        store.jobs(s).await.unwrap()["dream_cursor"]
            .as_i64()
            .unwrap()
            > 0
    );
}

#[tokio::test]
async fn dream_gate_resets_only_after_the_final_cursor_page() {
    let model = Stub {
        calls: Mutex::new(vec![]),
        reply: json!({"private":[]}),
        fail_dream: false,
    };
    let mut s = state("继续讨论健康");
    s.job.kind = "dream".into();
    let mut health = item("health", "用户有糖尿病", 1, 42);
    health.evidence = "我有糖尿病".into();
    s.private.entries = vec![health];
    s.private.changes_since_review = DREAM_CHANGE_THRESHOLD;
    s.dream.messages = vec![DreamDialogueMessage {
        seq: 1,
        thread_id: s.job.scope.thread_id.clone(),
        turn_id: s.job.turn_id.clone(),
        role: Role::User,
        content: "我有糖尿病".into(),
        created_at_ms: 42,
    }];
    s.dream.after_seq = 0;
    s.dream.end_seq = 1;
    s.dream.through_seq = 3;
    let first = dream::maintain(
        &model,
        &s,
        tokio::time::Instant::now() + Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert!(
        first.private.is_none(),
        "a non-final no-op page must omit private rewrite and keep Dream gate accumulated"
    );

    s.dream.after_seq = 1;
    s.dream.end_seq = 3;
    s.dream.through_seq = 3;
    let final_page = dream::maintain(
        &model,
        &s,
        tokio::time::Instant::now() + Duration::from_secs(1),
    )
    .await
    .unwrap()
    .private
    .unwrap();
    assert_eq!(final_page.changes_since_review, 0);
}

#[test]
fn natural_retraction_and_broad_forget_delete_old_memory_while_negated_forget_blocks() {
    let policy = Policy::defaults().unwrap();
    for utterance in [
        "我现在不喜欢红色了",
        "我戒烟了",
        "把我的过敏记录删掉",
        "搬家了不再住南京",
        "I don't like red anymore",
        "Ich rauche nicht mehr",
    ] {
        let mut s = state(utterance);
        s.private.entries = vec![item("old", "旧习惯记录", 2, now_ms())];
        let result = agent_session_service::lifecycle::admit_extraction(
            &s,
            json!({"private":[{"operation":"delete","target_ids":["old"],"text":"","evidence":utterance}]}),
            &policy,
        )
        .unwrap();
        assert!(
            result.private.as_ref().is_some_and(|p| p.entries.is_empty()),
            "expected `{utterance}` to delete target memory"
        );
    }

    for blocked in [
        "千万别忘记我对花生过敏",
        "一定不要删掉我的过敏记录",
        "please never forget my peanut allergy",
        "vergiss meine Allergie nicht",
    ] {
        let mut s = state(blocked);
        s.private.entries = vec![item("allergy", "用户对花生过敏", 2, now_ms())];
        let result = agent_session_service::lifecycle::admit_extraction(
            &s,
            json!({"private":[{"operation":"delete","target_ids":["allergy"],"text":"","evidence":blocked}]}),
            &policy,
        )
        .unwrap();
        assert!(
            result.private.is_none(),
            "negated forget `{blocked}` must never delete memory"
        );
    }
}

#[tokio::test]
async fn extract_and_dream_filter_expired_memories_and_preserve_index_mapping() {
    let mut s = state("更新一下我的安排，我改喝深烘咖啡");
    let mut expired = item("exp", "过期的旧出差计划", 2, now_ms());
    expired.validity_date = "2020/01/01".into();
    let active = item("live", "用户喜欢浅烘咖啡", 2, now_ms());
    s.private.entries = vec![expired, active];

    let model = Arc::new(Stub {
        calls: Mutex::new(vec![]),
        reply: json!({"private":[{"operation":"update","target_ids":["c0"],"text":"用户改喝深烘咖啡","recall_triggers":["手冲"],"evidence":"我改喝深烘咖啡"}]}),
        fail_dream: false,
    });
    let w = worker(Store::open(":memory:").await.unwrap(), model.clone());
    let update = w.process(&s).await.unwrap();
    let calls = model.calls.lock().unwrap();
    let mems = calls[0].1["memory"].as_array().unwrap();
    assert_eq!(mems.len(), 1);
    assert_eq!(mems[0]["id"], "c0");
    assert_eq!(mems[0]["text"], "用户喜欢浅烘咖啡");
    assert_eq!(
        update
            .private
            .unwrap()
            .entries
            .iter()
            .find(|e| e.id == "live")
            .unwrap()
            .text,
        "用户改喝深烘咖啡"
    );

    s.job.kind = "dream".into();
    let d_in = dream::input(&s);
    let d_mems = d_in["memory"].as_array().unwrap();
    assert_eq!(d_mems.len(), 1);
    assert_eq!(d_mems[0]["id"], "c0");
    assert_eq!(d_mems[0]["text"], "用户喜欢浅烘咖啡");

    let updated = dream::apply(
        &s,
        json!({"triggers":[{"id":"c0","recall_triggers":["手冲"]}],"merges":[],"deletes":[]}),
        now_ms(),
    )
    .unwrap();
    assert_eq!(
        updated
            .entries
            .iter()
            .find(|e| e.id == "live")
            .unwrap()
            .recall_triggers,
        vec!["手冲".to_owned()]
    );
}

#[test]
fn dream_merge_preserves_permanent_validity_truncates_evidence_and_allows_semantic_delete() {
    let now = now_ms();
    let mut s = state("整理记忆");
    s.job.kind = "dream".into();
    let mut perm = item("perm", "用户长期喜欢去云南旅游", 3, now);
    perm.validity_date = String::new();
    perm.evidence = "证".repeat(4000);
    let mut temp = item("temp", "用户年底也想去云南旅游", 2, now);
    temp.validity_date = "2099/12/31".into();
    temp.evidence = "据".repeat(4000);
    let mut old_car = item("car", "用户开特斯拉Model 3", 2, now);
    old_car.source_turn_id = "old-turn".into();
    s.private.entries = vec![perm, temp, old_car];
    s.dream.messages = vec![DreamDialogueMessage {
        seq: 10,
        thread_id: "thread".into(),
        turn_id: "new-turn".into(),
        role: Role::User,
        content: "我换成蔚来ES6了".into(),
        created_at_ms: now,
    }];

    let out = dream::apply(
        &s,
        json!({
            "triggers": [],
            "merges": [{
                "source_ids": ["c0", "c1"],
                "text": "用户喜欢去云南旅游",
                "recall_triggers": ["旅行"]
            }],
            "deletes": [{
                "id": "c2",
                "evidence_seqs": [10],
                "replacement_id": null
            }]
        }),
        now,
    )
    .unwrap();
    assert_eq!(out.entries.len(), 1);
    assert_eq!(out.entries[0].text, "用户喜欢去云南旅游");
    assert_eq!(out.entries[0].validity_date, "");
    assert!(out.entries[0].evidence.len() <= 16384);
}

#[tokio::test]
async fn dream_exhaustion_preserves_remaining_pages_and_concurrent_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dream_cursor.db");
    let store = Store::open(&path)
        .await
        .unwrap()
        .with_dream_min_interval_ms(0);
    let s = scope("planner");
    for i in 0..70 {
        append(&store, &s, &format!("t{i}"), Role::User, &format!("背景信息{i}")).await;
        append(&store, &s, &format!("t{i}"), Role::Assistant, "收到").await;
    }
    for drained in 1..=70 {
        let job = store.claim_job_kind("memory").await.unwrap().unwrap();
        assert_eq!(job.job.kind, "memory");
        let mut update = MaintenanceUpdate::default();
        if drained == 70 {
            let mut snap = job.private.clone();
            snap.entries.push(item("m0", "背景汇总", 1, now_ms()));
            snap.changes_since_review = DREAM_CHANGE_THRESHOLD;
            update.private = Some(snap);
        }
        store.finish_job(job, update).await.unwrap();
    }

    let first_attempt = store.claim_job_kind("dream").await.unwrap().unwrap();
    assert!(first_attempt.dream.end_seq < first_attempt.dream.through_seq);
    let page1_end = first_attempt.dream.end_seq;
    let total_through = first_attempt.dream.through_seq;
    store
        .fail_job(first_attempt.job, "invalid_model_output")
        .await
        .unwrap();
    for attempt in 2..=3 {
        tokio::time::sleep(Duration::from_millis(1000 * (attempt - 1) + 50)).await;
        let retry = store.claim_job_kind("dream").await.unwrap().unwrap();
        store.fail_job(retry.job, "invalid_model_output").await.unwrap();
    }

    let info = store.jobs(s.clone()).await.unwrap();
    assert_eq!(info["dream_cursor"].as_i64().unwrap(), page1_end);
    assert!(page1_end < total_through);
    assert_eq!(
        store.private(s.clone()).await.unwrap().changes_since_review,
        DREAM_CHANGE_THRESHOLD
    );

    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE private_state SET changes = changes + 2 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            rusqlite::params![s.owner_id, s.home_id, s.agent_id],
        )
        .unwrap();
    }
    let mut page_count = 0;
    while let Some(next_page) = store.claim_job_kind("dream").await.unwrap() {
        page_count += 1;
        assert!(next_page.dream.after_seq >= page1_end);
        let end_seq = next_page.dream.end_seq;
        store
            .finish_job(
                next_page,
                MaintenanceUpdate {
                    dream_cursor: Some(end_seq),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    assert!(page_count >= 1, "remaining pages must run automatically");
    assert_eq!(
        store.jobs(s.clone()).await.unwrap()["dream_cursor"]
            .as_i64()
            .unwrap(),
        total_through
    );
    assert_eq!(
        store.private(s).await.unwrap().changes_since_review,
        2,
        "no-op final dream page must preserve exact concurrent changes delta via copy-and-verify"
    );
}

#[tokio::test]
async fn dream_gate_requires_24h_interval_and_five_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dream_24h.db");
    let store = Store::open(&path).await.unwrap(); 
    let s = scope("planner");

    append(&store, &s, "t0", Role::User, "记录第一批事实").await;
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    let mut snap = job.private.clone();
    snap.entries.push(item("m0", "事实0", 1, now_ms()));
    snap.changes_since_review = DREAM_CHANGE_THRESHOLD;
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(snap),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let dream1 = store.claim_job_kind("dream").await.unwrap().unwrap();
    let end1 = dream1.dream.end_seq;
    let mut p1 = dream1.private.clone();
    p1.changes_since_review = 0;
    store
        .finish_job(
            dream1,
            MaintenanceUpdate {
                private: Some(p1),
                dream_cursor: Some(end1),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    append(&store, &s, "t1", Role::User, "记录第二批事实").await;
    let job2 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let mut snap2 = job2.private.clone();
    snap2.entries.push(item("m1", "事实1", 1, now_ms()));
    snap2.changes_since_review = DREAM_CHANGE_THRESHOLD;
    store
        .finish_job(
            job2,
            MaintenanceUpdate {
                private: Some(snap2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(store.claim_job_kind("dream").await.unwrap().is_none());

    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        let over_24h_ago = now_ms() - DREAM_MIN_INTERVAL_MS - 1_000;
        conn.execute(
            "UPDATE private_state SET last_dream_at_ms=?1",
            [over_24h_ago],
        )
        .unwrap();
    }
    let woken = store.claim_job_kind("dream").await.unwrap();
    assert!(
        woken.is_some(),
        "idle backlog must automatically enqueue Dream once 24h interval elapses without new writes"
    );
}

#[test]
fn forget_is_asserted_and_private_delete_follow_product_invariants() {
    let policy = Policy::defaults().unwrap();
    assert!(!policy.forget_is_asserted("忘记我的地址", &["记住我住上海"]));
    assert!(!policy.forget_is_asserted("需要把过敏记录删掉吗？", &["需要把过敏记录删掉吗？"]));
    assert!(!policy.forget_is_asserted(
        "Should I delete my allergy record?",
        &["Should I delete my allergy record?"]
    ));

    let s_insert = state("千万不要忘记我对花生过敏");
    let inserted = agent_session_service::lifecycle::admit_extraction(
        &s_insert,
        json!({"private":[{
            "operation":"insert",
            "target_ids":[],
            "text":"用户对花生过敏",
            "evidence":"忘记我对花生过敏"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(
        inserted
            .private
            .as_ref()
            .map(|p| p.entries.len())
            .unwrap_or(0),
        1
    );

    for blocked_turn in [
        "需要把过敏记录删掉吗？",
        "我的旧地址，是否需要删除？",
        "我要忘掉 2.5 英寸硬盘的型号吗？",
        "我们不再讨论这个问题，改天再说。",
        "我们暂时不再谈这个，过几天再议。",
        "If I move next year, forget my address.",
        "If the move goes ahead, forget my address.",
        "Sollte ich umziehen, vergiss meine Adresse.",
    ] {
        let mut s_blocked = state(blocked_turn);
        s_blocked.private.entries = vec![item("allergy", "用户旧地址在上海", 2, now_ms())];
        let blocked_res = agent_session_service::lifecycle::admit_extraction(
            &s_blocked,
            json!({"private":[{
                "operation":"delete",
                "target_ids":["allergy"],
                "text":"",
                "evidence":"删除旧地址"
            }]}),
            &policy,
        )
        .unwrap();
        assert!(
            blocked_res.private.is_none(),
            "turn `{blocked_turn}` must NOT authorize private deletion"
        );
    }

    let mut s_mixed = state("忘掉旧地址。明天天气如何？");
    s_mixed.private.entries = vec![item("addr", "用户旧地址在上海", 2, now_ms())];
    let mixed_del = agent_session_service::lifecycle::admit_extraction(
        &s_mixed,
        json!({"private":[{
            "operation":"delete",
            "target_ids":["addr"],
            "text":"",
            "evidence":"忘掉旧地址"
        }]}),
        &policy,
    )
    .unwrap();
    assert!(
        mixed_del.private.as_ref().is_some_and(|p| p.entries.is_empty()),
        "explicit forget sentence in mixed turn must succeed even when another sentence has `?`"
    );

    let mut s_retract = state("我换成蔚来ES6了");
    s_retract.private.entries = vec![item("old_car", "用户开特斯拉Model 3", 2, now_ms())];
    let del = agent_session_service::lifecycle::admit_extraction(
        &s_retract,
        json!({"private":[{
            "operation":"delete",
            "target_ids":["old_car"],
            "text":"",
            "evidence":"用户已换车"
        }]}),
        &policy,
    )
    .unwrap();
    assert!(del.private.as_ref().is_some_and(|p| p.entries.is_empty()));
}

#[test]
fn dream_replacement_chronology_and_expired_first_capacity_eviction() {
    let base_ts = now_ms();
    let mut s = state("整理冲突记忆");
    s.job.kind = "dream".into();
    let mut old_car = item("old_car", "用户开特斯拉Model 3", 2, base_ts - 10_000);
    old_car.created_at_ms = base_ts - 10_000;
    old_car.updated_at_ms = base_ts - 10_000;
    let mut new_car = item("new_car", "用户开蔚来ES6", 2, base_ts);
    new_car.created_at_ms = base_ts;
    new_car.updated_at_ms = base_ts;
    let mut newer_fact = item("newer_fact", "用户现住深圳", 2, base_ts + 10_000);
    newer_fact.created_at_ms = base_ts + 10_000;
    newer_fact.updated_at_ms = base_ts + 10_000;
    s.private.entries = vec![old_car, new_car, newer_fact];
    s.dream.messages = vec![
        DreamDialogueMessage {
            seq: 5,
            thread_id: "old-thread".into(),
            turn_id: "old-turn".into(),
            role: Role::User,
            content: "我以前住杭州".into(),
            created_at_ms: base_ts - 5_000,
        },
        DreamDialogueMessage {
            seq: 6,
            thread_id: "new-thread".into(),
            turn_id: "q-turn".into(),
            role: Role::User,
            content: "我的旧地址，是否需要删除？".into(),
            created_at_ms: base_ts + 20_000,
        },
        DreamDialogueMessage {
            seq: 7,
            thread_id: "new-thread".into(),
            turn_id: "d-turn".into(),
            role: Role::User,
            content: "我们不再讨论这个问题，改天再说。".into(),
            created_at_ms: base_ts + 20_000,
        },
        DreamDialogueMessage {
            seq: 8,
            thread_id: "new-thread".into(),
            turn_id: "dec-q-turn".into(),
            role: Role::User,
            content: "我要忘掉 2.5 英寸硬盘的型号吗？".into(),
            created_at_ms: base_ts + 20_000,
        },
    ];

    let out = dream::apply(
        &s,
        json!({
            "triggers": [],
            "merges": [],
            "deletes": [
                {"id": "c0", "evidence_seqs": [], "replacement_id": "c1"},
                {"id": "c2", "evidence_seqs": [], "replacement_id": "c1"},
                {"id": "c2", "evidence_seqs": [5], "replacement_id": null},
                {"id": "c2", "evidence_seqs": [6], "replacement_id": null},
                {"id": "c2", "evidence_seqs": [7], "replacement_id": null},
                {"id": "c2", "evidence_seqs": [8], "replacement_id": null}
            ]
        }),
        base_ts + 20_000,
    )
    .unwrap();
    let remaining_ids: Vec<&str> = out.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(remaining_ids, vec!["new_car", "newer_fact"]);

    let policy = Policy::defaults().unwrap();
    let mut s_renew = state("明年继续在深圳工作");
    s_renew.turn.messages[0].created_at_ms = base_ts - 40_000;
    let mut t1_fact = item("shenzhen", "用户在深圳工作", 2, base_ts - 60_000);
    t1_fact.created_at_ms = base_ts - 60_000;
    t1_fact.updated_at_ms = base_ts - 60_000;
    t1_fact.validity_date = "2027/01/01".into();
    s_renew.private.entries = vec![t1_fact];
    let renewed = agent_session_service::lifecycle::admit_extraction(
        &s_renew,
        json!({"private":[{
            "operation":"insert",
            "target_ids":[],
            "text":"用户在深圳工作",
            "validity_date":"2099/12/31",
            "evidence":"明年继续在深圳工作"
        }]}),
        &policy,
    )
    .unwrap()
    .private
    .unwrap();
    assert_eq!(renewed.entries[0].updated_at_ms, base_ts - 40_000);
    let mut s_dream_older = state("整理记忆");
    s_dream_older.job.kind = "dream".into();
    s_dream_older.private = renewed.clone();
    s_dream_older.dream.messages = vec![DreamDialogueMessage {
        seq: 9,
        thread_id: "t15-thread".into(),
        turn_id: "t15-turn".into(),
        role: Role::User,
        content: "我打算离开深圳了".into(),
        created_at_ms: base_ts - 50_000,
    }];
    let after_older = dream::apply(
        &s_dream_older,
        json!({"triggers":[],"merges":[],"deletes":[{"id":"c0","evidence_seqs":[9],"replacement_id":null}]}),
        base_ts + 30_000,
    )
    .unwrap();
    assert_eq!(
        after_older.entries.len(),
        1,
        "older T1.5 dialogue must not delete a fact renewed at T2"
    );
    let mut s_dream_newer = state("整理记忆");
    s_dream_newer.job.kind = "dream".into();
    s_dream_newer.private = renewed;
    s_dream_newer.dream.messages = vec![DreamDialogueMessage {
        seq: 10,
        thread_id: "t3-thread".into(),
        turn_id: "t3-turn".into(),
        role: Role::User,
        content: "我不再在深圳工作了".into(),
        created_at_ms: base_ts - 20_000,
    }];
    let after_newer = dream::apply(
        &s_dream_newer,
        json!({"triggers":[],"merges":[],"deletes":[{"id":"c0","evidence_seqs":[10],"replacement_id":null}]}),
        base_ts + 30_000,
    )
    .unwrap();
    assert!(
        after_newer.entries.is_empty(),
        "newer T3 retraction must succeed against a delayed T2 renewal"
    );

    let mut snap = MemorySnapshot::default();
    for i in 0..205 {
        let mut exp = item(&format!("exp_{i}"), &format!("过期热点记忆{i}"), 999, base_ts);
        exp.validity_date = "2020/01/01".into();
        snap.entries.push(exp);
    }
    let mut live = item("live_low", "用户对坚果严重过敏", 1, 1);
    live.validity_date = String::new();
    let today = chrono::Local::now().date_naive();
    assert_eq!(
        agent_session_service::memory::compare_for_retention(&live, &snap.entries[0], base_ts, today),
        std::cmp::Ordering::Greater
    );
    snap.entries.push(live);
    agent_session_service::lifecycle::enforce_capacity(&mut snap);
    assert_eq!(snap.entries.len(), 206);
    assert!(snap.entries.iter().any(|e| e.id == "live_low"));
}

#[tokio::test]
async fn circuit_open_defers_maintenance_job_without_burning_attempts() {
    struct CircuitOpenModel;
    #[async_trait]
    impl Model for CircuitOpenModel {
        async fn complete(&self, _: &str, _: Value, _: Duration) -> Result<Value> {
            Err(agent_session_service::error::Error::CircuitOpen)
        }
    }

    let store = Store::open(":memory:").await.unwrap();
    let s = scope("planner");
    append(&store, &s, "t_cb", Role::User, "记住我喜欢蓝山咖啡").await;

    let cancel = tokio_util::sync::CancellationToken::new();
    let wake = Arc::new(tokio::sync::Notify::new());
    let maint = Arc::new(Maintenance {
        store: store.clone(),
        model: Arc::new(CircuitOpenModel),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig {
            poll_ms: 50,
            ..Default::default()
        },
        wake,
    });
    let handle = tokio::spawn({
        let maint = maint.clone();
        let cancel = cancel.clone();
        async move { maint.run(cancel, "memory").await }
    });
    tokio::time::sleep(Duration::from_millis(120)).await;
    cancel.cancel();
    handle.await.unwrap();

    let jobs = store.jobs(s).await.unwrap();
    assert_eq!(jobs["counts"]["pending"], 1, "{jobs}");
    assert_eq!(jobs["recent"][0]["attempts"], 0, "{jobs}");
    assert!(jobs["counts"].get("canceled").is_none(), "{jobs}");
}

#[tokio::test]
async fn reused_turn_id_resets_memory_done_and_enqueue_checks_user_message() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reused_turn.db");
    let store = Store::open(&path).await.unwrap();
    let s = scope("planner");

    append(&store, &s, "t1", Role::User, "第一条用户消息").await;
    append(&store, &s, "t1", Role::Assistant, "收到").await;
    let j1 = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(j1, MaintenanceUpdate::default())
        .await
        .unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("DELETE FROM jobs", []).unwrap();
    }
    let already_done = store.enqueue_memory(s.clone(), "t1".into()).await.unwrap();
    assert_eq!(already_done["status"], "complete", "{already_done}");

    let seq2 = store
        .append(
            s.clone(),
            MessageInput {
                message_id: "t1-user-2".into(),
                turn_id: "t1".into(),
                ordinal: 2,
                role: Role::User,
                content: "第二条用户消息".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap()["message_seq"]
        .as_i64()
        .unwrap();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("DELETE FROM jobs WHERE message_seq=?1", [seq2])
            .unwrap();
    }
    let enq = store.enqueue_memory(s.clone(), "t1".into()).await.unwrap();
    assert_eq!(enq["status"], "pending", "{enq}");

    let err = store
        .append(
            s.clone(),
            MessageInput {
                message_id: "t_nouser-assistant".into(),
                turn_id: "t_nouser".into(),
                ordinal: 0,
                role: Role::Assistant,
                content: "仅助手消息".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "turn_must_start_with_user");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO turns(owner_id,home_id,thread_id,agent_id,turn_id,created_at_ms,completed_at_ms,last_seq,next_ordinal,memory_done)
             VALUES(?1,?2,?3,?4,'t_nouser',1000,1000,9999,1,1)",
            rusqlite::params![s.owner_id, s.home_id, s.thread_id, s.agent_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO private_messages(seq,owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,content,content_folded,lang,created_at_ms)
             VALUES(9999,?1,?2,?3,?4,'t_nouser','t_nouser-a',0,'assistant','仅助手消息','仅助手消息','zh-Hans',1000)",
            rusqlite::params![s.owner_id, s.home_id, s.thread_id, s.agent_id],
        )
        .unwrap();
    }
    let err = store.enqueue_memory(s, "t_nouser".into()).await.unwrap_err();
    assert_eq!(err.to_string(), "turn_missing_user");
}

#[test]
fn private_delete_does_not_require_forget_intent_and_prefilter_keeps_natural_facts() {
    let policy = Policy::defaults().unwrap();
    let mut s = state("家里那只布偶猫上周送给朋友寄养了，现在家里没宠物了");
    s.private.entries = vec![item("pet", "用户家里养了一只布偶猫", 2, now_ms())];
    let deleted = agent_session_service::lifecycle::admit_extraction(
        &s,
        json!({"private":[{
            "operation":"delete",
            "target_ids":["pet"],
            "text":"",
            "evidence":"家里那只布偶猫上周送给朋友寄养了"
        }]}),
        &policy,
    )
    .unwrap();
    assert!(deleted.private.as_ref().is_some_and(|p| p.entries.is_empty()));
    assert_eq!(deleted.deleted_private_ids, vec!["pet".to_owned()]);

    let update_empty_as_delete = agent_session_service::lifecycle::admit_extraction(
        &s,
        json!({"private":[{
            "operation":"update",
            "target_ids":["pet"],
            "text":"   ",
            "evidence":"汤圆送去我妈家长期养了，我这边现在没养猫了"
        }]}),
        &policy,
    )
    .unwrap();
    assert!(update_empty_as_delete
        .private
        .as_ref()
        .is_some_and(|p| p.entries.is_empty()));
    assert_eq!(
        update_empty_as_delete.deleted_private_ids,
        vec!["pet".to_owned()]
    );

    let err_empty_targets = agent_session_service::lifecycle::admit_extraction(
        &s,
        json!({"private":[{
            "operation":"update",
            "target_ids":[],
            "text":"",
            "evidence":"汤圆送去我妈家长期养了"
        }]}),
        &policy,
    );
    assert!(err_empty_targets.is_err());

    let mut s_noop = state("我每周三参加合唱团");
    s_noop.private.entries = vec![item("choir", "用户每周三参加合唱团", 2, now_ms())];
    let noop_empty_update = agent_session_service::lifecycle::admit_extraction(
        &s_noop,
        json!({"private":[{
            "operation":"update",
            "target_ids":["choir"],
            "text":"",
            "evidence":"我每周三参加合唱团"
        }]}),
        &policy,
    );
    assert!(
        noop_empty_update.is_err(),
        "empty-text update on affirmative restatement must NOT silently delete existing memory"
    );

    let mut s_resched = state("牙医预约改到周日下午三点");
    s_resched.private.entries = vec![item("dentist", "用户牙医预约在周六上午十点", 2, now_ms())];
    let resched_empty_update = agent_session_service::lifecycle::admit_extraction(
        &s_resched,
        json!({"private":[{
            "operation":"update",
            "target_ids":["dentist"],
            "text":"",
            "evidence":"牙医预约改到周日下午三点"
        }]}),
        &policy,
    );
    assert!(
        resched_empty_update.is_err(),
        "empty-text update on positive rescheduling must trigger correction retry instead of deleting memory"
    );

    for retract_msg in [
        "I quit.",
        "The appointment was cancelled.",
        "Ich habe aufgehört.",
        "Der Termin wurde abgesagt.",
        "Je n'habite plus à Paris.",
        "Non fumo più.",
        "Ya no vivo en Madrid.",
    ] {
        assert!(
            policy.user_has_explicit_negation_or_retraction(&[retract_msg]),
            "must recognize explicit multilingual retraction: {retract_msg}"
        );
    }
    for keep_msg in [
        "I don't eat shellfish.",
        "My daughter doesn't drink milk.",
        "I drop my kids off at school at 8am.",
        "On m'a donné rendez-vous mardi à 15h.",
        "牙医预约改到周日下午三点",
        "我每周三参加合唱团",
    ] {
        assert!(
            !policy.user_has_explicit_negation_or_retraction(&[keep_msg]),
            "must NOT treat standing habit/affirmative/reschedule as retraction: {keep_msg}"
        );
    }

    let mut s_multi = state("我每周三参加合唱团");
    s_multi.private.entries = vec![item(
        "multi",
        "用户每周三参加合唱团，每周五上陶艺课",
        2,
        now_ms(),
    )];
    let multi_res = agent_session_service::lifecycle::admit_extraction(
        &s_multi,
        json!({"private":[{
            "operation":"update",
            "target_ids":["multi"],
            "text":"",
            "evidence":"我每周三参加合唱团"
        }]}),
        &policy,
    );
    assert!(multi_res.is_err());

    let mut s_en_retract = state("The appointment was cancelled.");
    s_en_retract.private.entries = vec![item("appt", "User has dentist appointment", 2, now_ms())];
    let en_del = agent_session_service::lifecycle::admit_extraction(
        &s_en_retract,
        json!({"private":[{
            "operation":"update",
            "target_ids":["appt"],
            "text":"",
            "evidence":"The appointment was cancelled."
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(en_del.deleted_private_ids, vec!["appt".to_owned()]);

    let mut s_en_habit = state("I don't eat shellfish.");
    s_en_habit.private.entries = vec![item("sh", "User does not eat shellfish", 2, now_ms())];
    assert!(agent_session_service::lifecycle::admit_extraction(
        &s_en_habit,
        json!({"private":[{
            "operation":"update",
            "target_ids":["sh"],
            "text":"",
            "evidence":"I don't eat shellfish."
        }]}),
        &policy,
    )
    .is_err());

    let rules = agent_session_service::private_policy::rules().unwrap();
    for fact in [
        "提高睡眠质量，我每天十点半准时睡",
        "降低糖分摄入，我戒奶茶了",
        "播放列表里我都只听轻音乐",
        "打开书房文件柜第二层就能找到房产证",
    ] {
        assert!(!rules.no_information(fact), "falsely dropped fact: {fact}");
    }
}

#[test]
fn private_update_refreshes_last_confirmed_and_dream_round_robins_cold_memories() {
    let policy = Policy::defaults().unwrap();
    let now = now_ms();
    let old_ts = now - 180 * 86_400_000;
    let mut old_mem = item("coffee_old", "用户每天早上喝黑咖啡", 1, old_ts);
    old_mem.created_at_ms = old_ts;
    old_mem.updated_at_ms = old_ts;
    old_mem.last_accessed_at_ms = old_ts;
    assert!(agent_session_service::memory::score(&old_mem, now) < 0.20);

    let mut s_upd = state("我现在已经不喝黑咖啡了，改成喝绿茶");
    s_upd.private.entries = vec![old_mem];
    let updated = agent_session_service::lifecycle::admit_extraction(
        &s_upd,
        json!({"private":[{
            "operation":"update",
            "target_ids":["coffee_old"],
            "text":"用户现在改喝绿茶，不再喝黑咖啡",
            "recall_triggers":["饮品","茶饮","早晨"],
            "evidence":"我现在已经不喝黑咖啡了，改成喝绿茶"
        }]}),
        &policy,
    )
    .unwrap();
    let refreshed = &updated.private.unwrap().entries[0];
    assert!(refreshed.usage.last_confirmed_at_ms.is_some());
    assert!(agent_session_service::memory::score(refreshed, now) >= 0.99);

    let mut s_dream = state("忽略");
    s_dream.job.kind = "dream".into();
    let base_ts = 50_000_000i64;
    let mut entries = Vec::new();
    for i in 0..50 {
        let mut m = item(&format!("hot_rev_{i}"), &format!("热门已审记录{i}"), 80, base_ts);
        m.created_at_ms = base_ts - 10_000 + i as i64;
        m.updated_at_ms = base_ts - 10_000 + i as i64;
        m.recall_triggers = vec![format!("场景词{i}")];
        m.usage.last_reviewed_at_ms = Some(base_ts - 1_000);
        entries.push(m);
    }
    let mut cold_missing = item("cold_missing", "阁楼工具箱里有六角扳手套装", 1, 1);
    cold_missing.created_at_ms = 1;
    cold_missing.updated_at_ms = 1;
    cold_missing.last_accessed_at_ms = 1;
    cold_missing.recall_triggers = vec![];
    cold_missing.usage.last_reviewed_at_ms = None;
    entries.push(cold_missing);

    for k in 0..5 {
        let mut recent = item(&format!("recent_{k}"), &format!("最近新增独立事项{k}"), 1, base_ts + 5_000 + k as i64);
        recent.created_at_ms = base_ts + 5_000 + k as i64;
        recent.updated_at_ms = base_ts + 5_000 + k as i64;
        recent.recall_triggers = vec![format!("新事项{k}")];
        entries.push(recent);
    }
    s_dream.private.entries = entries;
    s_dream.dream.last_dream_at_ms = base_ts;

    let d_in = dream::input(&s_dream);
    let sent_mem = d_in["memory"].as_array().unwrap();
    assert!(
        sent_mem.iter().any(|m| m["text"] == "阁楼工具箱里有六角扳手套装"),
        "cold missing-trigger memory must be selected by Dream round-robin"
    );

    let applied = dream::apply(
        &s_dream,
        json!({"triggers":[],"merges":[],"deletes":[]}),
        base_ts + 10_000,
    )
    .unwrap();
    let cold_after = applied
        .entries
        .iter()
        .find(|m| m.id == "cold_missing")
        .unwrap();
    assert_eq!(cold_after.usage.last_reviewed_at_ms, Some(base_ts + 10_000));
    assert_eq!(cold_after.usage.access_count, 1);
    assert_eq!(cold_after.last_accessed_at_ms, 1);
}

#[tokio::test]
async fn dream_caps_at_30_items_and_1500_token_budget_whichever_hits_first() {
    let now = 1_797_400_000_000i64;
    let today = chrono::Local::now().date_naive();
    let mut s = state("以后家里设备设置按最新习惯执行");
    s.private.entries = (0..60)
        .map(|i| {
            let mut m = item(
                &format!("m{i}"),
                &format!("家庭习惯与设备设置记录条目编号{i}：{}", "详细信息描述段落内容".repeat(4)),
                1,
                now - (i as i64) * 3_600_000,
            );
            m.updated_at_ms = now - (i as i64) * 3_600_000;
            m.created_at_ms = now - (i as i64) * 3_600_000;
            m.recall_triggers = vec![format!("触发词{i}甲"), format!("触发词{i}乙")];
            m
        })
        .collect();
    s.job.kind = "dream".into();
    s.dream.last_dream_at_ms = now - 15 * 3_600_000;
    s.dream.messages = vec![DreamDialogueMessage {
        seq: 10,
        thread_id: "t1".into(),
        turn_id: "turn-1".into(),
        role: Role::User,
        content: "以后家里设备设置按最新习惯执行".into(),
        created_at_ms: now,
    }];
    s.dream.end_seq = 10;
    s.dream.through_seq = 10;
    let (indices, payload) = dream::input_as_of(&s, today);
    let sent = payload["memory"].as_array().unwrap();
    assert_eq!(indices.len(), sent.len());
    assert!(sent.len() <= dream::DREAM_MAX_CANDIDATES);
    assert!(sent.len() <= 30);
    let mem_tokens: u32 = sent
        .iter()
        .map(|v| agent_session_service::model::estimate_tokens(&serde_json::to_string(v).unwrap()))
        .sum();
    assert!(
        mem_tokens <= dream::DREAM_MEMORY_TOKEN_BUDGET + 30,
        "mem_tokens={mem_tokens} sent_len={}",
        sent.len()
    );
    assert_eq!(payload["limits"]["memory_text_bytes"], 200);
}

struct SoftLimitModel {
    captured_limit: Arc<Mutex<Option<u64>>>,
    reply_text: String,
}

#[async_trait]
impl Model for SoftLimitModel {
    async fn complete(&self, _task: &str, input: Value, _budget: Duration) -> Result<Value> {
        *self.captured_limit.lock().unwrap() = input["limits"]["memory_text_bytes"].as_u64();
        Ok(json!({
            "private": [{
                "operation": "insert",
                "target_ids": [],
                "text": self.reply_text,
                "recall_triggers": ["忌口", "晚饭"],
                "validity_date": "",
                "evidence": self.reply_text
            }]
        }))
    }
}

#[tokio::test]
async fn extract_private_soft_200b_limit_guides_without_hard_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("soft200.sqlite")).await.unwrap();
    let sc = Scope {
        owner_id: "u1".into(),
        home_id: "h1".into(),
        thread_id: "t1".into(),
        agent_id: "uclaw".into(),
    };
    let long_user_msg = "我妈妈对海鲜虾蟹严重过敏，平时做饭和外出聚餐都绝对不能放海鲜，同时爸爸完全不吃辣也不喝冰水，家里晚饭一定要清淡少油少盐，周末聚餐前记得提前跟餐厅确认忌口和座位安排，并且家里老人晚上十点后需要保持安静。";
    assert!(long_user_msg.len() > 220 && long_user_msg.len() < 450);
    store
        .append(
            sc.clone(),
            MessageInput {
                message_id: "m1".into(),
                turn_id: "turn-1".into(),
                ordinal: 0,
                role: Role::User,
                content: long_user_msg.into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    let captured_limit = Arc::new(Mutex::new(None::<u64>));
    let model = Arc::new(SoftLimitModel {
        captured_limit: captured_limit.clone(),
        reply_text: long_user_msg.to_owned(),
    });
    let maint = Maintenance {
        store: store.clone(),
        model,
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(tokio::sync::Notify::new()),
    };
    let extract = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update = maint.process(&extract).await.unwrap();
    store.finish_job(extract, update).await.unwrap();
    assert_eq!(*captured_limit.lock().unwrap(), Some(200));
    let st = store.private(sc).await.unwrap();
    assert_eq!(st.entries.len(), 1);
    assert_eq!(st.entries[0].text, long_user_msg);
    assert!(st.entries[0].text.len() > 200);
}

#[test]
fn dream_trigger_updates_preserve_existing_on_empty_and_merge_new_triggers() {
    let now = now_ms();
    let mut s = state("整理记忆");
    s.job.kind = "dream".into();
    let mut keep_empty = item("m1", "Me llamo Diego Navarro, soy diseñador industrial y vivo en Valencia.", 2, now);
    keep_empty.recall_triggers = vec!["nombre".into(), "profesión".into(), "ubicación".into()];
    let mut keep_text_overlap = item("m2", "Tenemos un corgi llamado Malta en casa.", 2, now);
    keep_text_overlap.recall_triggers = vec!["perro".into(), "animal".into(), "pet".into()];
    let mut enrich = item("m3", "Mi hijo estudia ingeniería mecánica en la universidad de Bilbao.", 2, now);
    enrich.recall_triggers = vec!["estudios".into()];
    s.private.entries = vec![keep_empty, keep_text_overlap, enrich];

    let out = dream::apply(
        &s,
        json!({
            "triggers": [
                {"id": "c0", "recall_triggers": []},
                {"id": "c1", "recall_triggers": ["Malta", "corgi"]},
                {"id": "c2", "recall_triggers": ["familiares", "carrera"]}
            ],
            "merges": [],
            "deletes": []
        }),
        now,
    )
    .unwrap();

    let e1 = out.entries.iter().find(|e| e.id == "m1").unwrap();
    assert_eq!(e1.recall_triggers, vec!["nombre", "profesión", "ubicación"]);
    let e2 = out.entries.iter().find(|e| e.id == "m2").unwrap();
    assert_eq!(e2.recall_triggers, vec!["perro", "animal", "pet"]);
    let e3 = out.entries.iter().find(|e| e.id == "m3").unwrap();
    assert_eq!(e3.recall_triggers, vec!["familiares", "carrera", "estudios"]);
}
