mod extraction_support;
mod profile_support;
use extraction_support::{admit_extraction, admit_extraction_with_decision};
mod support;
// Independent semantic admission and forgetting regressions.
use agent_session_service::{contract::*, shared::Policy};
use serde_json::{json, Value};

fn state(text: &str) -> JobSnapshot {
    JobSnapshot {
        dream: Default::default(),
        job: Job {
            message_seq: 1,
            id: 1,
            scope: Scope {
                owner_id: "review-owner".into(),
                home_id: "review-home".into(),
                thread_id: "review-thread".into(),
                agent_id: "uclaw".into(),
            },
            turn_id: "review-turn".into(),
            kind: "memory".into(),
            generation: 1,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "review-turn".into(),
            messages: vec![Message {
                memory_extracted: false,
                seq: 1,
                input: MessageInput {
                    message_id: "review-message".into(),
                    turn_id: "review-turn".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: text.into(),
                    final_message: false,
                },
                created_at_ms: 1,
            }],
            completed_at_ms: 2,
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: MemorySnapshot::default(),
    }
}

fn entry(id: &str, text: &str) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        tier: MemoryTier::Active,
        created_at_ms: 1,
        updated_at_ms: 1,
        last_accessed_at_ms: 1,
        source_thread_id: "review-thread".into(),
        source_turn_id: "review-turn".into(),
        user_asserted: true,
        evidence: text.into(),
        superseded_by: None,
        usage: Default::default(),
    }
}

