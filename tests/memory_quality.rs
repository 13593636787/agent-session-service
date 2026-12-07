use agent_session_service::{contract::*, private_policy::rules, store::Store};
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
                lang: "zh-Hans".into(),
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
                lang: "zh-Hans".into(),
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
        13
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
                lang: "zh-Hans".into(),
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
