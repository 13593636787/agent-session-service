use agent_session_service::contract::SharedCategory;
use agent_session_service::shared::{merge_proposal, validate_category, Policy, PublicProposal};
use serde_json::json;

#[test]
fn evidence_restores_one_added_full_stop_only_for_the_complete_message() {
    use agent_session_service::shared::restore_evidence;
    for source in ["我准备学习园艺", "I plan to study ceramics", "预算是300元"] {
        for suffix in ["。", "."] {
            assert_eq!(
                restore_evidence(&format!("{source}{suffix}"), &[source]).unwrap(),
                source
            );
        }
    }
    for (candidate, source) in [
        ("我准备学习园艺。", "我准备学习园艺吗"),
        ("我准备学习园艺。", "我准备学习园艺？"),
        ("我准备学习园艺。", "假如我准备学习园艺"),
        ("预算是300元。", "预算是30元"),
        ("预算是300元。", "预算是300元，但尚未批准"),
        ("我准备学习园艺...", "我准备学习园艺"),
        ("。", ""),
    ] {
        assert!(
            restore_evidence(candidate, &[source]).is_err(),
            "{candidate} / {source}"
        );
    }
}

#[test]
fn evidence_recovers_only_cross_script_typography_from_exact_source() {
    use agent_session_service::shared::restore_evidence;
    for (candidate, source) in [
        ("以后默认音量为 27。", "以后默认音量为27。"),
        ("项目 Atlas预算为 630 元", "项目Atlas预算为630元"),
        ("项目Atlas预算为630元", "项目 Atlas 预算为 630 元"),
    ] {
        assert_eq!(restore_evidence(candidate, &[source]).unwrap(), source);
    }
    for (candidate, source) in [
        ("音量为40", "音量为4 0"),
        ("I dislike rock", "I dis like rock"),
        ("项目A预算630元", "项目A\n预算630元"),
        ("我喜欢爵士", "我不喜欢爵士"),
    ] {
        assert!(restore_evidence(candidate, &[source]).is_err());
    }
}

#[test]
fn public_category_hints_reuse_admission_without_promoting_activity_notes() {
    let policy = Policy::defaults().unwrap();
    assert_eq!(
        policy.eligible_upserts(&["游戏角就是阁楼。"]),
        vec!["device_aliases"]
    );
    assert!(policy
        .eligible_upserts(&[
            "我组织社区的植物观察活动，每两周整理标本，资料统一存档。连同记录一起讨论。"
        ])
        .is_empty());
    assert_eq!(
        policy.eligible_upserts(&["以后回答我的问题请简洁一些。"]),
        vec!["reply_preferences"]
    );
    assert!(policy
        .eligible_upserts(&["假如游戏角就是阁楼呢？"])
        .is_empty());
}