#[test]
fn typography_only_evidence_is_restored_to_the_exact_source_span() {
    let policy = Policy::defaults().unwrap();
    let mut public = state("宝宝房就是次卧。");
    public.job.scope.agent_id = DEFAULT_PUBLIC_AGENT.into();
    let result = admit_extraction(
        &public,
        json!({"shared":[{
            "category":"device_aliases", "operation":"upsert",
            "value":[{"alias":"宝宝房","map":"次卧"}], "evidence":"宝宝房就是次卧."
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(
        result.shared[0].value,
        json!([{"alias":"宝宝房","map":"次卧"}])
    );

    let private = state("我周六去古镇，预算300元。");
    let result = admit_extraction(
        &private,
        json!({"private":[{
            "operation":"upsert", "text":"我周六去古镇,预算300元.",
            "evidence":"我周六去古镇,预算300元.", "target_ids":[]
        }]}),
        &policy,
    )
    .unwrap()
    .private
    .unwrap();
    assert_eq!(result.entries[0].evidence, "我周六去古镇，预算300元。");
    assert_eq!(result.entries[0].text, "我周六去古镇,预算300元.");

    for (source, altered) in [
        ("我不喜欢咖啡。", "我喜欢咖啡."),
        ("我周六去杭州。", "我周六去北京."),
        ("预算300元。", "预算30元."),
    ] {
        assert!(admit_extraction(
            &state(source),
            json!({"private":[{
                "operation":"upsert", "text":altered, "evidence":altered, "target_ids":[]
            }]}),
            &policy
        )
        .is_err());
    }
}

fn rejected_private(state: &JobSnapshot, proposal: Value) -> bool {
    admit_extraction(
        state,
        json!({"private": [proposal]}),
        &Policy::defaults().unwrap(),
    )
    .map(|update| {
        update
            .private
            .is_none_or(|private| private.entries.is_empty())
    })
    .unwrap_or(true)
}

fn rejected_public(state: &JobSnapshot, proposal: Value) -> bool {
    let mut public_state = state.clone();
    public_state.job.scope.agent_id = DEFAULT_PUBLIC_AGENT.into();
    let state = &public_state;
    admit_extraction(
        state,
        json!({"shared": [proposal]}),
        &Policy::defaults().unwrap(),
    )
    .map(|update| update.shared.is_empty())
    .unwrap_or(true)
}

#[test]
fn private_fabricated_location_cannot_be_user_asserted() {
    let result = admit_extraction_with_decision(
        &state("我在杭州工作"),
        json!({"private": [{"operation":"upsert","text":"用户在北京工作","evidence":"我在杭州工作","target_ids":[]}]}),
        &Policy::defaults().unwrap(),
        false,
    );
    assert!(result.is_err());
}

#[test]
fn private_credential_filter_covers_full_source_message() {
    assert!(rejected_private(
        &state("我的测试密码是 review-secret-123"),
        json!({
            "operation": "upsert", "text": "review-secret-123", "evidence": "review-secret-123", "target_ids": []
        })
    ));
}

#[test]
fn credentials_cannot_be_laundered_through_an_assistant_echo() {
    let mut current = state("请记住我的测试密码");
    current.turn.messages.push(Message {
        memory_extracted: false,
        seq: 2,
        input: MessageInput {
            message_id: "assistant-message".into(),
            turn_id: "review-turn".into(),
            ordinal: 1,
            role: Role::Assistant,
            content: "review-secret-123".into(),
            final_message: true,
        },
        created_at_ms: 2,
    });
    assert!(rejected_private(
        &current,
        json!({
            "operation": "upsert", "text": "review-secret-123", "evidence": "review-secret-123", "target_ids": []
        })
    ));
}

#[test]
fn public_evidence_cannot_trim_away_a_credential_marker() {
    assert!(rejected_public(
        &state("我的密码是 review-secret-123。宝宝房就是次卧"),
        json!({
            "category": "device_aliases", "operation": "upsert", "evidence": "宝宝房就是次卧",
            "value": [{"alias": "宝宝房", "map": "次卧"}]
        })
    ));
}

fn merged_memory() -> MemorySnapshot {
    let memory = MemorySnapshot {
        entries: vec![
            entry("plan", "用户周六去古镇"),
            entry("place", "古镇在绍兴"),
        ],
        ..Default::default()
    };
    support::compact(&memory, &["plan", "place"], "用户周六去绍兴古镇", true).unwrap()
}

#[test]
fn forgetting_source_removes_derived_active_memory() {
    let mut current = state("忘记我的古镇计划");
    current.private = merged_memory();
    let update = admit_extraction(&current, json!({"private": [{
        "operation": "delete", "text": "", "evidence": "忘记我的古镇计划", "target_ids": ["plan"]
    }]}), &Policy::defaults().unwrap()).unwrap().private.unwrap();
    assert!(!update
        .entries
        .iter()
        .any(|entry| entry.tier != MemoryTier::Outdated && entry.text.contains("周六")));
}

#[test]
fn forgetting_merged_memory_removes_its_retained_provenance() {
    let mut current = state("忘记我的古镇计划");
    current.private = merged_memory();
    let merged_id = current
        .private
        .entries
        .iter()
        .find(|entry| entry.tier == MemoryTier::Active)
        .unwrap()
        .id
        .clone();
    let update = admit_extraction(&current, json!({"private": [{
        "operation": "delete", "text": "", "evidence": "忘记我的古镇计划", "target_ids": [merged_id]
    }]}), &Policy::defaults().unwrap()).unwrap().private.unwrap();
    assert!(!update
        .entries
        .iter()
        .any(|entry| entry.text.contains("周六") || entry.evidence.contains("周六")));
}

#[test]
fn forgetting_walks_multiple_corrections_but_keeps_unrelated_facts() {
    let mut current = state("忘记我的古镇计划");
    current.private = merged_memory();
    let active = current
        .private
        .entries
        .iter_mut()
        .find(|entry| entry.tier == MemoryTier::Active)
        .unwrap();
    active.tier = MemoryTier::Outdated;
    active.superseded_by = Some("corrected-plan".into());
    current
        .private
        .entries
        .push(entry("corrected-plan", "用户周日去绍兴的古镇"));
    current
        .private
        .entries
        .push(entry("unrelated", "用户每周游泳"));
    let update = admit_extraction(&current, json!({"private": [{
        "operation": "delete", "text": "", "evidence": "忘记我的古镇计划", "target_ids": ["plan"]
    }]}), &Policy::defaults().unwrap()).unwrap().private.unwrap();
    assert_eq!(update.entries.len(), 1);
    assert_eq!(update.entries[0].id, "unrelated");
}

#[test]
fn correction_to_an_existing_fact_still_supersedes_the_old_fact() {
    let mut current = state("更正，我周日去古镇");
    current.private.entries = vec![
        entry("old-plan", "我周六去古镇"),
        entry("current-plan", "我周日去古镇"),
    ];
    let update = admit_extraction(&current, json!({"private": [{
        "operation": "upsert", "text": "我周日去古镇", "evidence": "我周日去古镇", "target_ids": ["old-plan"]
    }]}), &Policy::defaults().unwrap()).unwrap();
    let memory = update.private.as_ref().unwrap_or(&current.private);
    assert!(!memory
        .entries
        .iter()
        .any(|entry| entry.id == "old-plan" && entry.tier != MemoryTier::Outdated));
    assert_eq!(
        memory
            .entries
            .iter()
            .filter(|entry| entry.text == "我周日去古镇" && entry.tier == MemoryTier::Active)
            .count(),
        1
    );
}

#[test]
fn a_compatible_new_fact_cannot_replace_a_stable_profile() {
    let mut current = state("我长期在社区志愿教儿童绘画。");
    let mut profession = entry("profession", "我是一名英语老师。");
    profession.tier = MemoryTier::Profile;
    current.private.entries.push(profession);
    let proposal = json!({"private":[{"operation":"upsert","text":"我长期在社区志愿教儿童绘画。","evidence":"我长期在社区志愿教儿童绘画。","target_ids":["profession"]}]});
    let admitted = admit_extraction(&current, proposal.clone(), &Policy::defaults().unwrap())
        .unwrap()
        .private
        .unwrap();
    assert!(admitted.entries.iter().any(|m| m.id == "profession"
        && m.tier == MemoryTier::Profile
        && m.superseded_by.is_none()));
    let mut valid = proposal;
    valid["private"][0]["target_ids"] = json!([]);
    let update = admit_extraction(&current, valid, &Policy::defaults().unwrap())
        .unwrap()
        .private
        .unwrap();
    assert!(update.entries.iter().any(|m| m.id == "profession"
        && m.tier == MemoryTier::Profile
        && m.superseded_by.is_none()));
    assert!(update
        .entries
        .iter()
        .any(|m| m.text.contains("绘画") && m.tier == MemoryTier::Active));
}

#[test]
fn dream_cannot_retire_a_stable_profile_without_an_explicit_correction() {
    let mut profession = entry("profession", "我是一名英语老师。");
    profession.tier = MemoryTier::Profile;
    let current = MemorySnapshot {
        entries: vec![
            profession,
            entry("volunteer", "我长期在社区志愿教儿童绘画。"),
        ],
        ..Default::default()
    };
    let mut updated = current.clone();
    profile_support::run(
        &state("我长期在社区志愿教儿童绘画。"),
        &mut updated,
        json!({"promote_ids":[],"remove_ids":[],"demote_ids":[]}),
        true,
    )
    .unwrap();
    assert_eq!(
        updated
            .entries
            .iter()
            .find(|entry| entry.id == "profession")
            .unwrap()
            .tier,
        MemoryTier::Profile
    );
    assert!(support::compact(
        &current,
        &["profession", "volunteer"],
        "用户志愿教绘画",
        true
    )
    .is_err());
}

#[test]
fn extractive_private_text_cannot_crop_the_negation_of_a_fact() {
    let current = state("我从来不喝含糖咖啡");
    assert!(admit_extraction_with_decision(
        &current,
        json!({"private": [{
            "operation":"upsert","text":"用户喝含糖咖啡","evidence":"喝含糖咖啡","target_ids":[]
        }]}),
        &Policy::defaults().unwrap(),
        false
    )
    .is_err());
}

#[test]
fn a_forget_request_cannot_be_reextracted_as_a_new_fact_in_the_same_turn() {
    let mut current = state("忘记我周六去古镇的计划");
    current.private.entries = vec![entry("old-plan", "我周六去古镇")];
    let update = admit_extraction(&current, json!({"private": [
        {"operation": "delete", "text": "", "evidence": "忘记我周六去古镇的计划", "target_ids": ["old-plan"]},
        {"operation": "upsert", "text": "我周六去古镇", "evidence": "我周六去古镇", "target_ids": []}
    ]}), &Policy::defaults().unwrap()).unwrap();
    assert!(update.private.unwrap().entries.is_empty());
}

#[test]
fn an_explicit_request_not_to_forget_cannot_delete_private_memory() {
    let mut current = state("不要忘记我的古镇计划");
    current.private.entries = vec![entry("plan", "我周六去古镇")];
    let result = admit_extraction(
        &current,
        json!({"private": [{
            "operation": "delete", "text": "", "evidence": "不要忘记我的古镇计划", "target_ids": ["plan"]
        }]}),
        &Policy::defaults().unwrap(),
    );
    if let Ok(update) = result {
        let memory = update.private.as_ref().unwrap_or(&current.private);
        assert!(memory.entries.iter().any(|entry| entry.id == "plan"));
    }
}

#[test]
fn an_explicit_request_not_to_cancel_cannot_delete_public_preference() {
    let mut current = state("不要取消默认音量");
    current.shared.push(SharedCategory {
        category: "volume_preference".into(),
        value: json!({"defaultVolumeCap": "40"}),
        revision: 1,
        updated_at_ms: 1,
    });
    assert!(rejected_public(
        &current,
        json!({
            "category": "volume_preference", "operation": "delete", "evidence": "不要取消默认音量",
            "value": {"defaultVolumeCap": "40"}
        })
    ));
}

#[test]
fn public_media_polarity_must_match_explicit_statement() {
    assert!(rejected_public(
        &state("我不喜欢周杰伦的歌"),
        json!({
            "category": "media_preferences", "operation": "upsert", "evidence": "我不喜欢周杰伦的歌",
            "value": {"music_like": ["周杰伦"], "music_dislike": [], "video_like": [], "video_dislike": []}
        })
    ));
}

#[test]
fn public_locale_must_not_select_negated_language() {
    assert!(rejected_public(
        &state("以后不要用英文回复，都用中文回复"),
        json!({
            "category": "locale_preference", "operation": "upsert", "evidence": "以后不要用英文回复，都用中文回复",
            "value": {"locale": "en"}
        })
    ));
}

#[test]
fn dream_cannot_change_eleven_oclock_to_one_oclock() {
    let memory = MemorySnapshot {
        entries: vec![
            entry("time", "周六11点接小姨"),
            entry("place", "小姨到苏州北站"),
        ],
        ..Default::default()
    };
    assert!(
        support::compact(&memory, &["time", "place"], "周六1点到苏州北站接小姨", true).is_err()
    );
}

#[test]
fn forgetting_a_song_cannot_clear_default_volume() {
    let mut current = state("忘记昨天音响播放的歌曲");
    current.shared.push(SharedCategory {
        category: "volume_preference".into(),
        value: json!({"defaultVolumeCap": "40"}),
        revision: 1,
        updated_at_ms: 1,
    });
    assert!(rejected_public(
        &current,
        json!({
            "category": "volume_preference", "operation": "delete", "evidence": "忘记昨天音响播放的歌曲",
            "value": {"defaultVolumeCap": "40"}
        })
    ));
}
