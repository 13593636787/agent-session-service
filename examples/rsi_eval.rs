use agent_session_service::{
    contract::{MemoryEntry, MemoryKind, MemoryUsage, Message, MessageInput, Role, Turn},
    lang::Lang,
    private_policy::PrivatePolicy,
    retrieval,
    rsi::{self, HarnessProfile, RsiConfig},
    shared::Policy,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    io::{self, Read},
};

#[derive(Deserialize)]
struct PrefilterCase {
    id: String,
    text: String,
    expect_pass: bool,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    category: Option<String>,
}

#[derive(Deserialize)]
struct MemoryItemSpec {
    id: String,
    text: String,
    #[serde(default)]
    recall_triggers: Vec<String>,
    #[serde(default)]
    hit_count: u64,
    #[serde(default)]
    created_at_ms: i64,
}

#[derive(Deserialize)]
struct MemoryRecallCase {
    id: String,
    #[serde(default)]
    lang: Option<String>,
    query: String,
    #[serde(default)]
    context_query: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
    entries: Vec<MemoryItemSpec>,
    #[serde(default)]
    expect_ids: Vec<String>,
    #[serde(default)]
    forbid_ids: Vec<String>,
    #[serde(default)]
    expect_branches: Vec<String>,
}

#[derive(Deserialize)]
struct TurnMessageSpec {
    role: String,
    content: String,
    #[serde(default)]
    seq: i64,
}

#[derive(Deserialize)]
struct TurnSpec {
    turn_id: String,
    #[serde(default)]
    completed_at_ms: i64,
    messages: Vec<TurnMessageSpec>,
}

#[derive(Deserialize)]
struct ContextRecallCase {
    id: String,
    #[serde(default)]
    lang: Option<String>,
    raw_query: String,
    #[serde(default)]
    stripped_query: Option<String>,
    #[serde(default)]
    context_query: Option<String>,
    #[serde(default)]
    antecedent_turn_ids: Vec<String>,
    #[serde(default = "default_thread_turns")]
    thread_turn_count: usize,
    #[serde(default = "default_limit")]
    max_turns: usize,
    cur_turns: Vec<TurnSpec>,
    #[serde(default)]
    ctx_turns: Vec<TurnSpec>,
    #[serde(default)]
    expect_turn_ids: Vec<String>,
    #[serde(default)]
    forbid_turn_ids: Vec<String>,
    #[serde(default)]
    expect_branches: Vec<String>,
}

#[derive(Deserialize)]
struct EvalRequest {
    #[serde(default)]
    profile: Option<HarnessProfile>,
    #[serde(default)]
    batch_profiles: Vec<HarnessProfile>,
    #[serde(default)]
    enable_rsi: bool,
    #[serde(default)]
    now_ms: Option<i64>,
    #[serde(default)]
    public_prefilter_cases: Vec<PrefilterCase>,
    #[serde(default)]
    private_prefilter_cases: Vec<PrefilterCase>,
    #[serde(default)]
    recall_skip_cases: Vec<PrefilterCase>,
    #[serde(default)]
    context_skip_cases: Vec<PrefilterCase>,
    #[serde(default)]
    memory_recall_cases: Vec<MemoryRecallCase>,
    #[serde(default)]
    context_recall_cases: Vec<ContextRecallCase>,
    #[serde(default)]
    include_details: bool,
}

fn default_limit() -> usize {
    3
}

fn default_thread_turns() -> usize {
    24
}

fn build_memory_entry(spec: &MemoryItemSpec, now: i64) -> MemoryEntry {
    let created = if spec.created_at_ms > 0 {
        spec.created_at_ms
    } else {
        now - 86_400_000
    };
    MemoryEntry {
        id: spec.id.clone(),
        text: spec.text.clone(),
        kind: MemoryKind::Memory,
        recall_triggers: spec.recall_triggers.clone(),
        validity_date: String::new(),
        create_time: "2026-12-01 10:00:00".to_owned(),
        created_at_ms: created,
        updated_at_ms: created,
        last_accessed_at_ms: created,
        source_thread_id: "t_eval".to_owned(),
        source_turn_id: "turn_eval".to_owned(),
        user_asserted: true,
        evidence: spec.text.clone(),
        usage: MemoryUsage {
            access_count: spec.hit_count.max(1),
            recall_count: spec.hit_count,
            last_recalled_at_ms: (spec.hit_count > 0).then_some(now - 3_600_000),
            last_confirmed_at_ms: None,
            last_reviewed_at_ms: None,
            retention_protected: false,
        },
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
    }
}