#[test]
fn public_eligibility_requires_current_asserted_user_evidence() {
    let policy = Policy::defaults().unwrap();
    let p:PublicProposal=serde_json::from_value(json!({"category":"device_aliases","operation":"upsert","value":[{"alias":"宝宝房","map":"次卧"}],"evidence":"宝宝房就是次卧"})).unwrap();
    assert!(policy.admits(&p, &["宝宝房就是次卧"]));
    for message in [
        "如果宝宝房就是次卧怎么办？",
        "他说宝宝房就是次卧",
        "例如宝宝房就是次卧",
        "打开宝宝房",
    ] {
        assert!(!policy.admits(&p, &[message]), "{message}");
    }
    assert!(!policy.admits(&p, &[]));
}
#[test]
fn english_alias_and_media_conflicts_use_the_same_casefold_as_uniqueness() {
    let old = SharedCategory {
        category: "device_aliases".into(),
        value: json!([{"alias":"Baby Room","map":"Bedroom"}]),
        revision: 1,
        updated_at_ms: 0,
    };
    let p:PublicProposal=serde_json::from_value(json!({"category":"device_aliases","operation":"upsert","value":[{"alias":"baby room","map":"Nursery"}],"evidence":"baby room means Nursery"})).unwrap();
    assert_eq!(
        merge_proposal(Some(&old), &p).unwrap(),
        json!([{"alias":"baby room","map":"Nursery"}])
    );
    let old = SharedCategory {
        category: "media_preferences".into(),
        value: json!({"music_like":["Jazz"],"music_dislike":[],"video_like":[],"video_dislike":[]}),
        revision: 1,
        updated_at_ms: 0,
    };
    let p:PublicProposal=serde_json::from_value(json!({"category":"media_preferences","operation":"upsert","value":{"music_like":[],"music_dislike":["jazz"],"video_like":[],"video_dislike":[]},"evidence":"I dislike jazz music"})).unwrap();
    assert_eq!(
        merge_proposal(Some(&old), &p).unwrap()["music_like"],
        json!([])
    );
}
#[test]
fn unrelated_future_numbers_cannot_become_volume_or_language_preferences() {
    let policy = Policy::defaults().unwrap();
    for (category, value, statement) in [
        (
            "volume_preference",
            json!({"defaultVolumeCap":"40"}),
            "以后默认跑步40分钟",
        ),
        (
            "locale_preference",
            json!({"locale":"de"}),
            "以后默认用中文回复",
        ),
        (
            "locale_preference",
            json!({"locale":"en"}),
            "以后默认音量40",
        ),
    ] {
        let p: PublicProposal = serde_json::from_value(
            json!({"category":category,"operation":"upsert","value":value,"evidence":statement}),
        )
        .unwrap();
        assert!(!policy.admits(&p, &[statement]));
    }
}
#[test]
fn category_schema_rejects_free_fields_types_and_conflicting_preferences() {
    for (category, value) in [
        (
            "device_aliases",
            json!([{"alias":"宝宝房","canonicalRoom":"次卧"}]),
        ),
        ("volume_preference", json!({"defaultVolumeCap":40})),
        ("volume_preference", json!({"defaultVolumeCap":"101"})),
        ("locale_preference", json!({"locale":"zh-CN"})),
        (
            "media_preferences",
            json!({"music_like":["民谣"],"music_dislike":["民谣"],"video_like":[],"video_dislike":[]}),
        ),
        ("arbitrary", json!({})),
    ] {
        assert!(validate_category(category, &value).is_err());
    }
}
#[test]
fn updating_one_alias_preserves_unrelated_aliases_and_checks_values() {
    let old = SharedCategory {
        category: "device_aliases".into(),
        value: json!([{"alias":"宝宝房","map":"次卧"},{"alias":"工作间","map":"书房"}]),
        revision: 1,
        updated_at_ms: 0,
    };
    let p:PublicProposal=serde_json::from_value(json!({"category":"device_aliases","operation":"upsert","value":[{"alias":"宝宝房","map":"儿童房"}],"evidence":"宝宝房以后就是儿童房"})).unwrap();
    let v = merge_proposal(Some(&old), &p).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 2);
    assert!(v
        .as_array()
        .unwrap()
        .contains(&json!({"alias":"工作间","map":"书房"})));
    let mut forged = p;
    forged.value = json!([{"alias":"宝宝房","map":"不存在的房间"}]);
    assert!(merge_proposal(Some(&old), &forged).is_err());
}
#[test]
fn media_correction_moves_item_between_opposite_lists_only() {
    let old = SharedCategory {
        category: "media_preferences".into(),
        value: json!({"music_like":["周杰伦","民谣"],"music_dislike":[],"video_like":["武打片"],"video_dislike":[]}),
        revision: 1,
        updated_at_ms: 0,
    };
    let p:PublicProposal=serde_json::from_value(json!({"category":"media_preferences","operation":"upsert","value":{"music_like":[],"music_dislike":["周杰伦"],"video_like":[],"video_dislike":[]},"evidence":"我不喜欢周杰伦的歌"})).unwrap();
    let value = merge_proposal(Some(&old), &p).unwrap();
    assert_eq!(value["music_like"], json!(["民谣"]));
    assert_eq!(value["music_dislike"], json!(["周杰伦"]));
    assert_eq!(value["video_like"], json!(["武打片"]));
}

#[test]
fn forbidding_assumptions_is_not_itself_a_hypothetical_assertion() {
    let p = Policy::defaults().unwrap();
    for text in [
        "我的休息时间不固定，不要替我假设时间。",
        "不要擅自假设我的饮食偏好",
        "Do not pretend my schedule is fixed.",
    ] {
        assert!(p.private_evidence(text, &[text]), "{text}");
    }
    for text in [
        "假设我住在北京",
        "不要替我假设时间。如果我住在北京呢",
        "Pretend I live in Berlin.",
    ] {
        assert!(!p.private_evidence(text, &[text]), "{text}");
    }
}

#[test]
fn singleton_list_representation_is_normalized_without_relaxing_item_fields() {
    let policy = Policy::defaults().unwrap();
    let mut proposal:PublicProposal=serde_json::from_value(json!({"category":"clarification_defaults","operation":"upsert","value":{"command":"开灯","clarify":"二楼"},"evidence":"以后开灯默认二楼"})).unwrap();
    policy.canonicalize_proposal(&mut proposal).unwrap();
    assert_eq!(proposal.value, json!([{"command":"开灯","clarify":"二楼"}]));
    proposal.value = json!({"command":"开灯","clarify":"二楼","permission":true});
    assert!(policy.canonicalize_proposal(&mut proposal).is_err());
}
