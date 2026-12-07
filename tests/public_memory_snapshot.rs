use agent_session_service::{
    contract::*,
    lifecycle::admit_extraction,
    shared::{validate_category, Operation, Policy, PublicProposal},
};
use serde_json::{json, Value};

fn snapshot(text: &str, shared: Vec<SharedCategory>) -> JobSnapshot {
    JobSnapshot {
        dream: Default::default(),
        job: Job {
            id: 1,
            message_seq: 1,
            scope: Scope {
                owner_id: "owner".into(),
                home_id: "home".into(),
                thread_id: "thread".into(),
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
                    message_id: "message".into(),
                    turn_id: "turn".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: text.into(),
                    lang: "zh-Hans".into(),
                    final_message: false,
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
fn all_six_categories_accept_single_item_objects() {
    let cases = [
        ("device_aliases", json!({"alias":"宝宝房","map":"次卧"})),
        (
            "clarification_defaults",
            json!({"command":"打开卧室灯","clarify":"一楼卧室灯"}),
        ),
        (
            "media_preferences",
            json!({"music_like":["民谣"],"music_dislike":[],"video_like":[],"video_dislike":[]}),
        ),
        ("volume_preference", json!({"defaultVolumeCap":"40"})),
        ("locale_preference", json!({"locale":"zh-Hans"})),
        ("reply_preferences", json!({"text":"以后回复简洁明了"})),
    ];
    for (category, value) in cases {
        validate_category(category, &value).unwrap();
    }
    assert!(validate_category("arbitrary", &json!({})).is_err());
}

#[test]
fn proposal_defaults_fields_and_ignores_unknown_fields() {
    let value: PublicProposal = serde_json::from_value(json!({"operation":"upsert","category":"device_aliases","value":{"alias":"宝宝房","map":"次卧"},"id":"","evidence":"宝宝房就是次卧"})).unwrap();
    assert_eq!(value.operation, Operation::Upsert);
    let value: PublicProposal = serde_json::from_value(json!({"operation":"insert","category":"device_aliases","value":{"alias":"宝宝房","map":"主卧"},"evidence":"宝宝房改为主卧","replaces":[]})).unwrap();
    assert_eq!(value.id, "");
    let defaulted: PublicProposal = serde_json::from_value(json!({})).unwrap();
    assert_eq!(defaulted.operation, Operation::Insert);
    assert_eq!(defaulted.value, serde_json::Value::Null);
}

#[test]
fn omitted_existing_items_are_untouched_and_delete_targets_one_id() {
    let policy = Policy::defaults().unwrap();
    let existing = vec![SharedCategory {
        category: "device_aliases".into(),
        value: json!([{"id":"c0","alias":"宝宝房","map":"儿童房"},{"id":"c1","alias":"工作间","map":"书房"}]),
        revision: 4,
        updated_at_ms: 1,
    }];
    let updated = admit_extraction(&snapshot("以后宝宝房更改代表为次卧", existing.clone()), json!({"shared":[{"operation":"upsert","category":"device_aliases","value":{"alias":"宝宝房","map":"次卧"},"id":"c0","evidence":"以后宝宝房更改代表为次卧"}]}), &policy).unwrap();
    assert_eq!(updated.shared.len(), 1);
    assert_eq!(updated.shared[0].id, "c0");
    let deleted = admit_extraction(&snapshot("以后宝宝房不再代表次卧", vec![SharedCategory { category: "device_aliases".into(), value: json!([{"id":"c0","alias":"宝宝房","map":"次卧"},{"id":"c1","alias":"工作间","map":"书房"}]), revision: 5, updated_at_ms: 1 }]), json!({"shared":[{"operation":"delete","category":"device_aliases","value":null,"id":"c0","evidence":"以后宝宝房不再代表次卧"}]}), &policy).unwrap();
    assert_eq!(deleted.shared[0].operation, Operation::Delete);
    assert_eq!(deleted.shared[0].value, json!({}));
}

#[test]
fn delete_empty_value_compatibility_accepts_all_documented_forms() {
    let policy = Policy::defaults().unwrap();
    for value in [json!({}), Value::Null, json!("")] {
        let result = admit_extraction(
            &snapshot(
                "以后宝宝房不再代表次卧",
                vec![SharedCategory {
                    category: "device_aliases".into(),
                    value: json!([{"id":"c0","alias":"宝宝房","map":"次卧"}]),
                    revision: 1,
                    updated_at_ms: 1,
                }],
            ),
            json!({"shared":[{"operation":"delete","category":"device_aliases","value":value,"id":"c0","evidence":"以后宝宝房不再代表次卧"}]}),
            &policy,
        );
        assert!(result.is_ok());
    }
}
