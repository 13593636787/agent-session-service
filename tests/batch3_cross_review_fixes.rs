use agent_session_service::{
    contract::{
        CallerPrincipal, DreamDialogueMessage, MaintenanceUpdate, MemoryEntry, MemoryKind,
        MemoryUsage, MessageInput, Role, Scope, SecurityTier, SubjectKind, DEFAULT_PUBLIC_AGENT,
    },
    dates::infer_future_validity_date,
    error::{Error, Result},
    lang::Lang,
    lifecycle::{Maintenance, MaintenanceConfig},
    model::Model,
    retrieval::rank_fallback_with_context_trace_for_lang,
    shared::{Operation, Policy, PublicProposal},
    store::{
        entries::CleanupReport,
        memory_crud::{
            DeletePublicMemoryInput, UpsertPrivateMemoryInput, UpsertPublicMemoryInput,
        },
        Store,
    },
    text_norm::has_implicit_pronoun,
};
use async_trait::async_trait;
use chrono::NaiveDate;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

struct ScriptedModel {
    replies: Mutex<VecDeque<(&'static str, Result<Value>)>>,
    calls: Mutex<Vec<String>>,
}

impl ScriptedModel {
    fn new(replies: Vec<(&'static str, Result<Value>)>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Model for ScriptedModel {
    async fn complete(&self, task: &str, _input: Value, _: Duration) -> Result<Value> {
        self.calls.lock().unwrap().push(task.to_owned());
        let (expected, out) = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected model call for task={task}"));
        assert_eq!(task, expected);
        out
    }
}

fn scope(owner: &str, home: &str, thread: &str, agent: &str) -> Scope {
    Scope {
        owner_id: owner.into(),
        home_id: home.into(),
        thread_id: thread.into(),
        agent_id: agent.into(),
    }
}

fn verified_principal(owner: &str, home: &str, agent: &str) -> CallerPrincipal {
    CallerPrincipal {
        owner_id: owner.into(),
        home_id: home.into(),
        agent_id: agent.into(),
        subject_kind: SubjectKind::User,
        security_tier: SecurityTier::Verified,
    }
}

fn unverified_principal(owner: &str, home: &str, agent: &str) -> CallerPrincipal {
    CallerPrincipal {
        owner_id: owner.into(),
        home_id: home.into(),
        agent_id: agent.into(),
        subject_kind: SubjectKind::User,
        security_tier: SecurityTier::UnverifiedVoice,
    }
}

fn msg(turn: &str, id: &str, ordinal: u32, role: Role, content: &str) -> MessageInput {
    MessageInput {
        message_id: id.into(),
        turn_id: turn.into(),
        ordinal,
        role,
        content: content.into(),
        lang: "zh-Hans".into(),
    }
}

#[tokio::test]
async fn p0_1_non_public_writer_cannot_breach_unverified_thread_or_write_invalid_thread_id() {
    let store = Store::open(":memory:").await.unwrap();
    let uv = unverified_principal("usr:alice", "h1", DEFAULT_PUBLIC_AGENT);
    store
        .append_non_verified_public_message(
            uv,
            "voice-01".into(),
            msg("t1", "m1", 0, Role::User, "打开客厅灯"),
        )
        .await
        .unwrap();

    let err_cross = store
        .append(
            scope("usr:alice", "h1", "voice-01", "uclaw"),
            msg("t2", "m2", 0, Role::User, "记一下我喜欢喝拿铁"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_cross, Error::Forbidden));

    let err_slash = store
        .append(
            scope("usr:alice", "h1", "bad/thread", "uclaw"),
            msg("t3", "m3", 0, Role::User, "测试"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_slash, Error::Invalid("invalid_thread_id")));
}

#[tokio::test]
async fn p0_2_expired_private_cleanup_bumps_revision_preventing_resurrection() {
    let store = Store::open(":memory:").await.unwrap();
    let p = verified_principal("usr:alice", "h1", "uclaw");
    let s = scope("usr:alice", "h1", "t1", "uclaw");

    store
        .upsert_private_memory(
            p,
            UpsertPrivateMemoryInput {
                home_id: None,
                agent_id: None,
                id: Some("exp1".into()),
                namespace: None,
                memory_key: None,
                text: "用户2020年去杭州出差".into(),
                recall_triggers: Some(vec!["出差".into()]),
                validity_date: Some("2020/01/01".into()),
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: None,
            },
        )
        .await
        .unwrap();

    store
        .append(s.clone(), msg("t1", "m1", 0, Role::User, "我养了一只橘猫"))
        .await
        .unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    let stale_snap = job.private.clone();
    assert_eq!(stale_snap.entries.len(), 1);

    let report: CleanupReport = store
        .cleanup_expired_records_at(chrono::Utc::now().timestamp_millis())
        .await
        .unwrap();
    assert_eq!(report.expired_private_memories, 1);

    let mut updated_mem = stale_snap;
    let mut new_entry = updated_mem.entries[0].clone();
    new_entry.id = "new1".into();
    new_entry.text = "用户养了一只橘猫".into();
    new_entry.validity_date.clear();
    updated_mem.entries.push(new_entry);

    let finish_err = store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(updated_mem),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(finish_err, Error::Conflict("revision_conflict")));
    assert!(store.private(s).await.unwrap().entries.is_empty());
}

#[tokio::test]
async fn p0_4_and_p1_1_multi_intent_commits_both_and_pure_public_restatement_never_leaks_private() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("usr:alice", "h1", "t-multi", "ha_agent");

