use agent_session_service::{
    contract::*,
    dates::{extract_event_time_metadata, extract_query_date_tokens, synthesize_date_tokens},
    lifecycle::admit_extraction,
    retrieval::{rank_fallback_with_context_trace_for_lang, sanitize_triggers},
    shared::Policy,
};
use serde_json::json;

fn make_scope(id: &str) -> Scope {
    Scope {
        owner_id: format!("usr:{id}"),
        home_id: "home-v5".into(),
        thread_id: format!("thr-{id}"),
        agent_id: "private-agent".into(),
    }
}

fn make_entry(id: &str, text: &str, triggers: &[&str]) -> MemoryEntry {
    let (ev_s, ev_e, ev_k) = extract_event_time_metadata(text);
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        kind: MemoryKind::Memory,
        created_at_ms: 1_700_000_000_000,
        create_time: "2026/05/25".into(),
        updated_at_ms: 1_700_000_000_000,
        last_accessed_at_ms: 1_700_000_000_000,
        source_thread_id: "thr".into(),
        source_turn_id: "t1".into(),
        user_asserted: true,
        evidence: text.into(),
        recall_triggers: triggers.iter().map(|s| (*s).to_owned()).collect(),
        row_revision: 1,
        event_start_ymd: ev_s,
        event_end_ymd: ev_e,
        temporal_kind: ev_k,
        ..Default::default()
    }
}

fn make_snapshot(user_text: &str, existing: Vec<MemoryEntry>) -> JobSnapshot {
    let scope = make_scope("snap");
    JobSnapshot {
        turn_memory_done_seq: 0,
        job: Job {
            id: 1,
            scope: scope.clone(),
            turn_id: "t1".into(),
            message_seq: 1,
            kind: "memory".into(),
            generation: 1,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "t1".into(),
            messages: vec![Message {
                seq: 1,
                memory_extracted: false,
                input: MessageInput {
                    message_id: "m1".into(),
                    turn_id: "t1".into(),
                    role: Role::User,
                    content: user_text.into(),
                    lang: "en".into(),
                },
                created_at_ms: 1_700_000_000_000,
            }],
            completed_at_ms: 1_700_000_000_000,
        },
        recent_turns: vec![],
        shared: vec![],
        private: MemorySnapshot {
            revision: 1,
            changes_since_review: 0,
            total_entries: existing.len(),
            partial: false,
            entries: existing,
        },
        summary: Summary::default(),
        dream: Default::default(),
    }
}

#[test]
fn steer_clear_of_that_idiom_is_not_dropped_as_forget() {
    let policy = Policy::defaults().unwrap();
    let msg = "I had a bad experience with rattan patio furniture, so I'd rather steer clear of that.";
    let snap = make_snapshot(msg, vec![]);
    let out = json!({
        "private": [{
            "evidence": msg,
            "operation": "insert",
            "target_ids": [],
            "text": "User prefers to avoid rattan patio furniture",
            "recall_triggers": ["wicker", "outdoor", "seating", "chair", "deck", "porch"]
        }]
    });
    let upd = admit_extraction(&snap, out, &policy).unwrap();
    let entries = &upd.private.expect("should admit non-forget idiom").entries;
    assert_eq!(entries.len(), 1);
    assert!(entries[0].text.contains("rattan"));
}

#[test]
fn episodic_update_trusts_model_operation_without_harness_override() {
    let policy = Policy::defaults().unwrap();
    let old = make_entry("m-old", "Caroline went to a support group on 2023-05-07", &["community"]);
    let msg = "Caroline: Yesterday we had an amazing potluck picnic at the park!";
    let snap = make_snapshot(msg, vec![old.clone()]);
    let out = json!({
        "private": [{
            "evidence": msg,
            "operation": "update",
            "target_ids": ["m-old"],
            "text": "Caroline attended a potluck picnic at the park on 2023-07-18",
            "recall_triggers": ["outing", "food", "gathering"]
        }]
    });
    let upd = admit_extraction(&snap, out, &policy).unwrap();
    let entries = &upd.private.expect("private update").entries;
    assert_eq!(entries.len(), 1, "must trust model update directly without harness conversion");
    assert_eq!(entries[0].id, "m-old");
    assert!(entries[0].text.contains("2023-07-18"));
}