fn build_turn(spec: &TurnSpec, now: i64) -> Turn {
    let completed = if spec.completed_at_ms > 0 {
        spec.completed_at_ms
    } else {
        now - 86_400_000
    };
    let messages = spec
        .messages
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let role = match m.role.as_str() {
                "assistant" => Role::Assistant,
                "tool" => Role::Tool,
                _ => Role::User,
            };
            Message {
                seq: if m.seq > 0 { m.seq } else { (i + 1) as i64 },
                memory_extracted: false,
                created_at_ms: completed,
                input: MessageInput {
                    message_id: format!("{}_{}", spec.turn_id, i),
                    turn_id: spec.turn_id.clone(),
                    ordinal: i as u32,
                    role,
                    content: m.content.clone(),
                    lang: String::new(),
                },
            }
        })
        .collect();
    Turn {
        turn_id: spec.turn_id.clone(),
        messages,
        completed_at_ms: completed,
    }
}

fn eval_prefilter_suite(
    cases: &[PrefilterCase],
    include_details: bool,
    predicate: impl Fn(&str) -> bool,
) -> Value {
    let mut tp = 0usize;
    let mut tn = 0usize;
    let mut fp = 0usize;
    let mut fn_cnt = 0usize;
    let mut details = Vec::new();
    for c in cases {
        let passed_filter = predicate(&c.text);
        let ok = passed_filter == c.expect_pass;
        match (c.expect_pass, passed_filter) {
            (true, true) => tp += 1,
            (true, false) => fn_cnt += 1,
            (false, false) => tn += 1,
            (false, true) => fp += 1,
        }
        if include_details || !ok {
            details.push(json!({
                "id": c.id,
                "lang": c.lang,
                "category": c.category,
                "text": c.text,
                "expect_pass": c.expect_pass,
                "actual_pass": passed_filter,
                "ok": ok,
            }));
        }
    }
    let total = cases.len();
    let accuracy = if total > 0 {
        (tp + tn) as f64 / total as f64
    } else {
        1.0
    };
    let interception_rate = if tn + fp > 0 {
        tn as f64 / (tn + fp) as f64
    } else {
        1.0
    };
    let false_interception_rate = if tp + fn_cnt > 0 {
        fn_cnt as f64 / (tp + fn_cnt) as f64
    } else {
        0.0
    };
    json!({
        "total": total,
        "tp": tp,
        "tn": tn,
        "fp": fp,
        "fn": fn_cnt,
        "accuracy": (accuracy * 10000.0).round() / 10000.0,
        "interception_rate": (interception_rate * 10000.0).round() / 10000.0,
        "false_interception_rate": (false_interception_rate * 10000.0).round() / 10000.0,
        "details": details,
    })
}

