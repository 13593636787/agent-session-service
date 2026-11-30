mod support;
use agent_session_service::{
    contract::*, lifecycle::enforce_capacity, private_policy::rules, store::Store,
};
fn entry(id: &str, text: &str, tier: MemoryTier, time: i64) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        tier,
        created_at_ms: time,
        updated_at_ms: time,
        last_accessed_at_ms: time,
        source_thread_id: "t".into(),
        source_turn_id: "turn".into(),
        user_asserted: true,
        evidence: text.into(),
        superseded_by: None,
        usage: Default::default(),
    }
}
#[test]
fn deterministic_rules_cannot_create_or_replace_profile_without_dream() {
    let rules = rules().unwrap();
    let facts = [
        "我叫小明",
        "我的性别是男性",
        "我是老师",
        "我住在苏州",
        "我的性格内向",
        "我喜欢民谣",
        "我现在是工程师",
    ];
    let mut s = MemorySnapshot {
        entries: facts
            .iter()
            .enumerate()
            .map(|(i, t)| entry(&i.to_string(), t, MemoryTier::Active, i as i64))
            .collect(),
        ..Default::default()
    };
    rules.reconcile(&mut s);
    assert!(s.entries.iter().all(|m| m.tier == MemoryTier::Active));
    assert!(s.entries.iter().all(|m| m.superseded_by.is_none()));
    let s = MemorySnapshot {
        entries: vec![entry("p", "我喜欢民谣", MemoryTier::Active, 1)],
        ..Default::default()
    };
    let mut s = s;
    rules.reconcile(&mut s);
    assert_eq!(s.entries[0].tier, MemoryTier::Active);
    let mut s = MemorySnapshot {
        entries: vec![entry("p", "我是老师", MemoryTier::Active, 1)],
        ..Default::default()
    };
    s.entries[0].user_asserted = false;
    rules.reconcile(&mut s);
    assert_eq!(s.entries[0].tier, MemoryTier::Active);
}
#[test]
fn deterministic_conflict_and_noise_filters_preserve_mixed_facts() {
    let rules = rules().unwrap();
    for text in ["你好", "打开卧室灯", "播放周杰伦的歌", "我今天很开心"] {
        assert!(!rules.admits(text), "{text}");
    }
    for text in [
        "以后每天提醒我跑步",
        "我现在是工程师",
        "周六会议时间改为十点",
    ] {
        assert!(rules.admits(text), "{text}");
    }
    let mut s = MemorySnapshot {
        entries: vec![
            entry("old", "项目预算是300元", MemoryTier::Active, 1),
            entry("new", "项目预算改为500元", MemoryTier::Active, 2),
        ],
        ..Default::default()
    };
    rules.reconcile(&mut s);
    assert_eq!(s.entries[0].superseded_by.as_deref(), Some("new"));
    assert_eq!(s.entries[0].tier, MemoryTier::Outdated);
}
#[test]
fn cold_pressure_evicts_unused_over_seven_days_before_recent_recall() {
    let now = now_ms();
    let mut s = MemorySnapshot::default();
    for n in 0..12 {
        let mut m = entry(
            &n.to_string(),
            &"旧事实".repeat(130),
            MemoryTier::Outdated,
            now - 10 * 86400000,
        );
        m.updated_at_ms = now;
        m.usage.cold_since_ms = Some(now);
        s.entries.push(m);
    }
    s.entries[0].last_accessed_at_ms = now;
    s.entries[0].usage.recall_count = 2;
    enforce_capacity(&mut s);
    assert!(memory_bytes(&s.entries, MemoryTier::Outdated) <= OUTDATED_BYTES);
    assert!(s.entries.iter().any(|m| m.id == "0"));
    assert!(s.entries.len() < 12);
}
#[tokio::test]
async fn cold_promotion_is_atomic_bounded_and_superseded_facts_never_resurrect() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).await.unwrap();
    let s = Scope {
        owner_id: "o".into(),
        home_id: "h".into(),
        agent_id: "a".into(),
        thread_id: "t".into(),
    };
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute(
        "INSERT INTO private_state(owner_id,home_id,agent_id) VALUES('o','h','a')",
        [],
    )
    .unwrap();
    for n in 0..6 {
        c.execute("INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,tier,created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,superseded_by) VALUES('o','h','a',?1,?2,?3,1,1,1,'t','turn',1,'',?4)",rusqlite::params![n.to_string(),"事实".repeat(150),if n<4{"active"}else{"outdated"},if n==5{Some("new")}else{None}]).unwrap();
    }
    store
        .touch(s.clone(), vec!["4".into(), "5".into()])
        .await
        .unwrap();
    let memory = store.private(s.clone()).await.unwrap();
    let m = memory.entries.iter().find(|m| m.id == "4").unwrap();
    assert_eq!(m.tier, MemoryTier::Active);
    assert_eq!(m.usage.recall_count, 1);
    assert!(m.usage.last_promoted_at_ms.is_some());
    assert_eq!(
        memory.entries.iter().find(|m| m.id == "5").unwrap().tier,
        MemoryTier::Outdated
    );
    assert!(memory_bytes(&memory.entries, MemoryTier::Active) <= ACTIVE_MEMORY_BYTES);
    assert_eq!(memory.revision, 1);
    store.touch(s.clone(), vec!["4".into()]).await.unwrap();
    assert_eq!(
        store
            .private(s)
            .await
            .unwrap()
            .entries
            .iter()
            .find(|m| m.id == "4")
            .unwrap()
            .usage
            .recall_count,
        2
    );
}
#[test]
fn note_gate_drops_noise_duplicates_and_tools_but_keeps_new_entities() {
    let rules = rules().unwrap();
    let turn = Turn {
        turn_id: "t".into(),
        completed_at_ms: 1,
        messages: [
            (Role::User, "你好。打开卧室灯。我的项目预算是500元。"),
            (Role::Tool, "用户名是root"),
            (Role::Assistant, "好的"),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (role, text))| Message {
            memory_extracted: false,
            seq: i as i64,
            created_at_ms: 1,
            input: MessageInput {
                message_id: i.to_string(),
                turn_id: "t".into(),
                ordinal: i as u32,
                role,
                content: text.into(),
                final_message: false,
            },
        })
        .collect(),
    };
    let kept = rules.note_turn(&turn, "");
    assert_eq!(kept.messages.len(), 1);
    assert_eq!(kept.messages[0].input.content, "我的项目预算是500元。");
    assert!(rules
        .note_turn(&turn, "我的项目预算是500元。")
        .messages
        .is_empty());
    for text in [
        "你好",
        "打开卧室灯",
        "什么是量子力学",
        "1+1等于几",
        "我今天很开心",
    ] {
        assert!(rules.skip_recall(text), "{text}");
    }
    for text in [
        "我的项目预算是多少",
        "之前的旅游计划",
        "我住在哪里",
        "播放上次推荐的音乐",
    ] {
        assert!(!rules.skip_recall(text), "{text}");
    }
}
#[tokio::test]
async fn v1_migration_preserves_public_rows_jobs_foreign_keys_and_tool_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        let schema = include_str!("../evaluation/schema_v5.sql")
            .replace(" document_json TEXT NOT NULL DEFAULT '{}',\n", "")
            .replace(",'tool'", "")
            .replace("usage_json TEXT NOT NULL DEFAULT '{}',\n ", "")
            .replace("user_version = 5", "user_version = 1");
        c.execute_batch(&schema).unwrap();
        c.execute_batch("INSERT INTO turns VALUES('o','h','t','master_agent','t1',1,NULL,1,1,0,0); INSERT INTO private_messages VALUES(1,'o','h','t','master_agent','t1','m1',0,'user','你好','你好',0,1); INSERT INTO public_messages VALUES(1,'o','h','t','t1','m1',0,'user','你好',0,1);").unwrap();
    }
    let store = Store::open(&path).await.unwrap();
    let s = Scope {
        owner_id: "o".into(),
        home_id: "h".into(),
        thread_id: "t".into(),
        agent_id: "master-agent".into(),
    };
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: "tool".into(),
                turn_id: "t1".into(),
                ordinal: 1,
                role: Role::Tool,
                content: "result".into(),
                final_message: false,
            },
        )
        .await
        .unwrap();
    let c = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(
        c.query_row("SELECT count(*) FROM public_messages", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        9
    );
    assert!(c
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .query([])
        .unwrap()
        .next()
        .unwrap()
        .is_none());
}