#[test]
fn date_tokens_never_emit_bare_day_numbers_and_match_multilingual_months() {
    let toks = synthesize_date_tokens("2023-05-07", "2023-05-07");
    assert!(toks.contains(&"may".to_owned()));
    assert!(toks.contains(&"may7".to_owned()));
    assert!(toks.contains(&"5月".to_owned()));
    assert!(toks.contains(&"20230507".to_owned()));
    assert!(!toks.contains(&"7".to_owned()), "bare day integer must never be emitted");
    let q_toks = extract_query_date_tokens("What happened on May 7, 2023?");
    assert!(q_toks.contains(&"may7".to_owned()));
    assert!(q_toks.contains(&"20230507".to_owned()));
}

#[test]
fn bm25f_trigger_only_high_df_damping_guard() {
    let now = 1_700_000_000_000;
    let e1 = make_entry("m1", "User avoids rattan furniture on the balcony", &["wicker", "sunroom", "lounge", "chair"]);
    let mut entries = vec![e1];
    for i in 0..14 {
        let trigs: &[&str] = if i < 12 { &["chair"] } else { &[] };
        entries.push(make_entry(&format!("f{i}"), &format!("User enjoys hobby number {i} on weekends"), trigs));
    }
    let (ranked, _) = rank_fallback_with_context_trace_for_lang("sunroom lounge", None, &entries, now, 5, Some(agent_session_service::lang::Lang::En));
    assert!(ranked.iter().any(|e| e.id == "m1"));
    let (single_broad, _) = rank_fallback_with_context_trace_for_lang("chair", None, &entries, now, 5, Some(agent_session_service::lang::Lang::En));
    assert!(single_broad.is_empty());
}

#[test]
fn sanitize_triggers_word_boundary_preserves_art_in_apartment() {
    let cleaned = sanitize_triggers(
        "User decorated the apartment wall with framed prints",
        &["art".into(), "preference".into(), "gallery".into()],
    );
    assert!(cleaned.iter().any(|t| t == "art"), "word-boundary check must keep 'art'");
    assert!(!cleaned.iter().any(|t| t == "preference"), "meta-label stoplist must drop 'preference'");
}




#[test]
fn v6_single_pass_defaults_and_multi_slot_recall_parity() {
    assert_eq!(agent_session_service::contract::RECALL_TRIGGER_ITEMS, 10);
    assert_eq!(agent_session_service::contract::MEMORY_TEXT_SOFT_BYTES, 320);

    let now = now_ms();
    let mut entries = vec![
        make_entry("y1", "User finds vinyasa flow yoga classes helpful for strength", &["fitness"]),
        make_entry("y2", "User enjoys challenging vinyasa yoga classes every week", &["workout"]),
        make_entry("y3", "User practices morning yoga classes with friend Sarah", &["routine"]),
        make_entry("y4", "User likes evening stretch yoga classes after work", &["wellness"]),
        make_entry("studio", "User attends Serenity Yoga studio downtown on Saturdays", &["brunch"]),
    ];
    for i in 0..20 {
        entries.push(make_entry(&format!("noise_{i}"), &format!("User organized book shelf {i} in study room"), &[]));
    }
    let (narrow, _) = rank_fallback_with_context_trace_for_lang(
        "Where do I take yoga classes?",
        None,
        &entries,
        now,
        3,
        Some(agent_session_service::lang::Lang::En),
    );
    assert_eq!(narrow.len(), 3, "effective_limit <= 5 stays unchanged");

    let (wide, _) = rank_fallback_with_context_trace_for_lang(
        "Where do I take yoga classes?",
        None,
        &entries,
        now,
        10,
        Some(agent_session_service::lang::Lang::En),
    );
    assert!(
        wide.iter().any(|e| e.id == "studio"),
        "P0-1 multi-slot relaxation (effective_limit >= 6) must admit Serenity Yoga studio alongside 2-term hits"
    );
}