    let model1 = ScriptedModel::new(vec![
        (
            "extract_public_memory",
            Ok(json!({
                "shared": [{
                    "operation": "upsert",
                    "category": "reply_preferences",
                    "id": "",
                    "value": {"text": "回复简短一点"},
                    "evidence": "以后回复简短一点"
                }]
            })),
        ),
        (
            "extract_private_memory",
            Ok(json!({
                "private": [{
                    "operation": "insert",
                    "target_ids": [],
                    "text": "用户对花生过敏",
                    "recall_triggers": ["饮食禁忌", "过敏源"],
                    "validity_date": "",
                    "evidence": "另外我对花生过敏"
                }]
            })),
        ),
    ]);
    let worker1 = Maintenance {
        store: store.clone(),
        model: model1.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };

    store
        .append(
            s.clone(),
            msg("t1", "m1", 0, Role::User, "以后回复简短一点，另外我对花生过敏"),
        )
        .await
        .unwrap();
    let job1 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let upd1 = worker1.process(&job1).await.unwrap();
    assert_eq!(upd1.shared.len(), 1);
    assert!(upd1.private.is_some());
    store.finish_job(job1, upd1).await.unwrap();
    assert_eq!(store.shared(s.clone()).await.unwrap().len(), 1);
    assert_eq!(store.private(s.clone()).await.unwrap().entries.len(), 1);
    assert_eq!(
        model1.calls(),
        vec!["extract_public_memory", "extract_private_memory"]
    );