fn eval_memory_recall_suite(
    cases: &[MemoryRecallCase],
    now: i64,
    include_details: bool,
) -> Value {
    let mut strict_pass = 0usize;
    let mut branch_ok_cnt = 0usize;
    let mut no_dist_cnt = 0usize;
    let mut mrr_sum = 0.0f64;
    let mut details = Vec::new();
    for c in cases {
        let lang = c.lang.as_deref().and_then(Lang::parse);
        let entries: Vec<MemoryEntry> = c
            .entries
            .iter()
            .map(|e| build_memory_entry(e, now))
            .collect();
        let (selected, trace) = retrieval::rank_fallback_with_context_trace_for_lang(
            &c.query,
            c.context_query.as_deref(),
            &entries,
            now,
            c.limit,
            lang,
        );
        let actual_ids: Vec<String> = selected.iter().map(|m| m.id.clone()).collect();
        let all_expected_hit = c.expect_ids.iter().all(|id| actual_ids.contains(id));
        let empty_expected_ok = if c.expect_ids.is_empty() {
            actual_ids.is_empty()
        } else {
            all_expected_hit
        };
        let no_distractor = !c.forbid_ids.iter().any(|id| actual_ids.contains(id));
        let branch_ok = c.expect_branches.is_empty()
            || c.expect_branches.iter().any(|b| b == trace.branch);
        let ok = empty_expected_ok && no_distractor && branch_ok;
        if ok {
            strict_pass += 1;
        }
        if branch_ok {
            branch_ok_cnt += 1;
        }
        if no_distractor {
            no_dist_cnt += 1;
        }
        let rr = if c.expect_ids.is_empty() {
            if actual_ids.is_empty() { 1.0 } else { 0.0 }
        } else {
            actual_ids
                .iter()
                .position(|id| c.expect_ids.contains(id))
                .map_or(0.0, |idx| 1.0 / (idx as f64 + 1.0))
        };
        mrr_sum += rr;
        if include_details || !ok {
            details.push(json!({
                "id": c.id,
                "lang": c.lang,
                "query": c.query,
                "context_query": c.context_query,
                "ok": ok,
                "branch_ok": branch_ok,
                "no_distractor": no_distractor,
                "actual_branch": trace.branch,
                "expect_branches": c.expect_branches,
                "actual_ids": actual_ids,
                "expect_ids": c.expect_ids,
                "forbid_ids": c.forbid_ids,
                "max_cur_norm": (trace.max_cur_norm * 10000.0).round() / 10000.0,
                "max_ctx_norm": (trace.max_ctx_norm * 10000.0).round() / 10000.0,
                "cur_clean_query": trace.cur_filler_clean.cleaned_query,
                "cur_emptied": trace.cur_filler_clean.emptied,
                "matched_fillers": trace.cur_filler_clean.matched_fillers,
                "single_bigram_override": trace.single_bigram_override,
                "pronoun_zero_intersection_override": trace.pronoun_zero_intersection_override,
            }));
        }
    }
    let total = cases.len();
    let div = total.max(1) as f64;
    json!({
        "total": total,
        "strict_pass": strict_pass,
        "strict_pass_rate": ((strict_pass as f64 / div) * 10000.0).round() / 10000.0,
        "branch_accuracy": ((branch_ok_cnt as f64 / div) * 10000.0).round() / 10000.0,
        "no_distractor_rate": ((no_dist_cnt as f64 / div) * 10000.0).round() / 10000.0,
        "mrr": ((mrr_sum / div) * 10000.0).round() / 10000.0,
        "details": details,
    })
}

