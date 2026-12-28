use agent_session_service::{contract::*, private_policy::rules};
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
            },
        }],
    };
    let output = rules().unwrap().note_turn(&turn, "");
    assert!(!output.messages[0].input.content.contains("打开"));
    assert!(!output.messages[0].input.content.contains("你好"));
    assert!(output.messages[0].input.content.contains("周六"));
    assert!(output.messages[0].input.content.contains("11:17"));
}
