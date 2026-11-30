mod profile_support;
use agent_session_service::{contract::*, store::Store};
use serde_json::json;
async fn fixture(texts: &[(&str, MemoryTier)], message: &str) -> (JobSnapshot, MemorySnapshot) {
    let store = Store::open(":memory:").await.unwrap();
    let scope = Scope {
        owner_id: "o".into(),
        home_id: "h".into(),
        agent_id: "uclaw".into(),
        thread_id: "t".into(),
    };
    store
        .append(
            scope,
            MessageInput {
                message_id: "m".into(),
                turn_id: "one".into(),
                ordinal: 0,
                role: Role::User,
                content: message.into(),
                final_message: false,
            },
        )
        .await
        .unwrap();
    let state = store.claim_job().await.unwrap().unwrap();
    let memory = MemorySnapshot {
        entries: texts
            .iter()
            .enumerate()
            .map(|(i, (text, tier))| MemoryEntry {
                id: format!("m{i}"),
                text: (*text).into(),
                tier: tier.clone(),
                created_at_ms: 1,
                updated_at_ms: 1,
                last_accessed_at_ms: 1,
                source_thread_id: "t".into(),
                source_turn_id: "one".into(),
                user_asserted: true,
                evidence: (*text).into(),
                superseded_by: None,
                usage: MemoryUsage::default(),
            })
            .collect(),
        ..Default::default()
    };
    (state, memory)
}
#[tokio::test]
async fn long_term_hobby_and_hometown_are_not_blocked_by_a_category_whitelist() {
    let (s, mut memory) = fixture(
        &[
            ("我十多年一直喜欢钓鱼", MemoryTier::Active),
            ("我在鄂西山区长大", MemoryTier::Active),
        ],
        "我十多年一直喜欢钓鱼",
    )
    .await;
    let before = memory.entries.clone();
    profile_support::run(
        &s,
        &mut memory,
        json!({"promote_ids":["c0","c1"],"remove_ids":[],"demote_ids":[]}),
        true,
    )
    .unwrap();
    assert_eq!(memory.entries.len(), 2);
    assert!(memory.entries.iter().all(|m| m.tier == MemoryTier::Profile));
    assert_eq!(memory.entries[0].usage, before[0].usage);
    assert_eq!(memory.entries[0].last_accessed_at_ms, 1);
}
#[tokio::test]
async fn uncertain_hobby_is_kept_active_and_reviewer_rejection_is_atomic() {
    for text in ["我最近喜欢吃辣", "我喜欢运动", "我这阵子正在试着健身"] {
        let (s, mut memory) = fixture(&[(text, MemoryTier::Active)], text).await;
        let before = memory.entries.clone();
        profile_support::run(
            &s,
            &mut memory,
            json!({"promote_ids":[],"remove_ids":[],"demote_ids":[]}),
            true,
        )
        .unwrap();
        assert_eq!(memory.entries, before);
        assert!(profile_support::run(
            &s,
            &mut memory,
            json!({"promote_ids":["c0"],"remove_ids":[],"demote_ids":[]}),
            false
        )
        .is_ok());
        assert_eq!(memory.entries, before);
    }
}
#[tokio::test]
async fn invented_source_forged_text_wrong_tier_and_duplicate_selection_cannot_commit() {
    let text = "我在鄂西山区长大";
    let (s, mut memory) = fixture(&[(text, MemoryTier::Active)], text).await;
    let before = memory.entries.clone();
    for proposal in [
        json!({"promote_ids":["c9"],"remove_ids":[],"demote_ids":[]}),
        json!({"promote_ids":["c0"],"remove_ids":[],"demote_ids":[],"text":"用户拥有博士学位"}),
        json!({"promote_ids":[],"remove_ids":["c0"],"demote_ids":[]}),
        json!({"promote_ids":["c0","c0"],"remove_ids":[],"demote_ids":[]}),
    ] {
        assert!(profile_support::run(&s, &mut memory, proposal, true).is_err());
        assert_eq!(memory.entries, before);
    }
}
#[tokio::test]
async fn outdated_and_unasserted_candidates_cannot_be_promoted_directly_to_profile() {
    let text = "我在鄂西山区长大";
    let (s, mut memory) = fixture(&[(text, MemoryTier::Outdated)], text).await;
    profile_support::run(
        &s,
        &mut memory,
        json!({"promote_ids":["c0"],"remove_ids":[],"demote_ids":[]}),
        true,
    )
    .unwrap();
    assert_eq!(memory.entries[0].tier, MemoryTier::Outdated);
    memory.entries[0].tier = MemoryTier::Active;
    memory.entries[0].user_asserted = false;
    profile_support::run(
        &s,
        &mut memory,
        json!({"promote_ids":["c0"],"remove_ids":[],"demote_ids":[]}),
        true,
    )
    .unwrap();
    assert_eq!(memory.entries[0].tier, MemoryTier::Active);
}
#[tokio::test]
async fn profile_removal_requires_current_user_message_and_semantic_approval() {
    let (mut s, mut memory) = fixture(
        &[("我常住苏州", MemoryTier::Profile)],
        "我已搬离苏州，现在还没定居",
    )
    .await;
    let before = memory.entries.clone();
    let proposal = json!({"promote_ids":[],"remove_ids":["p0"],"demote_ids":[]});
    assert!(profile_support::run(&s, &mut memory, proposal.clone(), false).is_ok());
    assert_eq!(memory.entries, before);
    s.turn.messages[0].input.role = Role::Assistant;
    assert!(profile_support::run(&s, &mut memory, proposal.clone(), true).is_err());
    assert_eq!(memory.entries, before);
    s.turn.messages[0].input.role = Role::User;
    profile_support::run(&s, &mut memory, proposal, true).unwrap();
    assert!(memory.entries.is_empty());
}
#[tokio::test]
async fn rejected_capacity_demotion_preserves_all_old_profiles() {
    let (s, mut memory) = fixture(&[("我常住苏州", MemoryTier::Profile)], "我喜欢旅行").await;
    let before = memory.entries.clone();
    assert!(profile_support::run(
        &s,
        &mut memory,
        json!({"promote_ids":[],"remove_ids":[],"demote_ids":["p0"]}),
        false
    )
    .is_ok());
    assert_eq!(memory.entries, before);
}
#[tokio::test]
async fn hundred_semantically_reviewed_identity_updates_leave_only_current_five_traits() {
    let (mut s, mut memory) = fixture(&[], "初始化").await;
    for generation in 0..20 {
        for field in 0..5 {
            let text = match field {
                0 => format!("我的姓名更正为测试用户{generation}"),
                1 => format!("我的常住地更正为第{generation}街区"),
                2 => format!("我的职业更正为第{generation}工作室的修复师"),
                3 => format!("我的出身地信息更正为第{generation}地区"),
                _ => format!("我的长期习惯更正为第{generation}种规律作息"),
            };
            s.turn.messages[0].input.content = text.clone();
            let field_id = format!("field-{field}");
            let old = memory
                .entries
                .iter()
                .filter(|m| m.tier == MemoryTier::Profile)
                .position(|m| m.source_turn_id == field_id);
            let remove = old.map(|i| vec![format!("p{i}")]).unwrap_or_default();
            memory.entries.push(MemoryEntry {
                id: format!("source-{generation}-{field}"),
                text: text.clone(),
                tier: MemoryTier::Active,
                created_at_ms: 1,
                updated_at_ms: 1,
                last_accessed_at_ms: 1,
                source_thread_id: "t".into(),
                source_turn_id: field_id,
                user_asserted: true,
                evidence: text,
                superseded_by: None,
                usage: MemoryUsage::default(),
            });
            profile_support::run(
                &s,
                &mut memory,
                json!({"promote_ids":["c0"],"remove_ids":remove,"demote_ids":[]}),
                true,
            )
            .unwrap();
            assert!(memory.entries.len() <= 5);
            assert!(memory.entries.iter().all(|m| m.tier == MemoryTier::Profile));
        }
    }
    assert_eq!(memory.entries.len(), 5);
    assert!(memory.entries.iter().all(|m| m.text.contains("19")));
}
#[tokio::test]
async fn partial_extraction_removes_duplicate_fact_and_preserves_temporary_remainder() {
    let text = "我在鄂西山区长大；我下周去参加培训";
    let (s, mut memory) = fixture(&[(text, MemoryTier::Active)], text).await;
    profile_support::run(
        &s,
        &mut memory,
        json!({"promote_ids":["c0"],"remove_ids":[],"demote_ids":[]}),
        true,
    )
    .unwrap();
    let active = memory
        .entries
        .iter()
        .find(|m| m.tier == MemoryTier::Active)
        .unwrap();
    assert_eq!(active.text, "我下周去参加培训");
    assert!(!active.evidence.contains("鄂西"));
    assert_eq!(
        memory
            .entries
            .iter()
            .filter(|m| m.text.contains("鄂西"))
            .count(),
        1
    );
}

#[tokio::test]
async fn independent_stability_veto_prevents_later_selection_from_promoting_uncertain_fact() {
    use agent_session_service::{error::Result, model::Model};
    use async_trait::async_trait;
    use serde_json::Value;
    struct Reject;
    #[async_trait]
    impl Model for Reject {
        async fn complete(&self, task: &str, _: Value, _: std::time::Duration) -> Result<Value> {
            assert_eq!(task, "profile_stability");
            Ok(json!({"classifications":[{"id":"c0","subject":"owner","persistence":"unknown"}]}))
        }
    }
    let (s, mut memory) = fixture(&[("我喜欢手作", MemoryTier::Active)], "我喜欢手作").await;
    let before = memory.entries.clone();
    agent_session_service::memory_stages::profile::maintain(
        &Reject,
        &s,
        &mut memory,
        tokio::time::Instant::now() + std::time::Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert_eq!(memory.entries, before);
}