fn eval_context_recall_suite(
    cases: &[ContextRecallCase],
    now: i64,
    include_details: bool,
) -> Value {
    let mut strict_pass = 0usize;
    let mut branch_ok_cnt = 0usize;
    let mut no_dist_cnt = 0usize;
    let mut details = Vec::new();
    for c in cases {
        let lang = c.lang.as_deref().and_then(Lang::parse);
        let stripped = c.stripped_query.as_deref().unwrap_or(&c.raw_query);
        let cur_turns: Vec<Turn> = c.cur_turns.iter().map(|t| build_turn(t, now)).collect();
        let ctx_turns: Vec<Turn> = c.ctx_turns.iter().map(|t| build_turn(t, now)).collect();
        let ant: BTreeSet<String> = c.antecedent_turn_ids.iter().cloned().collect();
        let (selected, trace) = retrieval::rank_context_turns_fallback_with_trace(
            &c.raw_query,
            stripped,
            c.context_query.as_deref(),
            &ant,
            cur_turns,
            ctx_turns,
            c.thread_turn_count,
            c.max_turns,
            lang,
        );
        let actual_ids: Vec<String> = selected.iter().map(|t| t.turn_id.clone()).collect();
        let expected_ok = if c.expect_turn_ids.is_empty() {
            actual_ids.is_empty()
        } else {
            c.expect_turn_ids.iter().all(|id| actual_ids.contains(id))
        };
        let no_distractor = !c.forbid_turn_ids.iter().any(|id| actual_ids.contains(id));
        let branch_ok = c.expect_branches.is_empty()
            || c.expect_branches.iter().any(|b| b == trace.branch);
        let ok = expected_ok && no_distractor && branch_ok;
        if ok {
            strict_pass += 1;
        }
        if branch_ok {
            branch_ok_cnt += 1;
        }
        if no_distractor {
            no_dist_cnt += 1;
        }
        if include_details || !ok {
            details.push(json!({
                "id": c.id,
                "lang": c.lang,
                "raw_query": c.raw_query,
                "context_query": c.context_query,
                "ok": ok,
                "branch_ok": branch_ok,
                "no_distractor": no_distractor,
                "actual_branch": trace.branch,
                "expect_branches": c.expect_branches,
                "actual_turn_ids": actual_ids,
                "expect_turn_ids": c.expect_turn_ids,
                "forbid_turn_ids": c.forbid_turn_ids,
                "max_cur_norm": (trace.max_cur_norm * 10000.0).round() / 10000.0,
                "max_ctx_norm": (trace.max_ctx_norm * 10000.0).round() / 10000.0,
                "cur_clean_query": trace.cur_filler_clean.cleaned_query,
                "cur_emptied": trace.cur_filler_clean.emptied,
            }));
        }
    }
    let total = cases.len();
    let div = total.max(1) as f64;
    json!({
        "total": total,
        "strict_pass": strict_pass,
        "strict_pass_rate": ((strict_pass as f64 / div) * 10000.0).round() / 10000.0,
        "branch_accuracy": ((branch_ok_cnt as f64 / div) * 10000.0).round() / 10000.0,
        "no_distractor_rate": ((no_dist_cnt as f64 / div) * 10000.0).round() / 10000.0,
        "details": details,
    })
}

fn eval_public_prefilter_suite(
    cases: &[PrefilterCase],
    include_details: bool,
    policy: &Policy,
) -> Value {
    let mut tp = 0usize;
    let mut tn = 0usize;
    let mut fp = 0usize;
    let mut fn_cnt = 0usize;
    let mut details = Vec::new();
    for c in cases {
        let cats = policy.eligible_upserts(&[c.text.as_str()]);
        let forgot = policy.forget_is_asserted(&c.text, &[c.text.as_str()]);
        let passed_filter = !cats.is_empty() || forgot;
        let cat_ok = if c.expect_pass {
            match c.category.as_deref() {
                Some(expected_cat) if !forgot => cats.contains(&expected_cat),
                _ => passed_filter,
            }
        } else {
            !passed_filter
        };
        let ok = (passed_filter == c.expect_pass) && cat_ok;
        match (c.expect_pass, ok) {
            (true, true) => tp += 1,
            (true, false) => fn_cnt += 1,
            (false, true) => tn += 1,
            (false, false) => fp += 1,
        }
        if include_details || !ok {
            details.push(json!({
                "id": c.id,
                "lang": c.lang,
                "category": c.category,
                "actual_categories": cats,
                "text": c.text,
                "expect_pass": c.expect_pass,
                "actual_pass": passed_filter,
                "ok": ok,
            }));
        }
    }
    let total = cases.len();
    let accuracy = if total > 0 {
        (tp + tn) as f64 / total as f64
    } else {
        1.0
    };
    let interception_rate = if tn + fp > 0 {
        tn as f64 / (tn + fp) as f64
    } else {
        1.0
    };
    let false_interception_rate = if tp + fn_cnt > 0 {
        fn_cnt as f64 / (tp + fn_cnt) as f64
    } else {
        0.0
    };
    json!({
        "total": total,
        "tp": tp,
        "tn": tn,
        "fp": fp,
        "fn": fn_cnt,
        "accuracy": (accuracy * 10000.0).round() / 10000.0,
        "interception_rate": (interception_rate * 10000.0).round() / 10000.0,
        "false_interception_rate": (false_interception_rate * 10000.0).round() / 10000.0,
        "details": details,
    })
}

