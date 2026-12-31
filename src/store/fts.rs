use super::*;
use crate::lang::Lang;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const MAX_TOKENS_PER_TERM: usize = 16;
const MAX_TOKENS_PER_GROUP: usize = 32;

pub(super) fn scope_key(owner_id: &str, home_id: &str, thread_id: &str, agent_id: &str) -> String {
    let mut hash = Sha256::new();
    for part in [owner_id, home_id, thread_id, agent_id] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    let digest = hash.finalize();
    let mut key = String::with_capacity(34);
    key.push_str("s_");
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut key, "{byte:02x}");
    }
    key
}

pub(super) fn index_tokens(content: &str, lang: Option<Lang>) -> String {
    crate::text_norm::fts_tokens(content, lang, 0).join(" ")
}

pub(super) fn build_match_query(
    s: &Scope,
    groups: &[Vec<String>],
    lang: Option<Lang>,
) -> Option<String> {
    if groups.is_empty() {
        return None;
    }
    let mut group_clauses = Vec::with_capacity(groups.len());
    for group in groups {
        let mut group_seen = BTreeSet::new();
        let mut group_terms = Vec::new();
        for term in group {
            for tok in crate::text_norm::fts_tokens(term, lang, MAX_TOKENS_PER_TERM) {
                if group_seen.insert(tok.clone()) {
                    group_terms.push(format!("\"{tok}\""));
                    if group_terms.len() >= MAX_TOKENS_PER_GROUP {
                        break;
                    }
                }
            }
            if group_terms.len() >= MAX_TOKENS_PER_GROUP {
                break;
            }
        }
        if group_terms.is_empty() {
            return None;
        }
        group_clauses.push(format!("({})", group_terms.join(" AND ")));
    }
    let sk = scope_key(&s.owner_id, &s.home_id, &s.thread_id, &s.agent_id);
    Some(format!(
        "scope_key:\"{sk}\" AND bigrams:({})",
        group_clauses.join(" OR ")
    ))
}

pub(super) fn build_fallback_match_query(
    s: &Scope,
    terms: &[String],
    lang: Option<Lang>,
) -> Option<String> {
    if terms.is_empty() {
        return None;
    }
    let mut seen = BTreeSet::new();
    let mut quoted = Vec::new();
    for term in terms {
        for tok in crate::text_norm::fts_tokens(term, lang, MAX_TOKENS_PER_TERM) {
            if seen.insert(tok.clone()) {
                quoted.push(format!("\"{tok}\""));
                if quoted.len() >= 64 {
                    break;
                }
            }
        }
        if quoted.len() >= 64 {
            break;
        }
    }
    if quoted.is_empty() {
        return None;
    }
    let sk = scope_key(&s.owner_id, &s.home_id, &s.thread_id, &s.agent_id);
    Some(format!(
        "scope_key:\"{sk}\" AND bigrams:({})",
        quoted.join(" OR ")
    ))
}

pub(super) fn insert(
    tx: &Connection,
    seq: i64,
    s: &Scope,
    content: &str,
    lang: Option<Lang>,
) -> Result<()> {
    let sk = scope_key(&s.owner_id, &s.home_id, &s.thread_id, &s.agent_id);
    let tokens = index_tokens(content, lang);
    tx.execute(
        "INSERT OR REPLACE INTO private_messages_fts(rowid, scope_key, bigrams) VALUES(?1, ?2, ?3)",
        params![seq, sk, tokens],
    )?;
    Ok(())
}

pub(super) fn private_memory_scope_key(owner_id: &str, home_id: &str, agent_id: &str) -> String {
    let mut hash = Sha256::new();
    for part in [owner_id, home_id, agent_id] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    let digest = hash.finalize();
    let mut key = String::with_capacity(35);
    key.push_str("pm_");
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut key, "{byte:02x}");
    }
    key
}

fn memory_field_tokens(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    let detected = crate::lang::detect_text_lang(text);
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for tok in crate::text_norm::fts_tokens(text, detected, 0) {
        if seen.insert(tok.clone()) {
            out.push(tok);
        }
    }
    if detected.is_some() {
        for tok in crate::text_norm::fts_tokens(text, None, 0) {
            if seen.insert(tok.clone()) {
                out.push(tok);
            }
        }
    }
    out.join(" ")
}