    let model2 = ScriptedModel::new(vec![(
        "extract_public_memory",
        Ok(json!({ "shared": [] })),
    )]);
    let worker2 = Maintenance {
        store: store.clone(),
        model: model2.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };
    store
        .append(
            scope("usr:alice", "h1", "t-restate", "uclaw"),
            msg("t2", "m2", 0, Role::User, "以后回复简短一点"),
        )
        .await
        .unwrap();
    let job2 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let upd2 = worker2.process(&job2).await.unwrap();
    assert!(upd2.shared.is_empty());
    assert!(upd2.private.is_none());
    store.finish_job(job2, upd2).await.unwrap();
    assert!(store
        .private(scope("usr:alice", "h1", "t-restate", "uclaw"))
        .await
        .unwrap()
        .entries
        .is_empty());
    assert_eq!(model2.calls(), vec!["extract_public_memory"]);
}

#[test]
fn p0_5_multi_sentence_public_evidence_blocks_temporary_bypass() {
    let policy = Policy::defaults().unwrap();
    let msg_text = "把次卧叫做宝宝房。今晚临时把默认音量上限调到20";
    let bad_prop = PublicProposal {
        operation: Operation::Upsert,
        category: "volume_preference".into(),
        id: String::new(),
        value: json!({"defaultVolumeCap": "20"}),
        evidence: msg_text.into(),
    };
    assert!(!policy.admits(&bad_prop, &[msg_text]));
    assert!(policy.has_any_blocked_sentence(msg_text));

    let good_prop = PublicProposal {
        operation: Operation::Upsert,
        category: "device_aliases".into(),
        id: String::new(),
        value: json!({"alias": "宝宝房", "map": "次卧"}),
        evidence: "把次卧叫做宝宝房".into(),
    };
    assert!(policy.admits(&good_prop, &[msg_text]));
}

#[test]
fn p0_6_future_validity_date_blocks_de_es_morning_and_cross_fact_contagion() {
    let today = NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
    assert_eq!(
        infer_future_validity_date(
            "Heute Morgen habe ich den Wasserfilter gewechselt",
            "User changed water filter this morning",
            today,
            Some(Lang::De),
        ),
        None
    );
    assert_eq!(
        infer_future_validity_date(
            "Mein Büro ist am Morgen sehr sonnig",
            "User's office is sunny in the morning",
            today,
            Some(Lang::De),
        ),
        None
    );
    assert_eq!(
        infer_future_validity_date(
            "Mi oficina tiene mucho sol en la mañana",
            "User's office is sunny in the morning",
            today,
            Some(Lang::Es),
        ),
        None
    );
}

#[tokio::test]
async fn p0_8_and_p1_6_dream_alias_preserves_triggers_and_existing_kv_first() {
    let store = Store::open(":memory:").await.unwrap();
    let p = verified_principal("usr:alice", "h1", "uclaw");
    let s = scope("usr:alice", "h1", "t-dream", "uclaw");
    let existing_triggers: Vec<String> = (1..=6).map(|i| format!("旧词{i}")).collect();
    store
        .upsert_private_memory(
            p,
            UpsertPrivateMemoryInput {
                home_id: None,
                agent_id: None,
                id: None,
                namespace: Some("memory_md".into()),
                memory_key: Some("MEMORY.md".into()),
                text: "用户饮食忌口规则".into(),
                recall_triggers: Some(existing_triggers.clone()),
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: None,
            },
        )
        .await
        .unwrap();

    // First verify P1-6 private update targeting protected KV does not spawn shadow duplicate
    let priv_model = ScriptedModel::new(vec![(
        "extract_private_memory",
        Ok(json!({
            "private": [{
                "operation": "update",
                "target_ids": ["c0"],
                "text": "用户饮食忌口规则...",
                "recall_triggers": ["健康"],
                "validity_date": "",
                "evidence": "我还是坚持少盐饮食"
            }]
        })),
    )]);
    let priv_worker = Maintenance {
        store: store.clone(),
        model: priv_model,
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };
    store
        .append(s.clone(), msg("t1", "m1", 0, Role::User, "我还是坚持少盐饮食"))
        .await
        .unwrap();
    let job_priv = store.claim_job_kind("memory").await.unwrap().unwrap();
    let upd_priv = priv_worker.process(&job_priv).await.unwrap();
    store.finish_job(job_priv, upd_priv).await.unwrap();
    assert_eq!(
        store.private(s.clone()).await.unwrap().entries.len(),
        1,
        "targeting protected KV entry must not spawn a non-KV shadow duplicate"
    );

    // Next verify P0-8 triggers alias + P1-6 existing triggers kept FIRST during Dream
    let dream_model = ScriptedModel::new(vec![(
        "dream_consolidate",
        Ok(json!({
            "triggers": [{"id": "c0", "triggers": ["饮食禁忌", "聚餐", "新词3", "新词4"]}],
            "merges": [],
            "deletes": []
        })),
    )]);
    let dream_worker = Maintenance {
        store: store.clone(),
        model: dream_model,
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };
    for i in 2..=6 {
        store
            .append(
                s.clone(),
                msg(&format!("td{i}"), &format!("md{i}"), 0, Role::User, "继续聊饮食"),
            )
            .await
            .unwrap();
    }
    let dream_snap = store.claim_job_kind("memory").await.unwrap().unwrap();
    let mut fake_dream = dream_snap;
    fake_dream.job.kind = "dream".into();
    fake_dream.dream.messages = fake_dream
        .turn
        .messages
        .iter()
        .map(|m| DreamDialogueMessage {
            seq: m.seq,
            thread_id: s.thread_id.clone(),
            turn_id: m.input.turn_id.clone(),
            role: m.input.role.clone(),
            content: m.input.content.clone(),
            created_at_ms: m.created_at_ms,
        })
        .collect();
    fake_dream.dream.through_seq = fake_dream.job.message_seq;
    fake_dream.dream.end_seq = fake_dream.job.message_seq;
    let dream_upd = dream_worker.process(&fake_dream).await.unwrap();
    let final_trigs = &dream_upd.private.unwrap().entries[0].recall_triggers;
    for old in &existing_triggers {
        assert!(
            final_trigs.contains(old),
            "existing KV trigger {old} was evicted: {final_trigs:?}"
        );
    }
    assert!(
        final_trigs.contains(&"饮食禁忌".to_owned()),
        "alias 'triggers' was wiped instead of normalized: {final_trigs:?}"
    );
    assert_eq!(final_trigs.len(), 8);
}

#[tokio::test]
async fn p1_2_delete_public_validates_category_and_scope_type_filters() {
    let store = Store::open(":memory:").await.unwrap();
    let p = verified_principal("usr:alice", "h1", DEFAULT_PUBLIC_AGENT);
    let created = store
        .upsert_public_memory(
            p.clone(),
            true,
            UpsertPublicMemoryInput {
                home_id: None,
                agent_id: None,
                category: "device_aliases".into(),
                scope_type: Some("home".into()),
                memory_id: None,
                memory_key: Some("宝宝房".into()),
                value: json!({"alias": "宝宝房", "map": "次卧"}),
                expected_revision: None,
                source_turn_id: None,
            },
        )
        .await
        .unwrap();
    let uid = created["memory"]["memory_id"].as_str().unwrap().to_owned();

    let wrong_scope = store
        .delete_public_memory(
            p.clone(),
            true,
            uid.clone(),
            DeletePublicMemoryInput {
                home_id: None,
                category: None,
                scope_type: Some("user".into()),
                memory_id: Some(uid.clone()),
                expected_revision: None,
                all: false,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(wrong_scope, Error::Invalid("delete_filter_mismatch")));

    let wrong_cat = store
        .delete_public_memory(
            p,
            true,
            uid.clone(),
            DeletePublicMemoryInput {
                home_id: None,
                category: Some("media_preferences".into()),
                scope_type: None,
                memory_id: Some(uid),
                expected_revision: None,
                all: false,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(wrong_cat, Error::Invalid("delete_filter_mismatch")));
    assert_eq!(
        store
            .shared(scope("usr:alice", "h1", "t1", DEFAULT_PUBLIC_AGENT))
            .await
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn p1_5_explicit_negation_fixes_cross_lang_false_positives_and_missing_forms() {
    let policy = Policy::defaults().unwrap();
    for non_retract in [
        "I plan to retire in 2030",
        "Je ne dors pas plus de six heures",
        "Non dormo più di sei ore",
        "雨停了我们出门散步吧",
        "今天例会结束了",
    ] {
        assert!(
            !policy.user_has_explicit_negation_or_retraction(&[non_retract]),
            "unexpected false positive on: {non_retract}"
        );
    }
    for retract in [
        "I don't have any pets",
        "Bitte meine Allergie löschen",
        "La réunion a été annulée",
        "He vendido mi coche",
        "我的花生过敏已经好了",
        "我把猫送给朋友养了",
    ] {
        assert!(
            policy.user_has_explicit_negation_or_retraction(&[retract]),
            "expected explicit retraction on: {retract}"
        );
    }
}

#[tokio::test]
async fn p1_10_and_p1_11_mixed_fts_instr_kv_recall_and_french_impersonal() {
    assert!(!has_implicit_pronoun(
        "Il faut changer le filtre de la cuisine ?",
        Some(Lang::Fr)
    ));
    assert!(!has_implicit_pronoun(
        "Il y a du soleil aujourd'hui ?",
        Some(Lang::Fr)
    ));

    let kv_entry = MemoryEntry {
        id: "md1".into(),
        kind: MemoryKind::Memory,
        text: "客厅路由器WiFi6型号AX86U；健康饮食要求：出差期间不能吃海鲜和花生".into(),
        created_at_ms: 1000,
        create_time: "2026/12/01".into(),
        validity_date: String::new(),
        updated_at_ms: 1000,
        last_accessed_at_ms: 1000,
        source_thread_id: String::new(),
        source_turn_id: String::new(),
        user_asserted: true,
        evidence: String::new(),
        recall_triggers: vec!["饮食禁忌".into()],
        usage: MemoryUsage::default(),
        namespace: "memory_md".into(),
        memory_key: "DEPLOY_CHECKLIST.md".into(),
        row_revision: 1,
    };
    let (hits1, _) = rank_fallback_with_context_trace_for_lang(
        "下周坐G102高铁出差，饮食上有什么要注意的？",
        None,
        std::slice::from_ref(&kv_entry),
        2000,
        3,
        Some(Lang::ZhHans),
    );
    assert_eq!(hits1.len(), 1);
    assert_eq!(hits1[0].id, "md1");

    let (hits2, _) = rank_fallback_with_context_trace_for_lang(
        "DEPLOY_CHECKLIST.md 里写了什么",
        None,
        &[kv_entry],
        2000,
        3,
        Some(Lang::ZhHans),
    );
    assert_eq!(hits2.len(), 1);
    assert_eq!(hits2[0].id, "md1");

    let store = Store::open(":memory:").await.unwrap();
    let s = scope("usr:alice", "h1", "t-fts", "uclaw");
    store
        .append(
            s.clone(),
            msg("t1", "m1", 0, Role::User, "厨房净水器滤芯，型号MRO-800G"),
        )
        .await
        .unwrap();
    store
        .append(
            s.clone(),
            msg("t1", "m2", 1, Role::Assistant, "好的已记录MRO-800G滤芯"),
        )
        .await
        .unwrap();
    let turns = store
        .search_turns_with_lang(
            s,
            vec![(None, None)],
            vec![vec!["MRO-800G 滤芯".into()]],
            5,
            Some(Lang::ZhHans),
        )
        .await
        .unwrap();
    assert_eq!(turns.len(), 1);
}