fn evaluate_once(
    req: &EvalRequest,
    policy: &Policy,
    priv_policy: &PrivatePolicy,
    version: &str,
) -> Value {
    let now = req.now_ms.unwrap_or(1_765_440_000_000);
    let pub_res = eval_public_prefilter_suite(&req.public_prefilter_cases, req.include_details, policy);
    let priv_res = eval_prefilter_suite(&req.private_prefilter_cases, req.include_details, |u| {
        !priv_policy.no_information(u) && !policy.contains_credentials(u)
    });
    let recall_skip_res = eval_prefilter_suite(&req.recall_skip_cases, req.include_details, |u| {
        !priv_policy.skip_recall(u)
    });
    let ctx_skip_res = eval_prefilter_suite(&req.context_skip_cases, req.include_details, |u| {
        !priv_policy.skip_context_recall(u)
    });
    let mem_res = eval_memory_recall_suite(&req.memory_recall_cases, now, req.include_details);
    let ctx_res = eval_context_recall_suite(&req.context_recall_cases, now, req.include_details);
    json!({
        "version": version,
        "rsi_enabled": rsi::is_enabled(),
        "public_prefilter": pub_res,
        "private_prefilter": priv_res,
        "recall_skip": recall_skip_res,
        "context_skip": ctx_skip_res,
        "memory_recall": mem_res,
        "context_recall": ctx_res,
    })
}

fn main() {
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf).expect("read stdin");
    let req: EvalRequest = serde_json::from_str(&buf).expect("parse eval request json");
    let policy = Policy::defaults().expect("default public policy");
    let priv_policy = PrivatePolicy::defaults().expect("default private policy");

    let tmp_dir = std::env::temp_dir().join(format!("rsi_eval_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);

    if !req.batch_profiles.is_empty() {
        let mut results = Vec::with_capacity(req.batch_profiles.len());
        let cfg = RsiConfig {
            enabled: true,
            state_dir: tmp_dir.clone(),
            shadow_sample_rate: 0.0,
            allow_admin_hot_swap: true,
            ..RsiConfig::default()
        };
        rsi::init(&cfg).expect("init rsi for batch eval");
        for profile in &req.batch_profiles {
            let mut p = profile.clone();
            match p.normalize_and_validate() {
                Ok(()) => {
                    let ver = p.version.clone();
                    rsi::swap_active_profile(p).expect("swap batch profile");
                    results.push(evaluate_once(&req, &policy, &priv_policy, &ver));
                }
                Err(e) => {
                    results.push(json!({
                        "version": profile.version,
                        "valid": false,
                        "error": e.to_string(),
                    }));
                }
            }
        }
        rsi::disable();
        let _ = std::fs::remove_dir_all(&tmp_dir);
        println!("{}", serde_json::to_string(&json!({ "results": results })).unwrap());
        return;
    }

    let version = if req.enable_rsi {
        let mut profile = req.profile.clone().unwrap_or_else(HarnessProfile::baseline);
        if let Err(e) = profile.normalize_and_validate() {
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "valid": false,
                    "error": e.to_string(),
                }))
                .unwrap()
            );
            return;
        }
        let ver = profile.version.clone();
        let cfg = RsiConfig {
            enabled: true,
            state_dir: tmp_dir.clone(),
            shadow_sample_rate: 0.0,
            allow_admin_hot_swap: true,
            ..RsiConfig::default()
        };
        rsi::init(&cfg).expect("init rsi");
        rsi::swap_active_profile(profile).expect("activate profile");
        ver
    } else {
        rsi::disable();
        "E0_disabled".to_owned()
    };

    let output = evaluate_once(&req, &policy, &priv_policy, &version);
    rsi::disable();
    let _ = std::fs::remove_dir_all(&tmp_dir);
    println!("{}", serde_json::to_string(&output).unwrap());
}