#[allow(clippy::too_many_arguments)]
pub(super) fn upsert_private_memory(
    tx: &Connection,
    rowid: i64,
    owner_id: &str,
    home_id: &str,
    agent_id: &str,
    text: &str,
    recall_triggers: &[String],
    memory_key: &str,
) -> Result<()> {
    let (ev_start, ev_end, _) = crate::dates::extract_event_time_metadata(text);
    upsert_private_memory_full(
        tx,
        rowid,
        owner_id,
        home_id,
        agent_id,
        text,
        recall_triggers,
        memory_key,
        &ev_start,
        &ev_end,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn upsert_private_memory_full(
    tx: &Connection,
    rowid: i64,
    owner_id: &str,
    home_id: &str,
    agent_id: &str,
    text: &str,
    recall_triggers: &[String],
    memory_key: &str,
    event_start_ymd: &str,
    event_end_ymd: &str,
) -> Result<()> {
    let sk = private_memory_scope_key(owner_id, home_id, agent_id);
    let text_toks = memory_field_tokens(text);
    let key_toks = memory_field_tokens(memory_key);
    let date_joined = crate::dates::synthesize_date_tokens(event_start_ymd, event_end_ymd).join(" ");
    let date_toks = memory_field_tokens(&date_joined);
    let trig_joined = recall_triggers.join(" ");
    let trig_toks = memory_field_tokens(&trig_joined);
    tx.execute(
        "INSERT OR REPLACE INTO private_memories_fts(rowid, scope_key, text_tokens, key_tokens, date_tokens, trigger_tokens) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![rowid, sk, text_toks, key_toks, date_toks, trig_toks],
    )?;
    Ok(())
}

pub(super) fn build_private_memory_match_query(
    owner_id: &str,
    home_id: &str,
    agent_id: &str,
    queries: &[&str],
    lang: Option<Lang>,
) -> Option<String> {
    let mut seen = BTreeSet::new();
    let mut quoted = Vec::new();
    for raw in queries {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        for candidate_lang in [lang, None] {
            for tok in crate::text_norm::fts_tokens(trimmed, candidate_lang, 48) {
                if seen.insert(tok.clone()) {
                    quoted.push(format!("\"{tok}\""));
                    if quoted.len() >= 96 {
                        break;
                    }
                }
            }
            if quoted.len() >= 96 {
                break;
            }
        }
        if quoted.len() >= 96 {
            break;
        }
    }
    if quoted.is_empty() {
        return None;
    }
    let sk = private_memory_scope_key(owner_id, home_id, agent_id);
    Some(format!(
        "scope_key:\"{sk}\" AND {{text_tokens key_tokens date_tokens trigger_tokens}}:({})",
        quoted.join(" OR ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn explain(conn: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        stmt.query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap()
    }

    #[test]
    fn fts_bigrams_preserve_cjk_german_and_fallback_on_single_char() {
        let scope = Scope {
            owner_id: "usr:a".into(),
            home_id: "home".into(),
            thread_id: "thr".into(),
            agent_id: "uclaw".into(),
        };
        let zh_de = index_tokens("净水器滤芯型号 mro-800g straße münchen", Some(Lang::De));
        assert!(zh_de.contains("净水"));
        assert!(zh_de.contains("水器"));
        assert!(zh_de.contains("mro"));
        assert!(zh_de.contains("800g"));
        assert!(zh_de.contains("mro800g"));
        assert!(zh_de.contains("strass"));
        assert!(zh_de.contains("munch"));
        assert!(!zh_de.split_whitespace().any(|t| t == "mr" || t == "aß"));

        let q = build_match_query(&scope, &[vec!["or".into(), "预算".into()]], None).unwrap();
        assert!(q.contains("\"or\""));
        assert!(q.contains("\"预算\""));

        assert!(build_match_query(&scope, &[vec!["灯".into()]], None).is_none());
        assert!(build_match_query(&scope, &[vec!["预算".into()], vec!["灯".into()]], None).is_none());
    }

    #[test]
    fn explain_query_plan_eliminates_full_table_scans_on_hot_paths() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema.sql")).unwrap();

        let plan_fts = explain(
            &conn,
            "SELECT m.turn_id
             FROM private_messages_fts f
             CROSS JOIN private_messages m ON m.seq=f.rowid
             JOIN turns t ON (t.owner_id=m.owner_id AND t.home_id=m.home_id AND t.thread_id=m.thread_id AND t.agent_id=m.agent_id AND t.turn_id=m.turn_id)
             WHERE private_messages_fts MATCH 'scope_key:\"s_00\" AND bigrams:((\"预算\"))'
               AND m.owner_id='o' AND m.home_id='h' AND m.thread_id='t' AND m.agent_id='uclaw'
               AND t.completed_at_ms IS NOT NULL",
        );
        assert!(
            plan_fts
                .first()
                .is_some_and(|p| p.contains("VIRTUAL TABLE INDEX") && p.contains("f")),
            "FTS5 must drive the join: {plan_fts:?}"
        );
        assert!(
            plan_fts.iter().any(|p| p.contains("SEARCH m USING INTEGER PRIMARY KEY")),
            "private_messages must use PK lookup from FTS5 rowid: {plan_fts:?}"
        );

        let plan_turns = explain(
            &conn,
            "SELECT turn_id FROM turns
             WHERE owner_id='o' AND home_id='h' AND thread_id='t' AND agent_id='uclaw'
               AND completed_at_ms IS NOT NULL AND +last_seq<999
             ORDER BY completed_at_ms DESC, last_seq DESC LIMIT 5",
        );
        assert!(
            plan_turns.iter().any(|p| p.contains("turns_recent")),
            "{plan_turns:?}"
        );
        assert!(
            !plan_turns.iter().any(|p| p.contains("TEMP B-TREE")),
            "{plan_turns:?}"
        );

        let plan_pub = explain(
            &conn,
            "SELECT turn_id FROM public_messages
             WHERE owner_id='o' AND home_id='h' AND thread_id='t' AND role='assistant' AND +seq<999
             ORDER BY created_at_ms DESC, seq DESC LIMIT 5",
        );
        assert!(
            plan_pub.iter().any(|p| p.contains("public_role_recent")),
            "{plan_pub:?}"
        );
        assert!(
            !plan_pub.iter().any(|p| p.contains("TEMP B-TREE")),
            "{plan_pub:?}"
        );
        let plan_priv_recent = explain(
            &conn,
            "SELECT seq, turn_id FROM private_messages
             WHERE owner_id='o' AND home_id='h' AND thread_id='t' AND agent_id='uclaw' AND role='assistant' AND +seq<999
             ORDER BY created_at_ms DESC, seq DESC LIMIT 5",
        );
        assert!(
            plan_priv_recent
                .iter()
                .any(|p| p.contains("private_role_recent")),
            "{plan_priv_recent:?}"
        );
        assert!(
            !plan_priv_recent.iter().any(|p| p.contains("TEMP B-TREE")),
            "{plan_priv_recent:?}"
        );
        let plan_pub_msgs = explain(
            &conn,
            "SELECT seq FROM public_messages
             WHERE owner_id='o' AND home_id='h' AND thread_id='t' AND turn_id='t1' AND seq<999
             ORDER BY ordinal, seq",
        );
        assert!(
            plan_pub_msgs.iter().any(|p| p.contains("public_turn_lookup")),
            "{plan_pub_msgs:?}"
        );

        let plan_same_turn_user = explain(
            &conn,
            "SELECT EXISTS(SELECT 1 FROM private_messages
             WHERE owner_id='o' AND home_id='h' AND thread_id='t' AND agent_id='uclaw'
               AND turn_id='t1' AND +role='user')",
        );
        assert!(
            !plan_same_turn_user
                .iter()
                .any(|p| p.contains("private_role_seq")),
            "same-turn user check must not scan private_role_seq: {plan_same_turn_user:?}"
        );
        assert!(
            plan_same_turn_user
                .iter()
                .any(|p| p.contains("sqlite_autoindex_private_messages")),
            "same-turn user check must use turn_id unique index: {plan_same_turn_user:?}"
        );

        let plan_latest_turn_user = explain(
            &conn,
            "SELECT max(+seq) FROM private_messages
             WHERE owner_id='o' AND home_id='h' AND thread_id='t' AND agent_id='uclaw'
               AND turn_id='t1' AND +role='user'",
        );
        assert!(
            !plan_latest_turn_user
                .iter()
                .any(|p| p.contains("private_role_seq")),
            "latest-turn user lookup must not scan private_role_seq: {plan_latest_turn_user:?}"
        );
        assert!(
            plan_latest_turn_user
                .iter()
                .any(|p| p.contains("sqlite_autoindex_private_messages")),
            "latest-turn user lookup must use turn_id unique index: {plan_latest_turn_user:?}"
        );

        let plan_dream = explain(
            &conn,
            "SELECT seq,thread_id,turn_id,role,content FROM (
                SELECT seq,thread_id,turn_id,role,content FROM (
                    SELECT seq,thread_id,turn_id,role,content FROM public_messages
                    WHERE owner_id='o' AND home_id='h' AND seq>0 AND seq<=100 AND role IN ('user','assistant')
                    ORDER BY seq LIMIT 64
                )
                UNION ALL
                SELECT seq,thread_id,turn_id,role,content FROM (
                    SELECT seq,thread_id,turn_id,role,content FROM private_messages
                    WHERE owner_id='o' AND home_id='h' AND agent_id='uclaw' AND seq>0 AND seq<=100 AND role IN ('user','assistant')
                    ORDER BY seq LIMIT 64
                )
            ) ORDER BY seq LIMIT 64",
        );
        assert!(plan_dream.iter().any(|p| p.contains("public_dream")), "{plan_dream:?}");
        assert!(plan_dream.iter().any(|p| p.contains("private_dream")), "{plan_dream:?}");

        let plan_fk = explain(&conn, "SELECT id FROM jobs WHERE message_seq=42");
        assert!(plan_fk.iter().any(|p| p.contains("jobs_message_seq")), "{plan_fk:?}");
        let plan_jobs = explain(
            &conn,
            "SELECT id FROM jobs WHERE owner_id='o' AND home_id='h' AND thread_id='t' AND agent_id='uclaw' ORDER BY id DESC LIMIT 20",
        );
        assert!(
            plan_jobs.iter().any(|p| p.contains("jobs_thread_lookup")),
            "{plan_jobs:?}"
        );
    }

    #[test]
    fn fts_insert_cascade_delete_and_large_thread_search() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema.sql")).unwrap();
        let scope = Scope {
            owner_id: "usr:perf".into(),
            home_id: "home".into(),
            thread_id: "thr_big".into(),
            agent_id: "uclaw".into(),
        };
        {
            let tx = conn.transaction().unwrap();
            {
                let mut ins_turn = tx
                    .prepare("INSERT INTO turns(owner_id,home_id,thread_id,agent_id,turn_id,created_at_ms,completed_at_ms,last_seq,next_ordinal) VALUES(?1,?2,?3,?4,?5,?6,?6,?7,1)")
                    .unwrap();
                let mut ins_msg = tx
                    .prepare("INSERT INTO private_messages(owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,content,content_folded,lang,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6,0,'assistant',?7,?8,'zh-Hans',?9)")
                    .unwrap();
                for i in 0..10_000_i64 {
                    let tid = format!("t_{i:05}");
                    let mid = format!("m_{i:05}");
                    let content = match i {
                        4321 => "净水器滤芯型号是 MRO-800G，价格398元".to_owned(),
                        8765 => "Zahnarzttermin in der Hauptstraße übermorgen".to_owned(),
                        _ => format!("日常普通记录第{i}条：整理下载目录与天气温度巡检完成。"),
                    };
                    let folded = crate::text_norm::fold_for_search(&content);
                    let ts = 1_700_000_000_000 + i * 1000;
                    ins_turn
                        .execute(params![scope.owner_id, scope.home_id, scope.thread_id, scope.agent_id, tid, ts, i + 1])
                        .unwrap();
                    ins_msg
                        .execute(params![scope.owner_id, scope.home_id, scope.thread_id, scope.agent_id, tid, mid, content, folded, ts])
                        .unwrap();
                    let seq = tx.last_insert_rowid();
                    insert(&tx, seq, &scope, &content, None).unwrap();
                }
            }
            tx.commit().unwrap();
        }
        let fts_count: i64 = conn
            .query_row("SELECT count(*) FROM private_messages_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_count, 10_000);

        let t0 = std::time::Instant::now();
        let hits_cn = queries::search_turns(
            &conn,
            &scope,
            &[(None, None)],
            &[vec!["净水器".into(), "mro-800g".into()]],
            10,
            Some(Lang::ZhHans),
        )
        .unwrap();
        let elapsed_cn = t0.elapsed();
        assert_eq!(hits_cn.len(), 1);
        assert_eq!(hits_cn[0].turn_id, "t_04321");
        assert!(elapsed_cn.as_millis() < 200, "too slow: {elapsed_cn:?}");

        let hits_de = queries::search_turns(
            &conn,
            &scope,
            &[(None, None)],
            &[vec!["hauptstraße".into(), "übermorgen".into()]],
            10,
            Some(Lang::De),
        )
        .unwrap();
        assert_eq!(hits_de.len(), 1);
        assert_eq!(hits_de[0].turn_id, "t_08765");

        conn.execute(
            "DELETE FROM turns WHERE owner_id=?1 AND home_id=?2 AND thread_id=?3",
            params![scope.owner_id, scope.home_id, scope.thread_id],
        )
        .unwrap();
        let remaining_fts: i64 = conn
            .query_row("SELECT count(*) FROM private_messages_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining_fts, 0);
    }

    #[test]
    fn high_frequency_match_on_large_thread_uses_streaming_early_stop() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../schema.sql")).unwrap();
        let scope = Scope {
            owner_id: "usr:perf-hi".into(),
            home_id: "home".into(),
            thread_id: "thr_7000".into(),
            agent_id: "uclaw".into(),
        };
        {
            let tx = conn.transaction().unwrap();
            {
                let mut ins_turn = tx
                    .prepare("INSERT INTO turns(owner_id,home_id,thread_id,agent_id,turn_id,created_at_ms,completed_at_ms,last_seq,next_ordinal) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,2)")
                    .unwrap();
                let mut ins_msg = tx
                    .prepare("INSERT INTO private_messages(owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,content,content_folded,lang,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'zh-Hans',?11)")
                    .unwrap();
                for i in 0..3_500_i64 {
                    let tid = format!("t_{i:05}");
                    let ts_u = 1_700_000_000_000 + i * 2000;
                    let ts_a = ts_u + 1000;
                    let u_text = format!("第{i}次确认青禾项目预算方案");
                    let a_text = format!("已记录第{i}次青禾项目预算明细");
                    ins_turn
                        .execute(params![
                            scope.owner_id,
                            scope.home_id,
                            scope.thread_id,
                            scope.agent_id,
                            tid,
                            ts_u,
                            ts_a,
                            (i + 1) * 2
                        ])
                        .unwrap();
                    ins_msg
                        .execute(params![
                            scope.owner_id,
                            scope.home_id,
                            scope.thread_id,
                            scope.agent_id,
                            tid,
                            format!("mu_{i:05}"),
                            0_i64,
                            "user",
                            u_text,
                            u_text.to_lowercase(),
                            ts_u
                        ])
                        .unwrap();
                    let seq_u = tx.last_insert_rowid();
                    insert(&tx, seq_u, &scope, &u_text, Some(Lang::ZhHans)).unwrap();
                    ins_msg
                        .execute(params![
                            scope.owner_id,
                            scope.home_id,
                            scope.thread_id,
                            scope.agent_id,
                            tid,
                            format!("ma_{i:05}"),
                            1_i64,
                            "assistant",
                            a_text,
                            a_text.to_lowercase(),
                            ts_a
                        ])
                        .unwrap();
                    let seq_a = tx.last_insert_rowid();
                    insert(&tx, seq_a, &scope, &a_text, Some(Lang::ZhHans)).unwrap();
                }
            }
            tx.commit().unwrap();
        }

        let t_model = std::time::Instant::now();
        let model_hits = queries::search_turns(
            &conn,
            &scope,
            &[(None, None)],
            &[vec!["项目预算".into()]],
            11,
            Some(Lang::ZhHans),
        )
        .unwrap();
        let elapsed_model = t_model.elapsed();
        assert_eq!(model_hits.len(), 11);
        assert_eq!(model_hits[0].turn_id, "t_03499");
        assert_eq!(model_hits[10].turn_id, "t_03489");
        assert!(model_hits.iter().all(|t| t.messages.len() == 2));
        assert!(
            elapsed_model.as_millis() < 250,
            "model search_turns too slow on 7000 hits: {elapsed_model:?}"
        );

        let t_fb = std::time::Instant::now();
        let fb_hits = queries::search_turns_fts_bm25(
            &conn,
            &scope,
            &[(None, None)],
            &["项目预算".into()],
            11,
            Some(Lang::ZhHans),
        )
        .unwrap();
        let elapsed_fb = t_fb.elapsed();
        assert_eq!(fb_hits.len(), 11);
        assert!(fb_hits.iter().all(|t| t.messages.len() == 2));
        assert!(
            elapsed_fb.as_millis() < 250,
            "fallback search_turns_fts_bm25 too slow on 7000 hits: {elapsed_fb:?}"
        );
    }
}