#[test]
fn v6_proper_nickname_synonym_expansion_and_german_noun_guard() {
    let now = now_ms();
    let mut en_entries = vec![
        make_entry("m_paint", "Yesterday Melanie painted a watercolor sunset with a palm tree", &["canvas"]),
        make_entry("m_pottery", "Last month Melanie signed up for a community ceramics workshop", &["clay"]),
    ];
    for i in 0..10 {
        en_entries.push(make_entry(&format!("en_f{i}"), &format!("Caroline read history book volume {i}"), &[]));
    }
    let (nick_hits, _) = rank_fallback_with_context_trace_for_lang(
        "What sunset artwork did Mel paint?",
        None,
        &en_entries,
        now,
        8,
        Some(agent_session_service::lang::Lang::En),
    );
    assert!(
        nick_hits.iter().any(|e| e.id == "m_paint"),
        "Mel must expand to mid-sentence proper name Melanie"
    );
    let (poss_hits, _) = rank_fallback_with_context_trace_for_lang(
        "Mel's ceramics workshop",
        None,
        &en_entries,
        now,
        8,
        Some(agent_session_service::lang::Lang::En),
    );
    assert!(
        poss_hits.iter().any(|e| e.id == "m_pottery"),
        "Possessive Mel's at idx 0 must also expand to Melanie"
    );

    let de_entries = vec![
        make_entry("de_num", "Die Bibliothek besitzt hundert seltene Handschriften im Archiv", &[]),
        make_entry("de_other", "Thomas kauft frisches Brot beim Baecker am Marktplatz", &[]),
    ];
    let (de_hits, _) = rank_fallback_with_context_trace_for_lang(
        "Hund im Garten",
        None,
        &de_entries,
        now,
        6,
        Some(agent_session_service::lang::Lang::De),
    );
    assert!(
        !de_hits.iter().any(|e| e.id == "de_num"),
        "German common noun Hund must NEVER expand to hundert"
    );
}


#[test]
fn v6_standing_preference_supplements_advice_without_polluting_factual_queries() {
    let now = now_ms();
    let mut dated = make_entry("m_dated", "As of 2025-05-10, user is looking for a new playbook app for football", &["coaching"]);
    dated.event_start_ymd = "2025-05-10".into();
    let entries = vec![
        dated,
        make_entry("m_pref", "User prefers buying technology products from smaller, independent brands rather than large corporations", &["boutique", "indie"]),
        make_entry("m_asst", "Assistant recommended Lucidchart and Draw.io for diagrams", &["flowchart"]),
    ];

    let (advice_hits, _) = rank_fallback_with_context_trace_for_lang(
        "I am looking for a new wireless speaker system for my home. What options can you recommend for me?",
        None,
        &entries,
        now,
        6,
        Some(agent_session_service::lang::Lang::En),
    );
    assert!(advice_hits.iter().any(|m| m.id == "m_pref"), "Open recommendation query must recall standing preference");
    assert!(!advice_hits.iter().any(|m| m.id == "m_asst"), "Assistant deliverable must not be supplemented as user preference");

    let (factual_miss, _) = rank_fallback_with_context_trace_for_lang(
        "What is my blood type and my dentist phone number?",
        None,
        &entries,
        now,
        6,
        Some(agent_session_service::lang::Lang::En),
    );
    assert!(factual_miss.is_empty(), "Factual/negative query must return 0 memories");

    let (past_rec_lookup, _) = rank_fallback_with_context_trace_for_lang(
        "What was the name of that hostel you recommended last time?",
        None,
        &entries,
        now,
        6,
        Some(agent_session_service::lang::Lang::En),
    );
    assert!(!past_rec_lookup.iter().any(|m| m.id == "m_pref"), "Past recommendation factual lookup must not trigger open advice supplement");
}