#[test]
fn capacity_keeps_hot_facts_and_cross_tier_merge_requires_review() {
    let mut s = MemorySnapshot {
        entries: vec![
            entry("a", "周六去古镇", MemoryTier::Active, 1),
            entry("b", "周日去书店", MemoryTier::Active, 2),
        ],
        ..Default::default()
    };
    enforce_capacity(&mut s);
    assert!(s.entries.iter().all(|m| m.tier == MemoryTier::Active));
    s.entries[0].tier = MemoryTier::Outdated;
    assert!(support::compact(&s, &["a", "b"], "周六古镇周日书店", false).is_err());
    let merged = support::compact(&s, &["a", "b"], "周六古镇周日书店", true).unwrap();
    assert_eq!(
        merged
            .entries
            .iter()
            .filter(|m| m.tier == MemoryTier::Active)
            .count(),
        1
    );
}

#[tokio::test]
async fn migrating_old_profile_partition_applies_capacity_without_semantic_reclassification() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        let schema = include_str!("../evaluation/schema_v5.sql")
            .replace(" document_json TEXT NOT NULL DEFAULT '{}',\n", "")
            .replace("usage_json TEXT NOT NULL DEFAULT '{}',\n ", "")
            .replace("user_version = 5", "user_version = 2");
        c.execute_batch(&schema).unwrap();
        c.execute(
            "INSERT INTO private_state(owner_id,home_id,agent_id) VALUES('o','h','a')",
            [],
        )
        .unwrap();
        for (i, text) in [
            "我叫林青",
            "我的性别是女性",
            "我是老师",
            "我住在苏州",
            "我的性格内向",
            "我喜欢民谣",
            "我现在是工程师",
        ]
        .iter()
        .enumerate()
        {
            c.execute("INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,tier,created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence) VALUES('o','h','a',?1,?2,'profile',?3,?3,?3,'t','turn',1,?2)",rusqlite::params![i.to_string(),text,i as i64]).unwrap();
        }
    }
    let store = Store::open(&path).await.unwrap();
    let m = store
        .private(Scope {
            owner_id: "o".into(),
            home_id: "h".into(),
            agent_id: "a".into(),
            thread_id: "t".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        m.entries
            .iter()
            .filter(|e| e.tier == MemoryTier::Profile)
            .count(),
        5
    );
    // Migration enforces a bounded count but leaves semantic reclassification to Dream.
    assert_eq!(m.entries.len(), 7);
    assert!(m.entries.iter().all(|e| e.superseded_by.is_none()));
    assert_eq!(
        m.entries
            .iter()
            .filter(|e| e.tier == MemoryTier::Active)
            .count(),
        2
    );
}

#[test]
fn notes_remove_command_and_greeting_clauses_from_mixed_factual_message() {
    let turn = Turn {
        turn_id: "t".into(),
        completed_at_ms: 1,
        messages: vec![Message {
            memory_extracted: false,
            seq: 1,
            created_at_ms: 1,
            input: MessageInput {
                message_id: "m".into(),
                turn_id: "t".into(),
                ordinal: 0,
                role: Role::User,
                content: "你好，打开卧室灯，我计划周六去苏州北站，时间是11:17。".into(),
                final_message: false,
            },
        }],
    };
    let output = rules().unwrap().note_turn(&turn, "");
    assert!(!output.messages[0].input.content.contains("打开"));
    assert!(!output.messages[0].input.content.contains("你好"));
    assert!(output.messages[0].input.content.contains("周六"));
    assert!(output.messages[0].input.content.contains("11:17"));
}
