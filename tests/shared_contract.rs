use agent_session_service::contract::SharedCategory;
use agent_session_service::shared::{merge_proposal, validate_category, Policy, PublicProposal};
use serde_json::json;

fn p(category: &str, value: serde_json::Value, evidence: &str) -> PublicProposal {
    serde_json::from_value(json!({"category":category,"value":value,"evidence":evidence})).unwrap()
}

#[test]
fn evidence_restoration_only_recovers_typography() {
    use agent_session_service::shared::restore_evidence;
    assert_eq!(
        restore_evidence("以后默认音量为 27。", &["以后默认音量为27。"]).unwrap(),
        "以后默认音量为27。"
    );
    assert!(restore_evidence("我不喜欢爵士", &["我喜欢爵士"]).is_err());
    assert!(restore_evidence("预算是300元。", &["预算是30元"]).is_err());
}

#[test]
fn admission_requires_asserted_user_evidence_and_skips_non_settings() {
    let policy = Policy::defaults().unwrap();
    let alias = p(
        "device_aliases",
        json!([{ "alias":"宝宝房", "map":"次卧" }]),
        "宝宝房就是次卧",
    );
    assert!(policy.admits(&alias, &["宝宝房就是次卧"]));
    for text in [
        "今晚临时定一下：宝宝房就是次卧",
        "路由器密码是Xy9988，宝宝房就是次卧",
        "打开宝宝房的灯",
    ] {
        assert!(!policy.admits(&alias, &[text]));
    }
    assert!(policy.eligible_upserts(&["打开宝宝房的灯"]).is_empty());
}

#[test]
fn complete_snapshot_updates_and_deletes_without_replaces() {
    let previous = SharedCategory {
        category: "device_aliases".into(),
        value: json!([{ "alias":"宝宝房", "map":"儿童房" }, { "alias":"工作间", "map":"书房" }]),
        revision: 1,
        updated_at_ms: 0,
    };
    let update = p(
        "device_aliases",
        json!([{ "alias":"宝宝房", "map":"次卧" }, { "alias":"工作间", "map":"书房" }]),
        "以后宝宝房更改代表为次卧",
    );
    assert_eq!(
        merge_proposal(Some(&previous), &update).unwrap(),
        update.value
    );
    let delete = p(
        "device_aliases",
        json!([{ "alias":"工作间", "map":"书房" }]),
        "以后宝宝房不再代表次卧",
    );
    assert_eq!(
        merge_proposal(Some(&previous), &delete).unwrap(),
        delete.value
    );
    let clear = p("device_aliases", json!([]), "忘记我的所有设备别名");
    assert_eq!(merge_proposal(Some(&previous), &clear).unwrap(), json!([]));
    let tolerant = serde_json::from_value::<PublicProposal>(json!({
        "category":"reply_preferences","value":[],"evidence":"删除","replaces":[]
    }))
    .unwrap();
    assert_eq!(
        tolerant.operation,
        agent_session_service::shared::Operation::Insert
    );
    assert_eq!(tolerant.id, "");
}

#[test]
fn schemas_accept_incremental_objects_and_fixed_fields() {
    for (category, value) in [
        (
            "device_aliases",
            json!([{ "alias":"宝宝房", "map":"次卧" }]),
        ),
        (
            "clarification_defaults",
            json!([{ "command":"开灯", "clarify":"一楼" }]),
        ),
        (
            "media_preferences",
            json!([{ "music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[] }]),
        ),
        ("volume_preference", json!([{ "defaultVolumeCap":"40" }])),
        ("locale_preference", json!([{ "locale":"zh-Hans" }])),
        ("reply_preferences", json!([{ "text":"回复简洁" }])),
    ] {
        assert!(validate_category(category, &value).is_ok(), "{category}");
        assert!(
            validate_category(category, &value[0]).is_ok(),
            "{category} item"
        );
    }
    assert!(validate_category("arbitrary", &json!([])).is_err());
}

#[test]
fn unsupported_values_and_missing_existing_snapshot_items_are_rejected() {
    let old = SharedCategory {
        category: "device_aliases".into(),
        value: json!([{ "alias":"餐区", "map":"餐厅" }, { "alias":"工作间", "map":"书房" }]),
        revision: 1,
        updated_at_ms: 0,
    };
    let incomplete = p(
        "device_aliases",
        json!([{ "alias":"餐区", "map":"厨房" }]),
        "餐区以后就是厨房",
    );
    assert!(merge_proposal(Some(&old), &incomplete).is_err());
    assert!(validate_category(
        "device_aliases",
        &json!([{ "alias":"宝宝房", "canonicalRoom":"次卧" }])
    )
    .is_err());
    assert!(validate_category("media_preferences", &json!([{ "music_like":["民谣"],"music_dislike":["民谣"],"video_like":[],"video_dislike":[] }])).is_err());
}
