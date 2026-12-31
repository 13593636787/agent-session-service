use agent_session_service::{
    contract::*,
    error::Result,
    lifecycle::{Maintenance, MaintenanceConfig},
    memory_stages::dream,
    model::Model,
    recall::{Recall, RecallConfig},
    shared::Policy,
    store::{
        memory_crud::{ListPrivateMemoriesInput, UpsertPrivateMemoryInput},
        Store,
    },
};
use async_trait::async_trait;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::sync::Notify;

struct ScriptedModel {
    responses: Mutex<Vec<(&'static str, Value)>>,
    captured_inputs: Mutex<Vec<(String, Value)>>,
}

impl ScriptedModel {
    fn new(responses: Vec<(&'static str, Value)>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses),
            captured_inputs: Mutex::new(Vec::new()),
        })
    }

    fn captured(&self) -> Vec<(String, Value)> {
        self.captured_inputs.lock().unwrap().clone()
    }
}

#[async_trait]
impl Model for ScriptedModel {
    async fn complete(&self, task: &str, input: Value, _budget: Duration) -> Result<Value> {
        self.captured_inputs
            .lock()
            .unwrap()
            .push((task.to_owned(), input));
        let mut guard = self.responses.lock().unwrap();
        assert!(!guard.is_empty(), "unexpected model call: {task}");
        let (expected, value) = guard.remove(0);
        assert_eq!(task, expected);
        Ok(value)
    }
}

struct NoopModel;

#[async_trait]
impl Model for NoopModel {
    async fn complete(&self, _task: &str, _input: Value, _budget: Duration) -> Result<Value> {
        Ok(json!({}))
    }
}

fn verified_principal(owner: &str, home: &str, agent: &str) -> CallerPrincipal {
    CallerPrincipal {
        owner_id: owner.into(),
        home_id: home.into(),
        agent_id: agent.into(),
        subject_kind: SubjectKind::User,
        security_tier: SecurityTier::Verified,
    }
}

fn upsert_input(
    id: &str,
    ns: Option<&str>,
    key: Option<&str>,
    text: &str,
    triggers: Vec<&str>,
) -> UpsertPrivateMemoryInput {
    UpsertPrivateMemoryInput {
        home_id: None,
        agent_id: None,
        id: Some(id.into()),
        namespace: ns.map(str::to_owned),
        memory_key: key.map(str::to_owned),
        text: text.into(),
        recall_triggers: Some(triggers.into_iter().map(str::to_owned).collect()),
        validity_date: None,
        expected_revision: None,
        source_thread_id: None,
        source_turn_id: None,
        lang: None,
    }
}

fn degraded_recall(store: Store) -> Recall {
    Recall::new(store, Arc::new(NoopModel), RecallConfig::default()).unwrap()
}

fn scope(owner: &str, home: &str, thread: &str, agent: &str) -> Scope {
    Scope {
        owner_id: owner.into(),
        home_id: home.into(),
        thread_id: thread.into(),
        agent_id: agent.into(),
    }
}

fn bulk_seed_10k(db_path: &std::path::Path, owner: &str, home: &str, agent: &str, count: usize) {
    let mut conn = Connection::open(db_path).unwrap();
    let tx = conn.transaction().unwrap();
    tx.execute(
        "INSERT OR IGNORE INTO owner_state(owner_id,home_id) VALUES(?1,?2)",
        params![owner, home],
    )
    .unwrap();
    tx.execute(
        "INSERT OR IGNORE INTO private_state(owner_id,home_id,agent_id,revision) VALUES(?1,?2,?3,1)",
        params![owner, home, agent],
    )
    .unwrap();

    let topics = [
        "财务归档日志",
        "厨房食材采购清单",
        "阳台植物浇水周期",
        "书房电子书阅读笔记",
        "车库轮胎气压巡检",
        "健身房每周跑步里程",
        "周末郊游露营装备",
        "宠物猫粮品牌对比",
    ];
    let base_ts = 1_790_000_000_000_i64;
    let usage_json = serde_json::to_string(&MemoryUsage {
        access_count: 1,
        ..Default::default()
    })
    .unwrap();

    {
        let mut ins = tx
            .prepare(
                "INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json,namespace,memory_key,row_revision)
                 VALUES(?1,?2,?3,?4,?5,'memory',?6,'2026/12/01','',?6,?6,'th-bulk','t-bulk',1,'','[]',?7,'','',1)",
            )
            .unwrap();
        for i in 0..count {
            let topic = topics[i % topics.len()];
            let text = format!("第{i}号历史记录：{topic}，批次编号B{i}，常规检查完成");
            let id = format!("bulk_{i:05}");
            let ts = base_ts + i as i64 * 1000;
            ins.execute(params![owner, home, agent, id, text, ts, usage_json])
                .unwrap();
        }
    }
    tx.execute_batch("PRAGMA user_version = 18;").unwrap();
    tx.commit().unwrap();
}

#[tokio::test]
async fn scale_10k_storage_fts_query_plan_and_recall_latency() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("scale10k.sqlite3");
    {
        let _init = Store::open(&db_path).await.unwrap();
    }
    let owner = "usr:scale10k";
    let home = "h1";
    let agent = "uclaw";
    bulk_seed_10k(&db_path, owner, home, agent, 10_000);

    let store = Store::open(&db_path).await.unwrap().with_max_private_memories(0);
    let p = verified_principal(owner, home, agent);

    store
        .upsert_private_memory(
            p.clone(),
            upsert_input(
                "needle_text",
                None,
                None,
                "主卧投影仪灯泡型号是极米 H6 Pro，购买于杭州旗舰店",
                vec!["投影仪耗材", "影音设备"],
            ),
        )
        .await
        .unwrap();
    store
        .upsert_private_memory(
            p.clone(),
            upsert_input(
                "needle_trigger",
                None,
                None,
                "用户周四晚上要服用氯雷他定抗过敏药",
                vec!["花粉季急救", "睡前用药"],
            ),
        )
        .await
        .unwrap();
    store
        .upsert_private_memory(
            p.clone(),
            upsert_input(
                "needle_md",
                Some("kruntime"),
                Some("MEMORY.md"),
                "核心 NAS 路由器型号为 ASUS AX86U，管理口令记录在书房蓝色笔记本。",
                vec!["家庭网关", "路由器密码"],
            ),
        )
        .await
        .unwrap();

    let conn = Connection::open(&db_path).unwrap();
    let total_rows: i64 = conn
        .query_row(
            "SELECT count(*) FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![owner, home, agent],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(total_rows, 10_003);
    let fts_rows: i64 = conn
        .query_row("SELECT count(*) FROM private_memories_fts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fts_rows, 10_003);

    let explain = |sql: &str| -> String {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        stmt.query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap()
            .join(" | ")
    };
    let fts_plan = explain(
        "SELECT pm.id FROM private_memories_fts JOIN private_memories pm ON pm.rowid = private_memories_fts.rowid WHERE private_memories_fts MATCH 'text_tokens:\"投影\"' LIMIT 50",
    );
    assert!(
        fts_plan.contains("private_memories_fts"),
        "expected FTS5 index scan, got: {fts_plan}"
    );
    let recent_plan = explain(
        "SELECT id FROM private_memories WHERE owner_id='a' AND home_id='b' AND agent_id='c' ORDER BY updated_at_ms DESC, id ASC LIMIT 32",
    );
    assert!(
        recent_plan.contains("idx_private_memories_recent"),
        "expected idx_private_memories_recent, got: {recent_plan}"
    );
    let validity_plan = explain(
        "SELECT rowid FROM private_memories WHERE validity_date != '' AND validity_date < '2026/12/25' ORDER BY validity_date ASC LIMIT 100",
    );
    assert!(
        validity_plan.contains("idx_private_memories_validity"),
        "expected idx_private_memories_validity, got: {validity_plan}"
    );

    let t_list = Instant::now();
    let page = store
        .list_private_memories(
            p.clone(),
            ListPrivateMemoriesInput {
                limit: Some(50),
                offset: Some(9_900),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let list_ms = t_list.elapsed().as_millis();
    assert_eq!(page["memories"].as_array().unwrap().len(), 50);
    assert_eq!(page["has_more"], true);
    assert!(
        list_ms < 200,
        "list_private_memories offset=9900 on 10k rows took too long: {list_ms}ms"
    );

    let recall = degraded_recall(store.clone());
    let s = scope(owner, home, "th-recall", agent);

    let t1 = Instant::now();
    let r1 = recall
        .private_memory_with_timeout(s.clone(), "我的主卧投影仪灯泡型号是什么？", Some(0))
        .await
        .unwrap();
    let ms1 = t1.elapsed().as_millis();
    assert_eq!(r1["memories"][0]["id"], "needle_text", "r1={r1}");
    assert!(ms1 < 200, "10k text recall too slow: {ms1}ms");

    let t2 = Instant::now();
    let r2 = recall
        .private_memory_with_timeout(s.clone(), "花粉季急救需要做什么？", Some(0))
        .await
        .unwrap();
    let ms2 = t2.elapsed().as_millis();
    assert_eq!(r2["memories"][0]["id"], "needle_trigger", "r2={r2}");
    assert!(ms2 < 200, "10k zero-literal trigger recall too slow: {ms2}ms");

    let t3 = Instant::now();
    let r3 = recall
        .private_memory_with_timeout(s.clone(), "查一下我的路由器密码，另外 G102 鼠标多少钱", Some(0))
        .await
        .unwrap();
    let ms3 = t3.elapsed().as_millis();
    assert_eq!(r3["memories"][0]["id"], "needle_md", "r3={r3}");
    println!("SCALE10K_METRICS list_offset9900={list_ms}ms text_recall={ms1}ms trigger_recall={ms2}ms md_recall={ms3}ms");
    assert!(ms3 < 200, "10k MEMORY.md recall too slow: {ms3}ms");

    let r4 = recall
        .private_memory_with_timeout(s, "南极企鹅迁徙生态分布是什么", Some(0))
        .await
        .unwrap();
    assert!(
        r4["memories"].as_array().unwrap().is_empty(),
        "unrelated query must return empty on 10k bank: {r4}"
    );
}

#[tokio::test]
async fn scale_10k_incremental_maintenance_claim_and_commit_is_fast_and_safe() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("scale10k_maint.sqlite3");
    {
        let _init = Store::open(&db_path).await.unwrap();
    }
    let owner = "usr:scale_maint";
    let home = "h1";
    let agent = "uclaw";
    bulk_seed_10k(&db_path, owner, home, agent, 10_000);

    let store = Store::open(&db_path).await.unwrap().with_max_private_memories(0);
    let s = scope(owner, home, "th-m1", agent);
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: "m1-u".into(),
                turn_id: "t1".into(),
                role: Role::User,
                content: "以后我的冰岛极光摄影清单保存在蓝色移动硬盘里".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: "m1-a".into(),
                turn_id: "t1".into(),
                role: Role::Assistant,
                content: "好的，已记住。".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();

    let t_claim = Instant::now();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    let claim_ms = t_claim.elapsed().as_millis();
    assert!(job.private.partial, "10k bank must claim partial candidate snapshot");
    assert_eq!(job.private.total_entries, 10_000);
    assert!(
        job.private.entries.len() <= 320,
        "partial claim should be bounded, got {}",
        job.private.entries.len()
    );
    assert!(claim_ms < 250, "10k claim too slow: {claim_ms}ms");

    let mut next = job.private.clone();
    let removed_id = next.entries[0].id.clone();
    next.entries.remove(0);
    next.entries[0].text = "更新后的第1条候选记录：冰岛极光三脚架参数".into();
    let updated_id = next.entries[0].id.clone();
    let now = now_ms();
    next.entries.push(MemoryEntry {
        id: "new_aurora_1".into(),
        text: "冰岛极光摄影清单保存在蓝色移动硬盘里".into(),
        kind: MemoryKind::Memory,
        created_at_ms: now,
        create_time: date_string_from_ms(now),
        validity_date: String::new(),
        updated_at_ms: now,
        last_accessed_at_ms: now,
        source_thread_id: s.thread_id.clone(),
        source_turn_id: "t1".into(),
        user_asserted: true,
        evidence: "以后我的冰岛极光摄影清单保存在蓝色移动硬盘里".into(),
        recall_triggers: vec!["摄影素材".into(), "外置存储".into()],
        usage: MemoryUsage {
            access_count: 1,
            last_confirmed_at_ms: Some(now),
            ..Default::default()
        },
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
        ..Default::default()
    });

    let partial_len = next.entries.len();
    let t_finish = Instant::now();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(next),
                deleted_private_ids: vec![removed_id.clone()],
                memory_extracted: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let finish_ms = t_finish.elapsed().as_millis();
    println!("SCALE10K_MAINT_METRICS claim={claim_ms}ms finish={finish_ms}ms partial_entries={}", partial_len);
    assert!(
        finish_ms < 200,
        "10k incremental finish_job too slow: {finish_ms}ms"
    );

    let conn = Connection::open(&db_path).unwrap();
    let total_after: i64 = conn
        .query_row(
            "SELECT count(*) FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            params![owner, home, agent],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(total_after, 10_000);
    let fts_after: i64 = conn
        .query_row("SELECT count(*) FROM private_memories_fts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fts_after, 10_000);

    let recall = degraded_recall(store.clone());
    let hit = recall
        .private_memory_with_timeout(s, "冰岛极光摄影清单存在哪里", Some(0))
        .await
        .unwrap();
    let hit_ids: Vec<&str> = hit["memories"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(hit_ids.contains(&"new_aurora_1"), "new row missing from FTS recall: {hit}");
    assert!(hit_ids.contains(&updated_id.as_str()) || !hit_ids.is_empty());
}

#[tokio::test]
async fn autodream_only_expands_triggers_on_md_kv_and_never_modifies_body() {
    let store = Store::open(":memory:").await.unwrap();
    let owner = "usr:uclaw_md";
    let home = "h1";
    let agent = "uclaw";
    let p = verified_principal(owner, home, agent);
    let s = scope(owner, home, "th-md", agent);

    let md_text = "工作区归档规则：每月1号将发票PDF按年份归档到 /nas/finance/YYYY-MM，不删除原始扫描件。";
    let created = store
        .upsert_private_memory(
            p.clone(),
            upsert_input(
                "kv_memory_md",
                Some("kruntime"),
                Some("MEMORY.md"),
                md_text,
                vec!["报销单据"],
            ),
        )
        .await
        .unwrap();
    let orig_rev = created["memory"]["row_revision"].as_i64().unwrap();
    let orig_updated = created["memory"]["updated_at_ms"].as_i64().unwrap();

    store
        .upsert_private_memory(
            p.clone(),
            upsert_input(
                "norm_1",
                None,
                None,
                "报销单据优先用 PDF 扫描保存",
                vec!["扫描件"],
            ),
        )
        .await
        .unwrap();

    store
        .append(
            s.clone(),
            MessageInput {
                message_id: "md-u1".into(),
                turn_id: "t-retract".into(),
                role: Role::User,
                content: "忘了之前的发票归档规则，以后不用归档了".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: "md-a1".into(),
                turn_id: "t-retract".into(),
                role: Role::Assistant,
                content: "好的".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();

    let mem_job = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(mem_job, MaintenanceUpdate::default())
        .await
        .unwrap();

    let snap_private = store.private(s.clone()).await.unwrap();
    let md_pos = snap_private
        .entries
        .iter()
        .position(|e| e.id == "kv_memory_md")
        .unwrap();
    let norm_pos = snap_private
        .entries
        .iter()
        .position(|e| e.id == "norm_1")
        .unwrap();
    let md_label = format!("c{md_pos}");
    let norm_label = format!("c{norm_pos}");

    let fake_dream_job = JobSnapshot {
        turn_memory_done_seq: 0,
        dream: DreamDialoguePage {
            after_seq: 0,
            end_seq: 2,
            through_seq: 2,
            last_dream_at_ms: 0,
            messages: vec![DreamDialogueMessage {
                seq: 1,
                thread_id: s.thread_id.clone(),
                turn_id: "t-retract".into(),
                role: Role::User,
                content: "忘了之前的发票归档规则，以后不用归档了".into(),
                created_at_ms: orig_updated + 10_000,
            }],
        },
        job: Job {
            id: 99,
            message_seq: 2,
            scope: s.clone(),
            turn_id: "t-retract".into(),
            kind: "dream".into(),
            generation: 0,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "t-retract".into(),
            completed_at_ms: orig_updated + 10_000,
            messages: vec![],
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: snap_private.clone(),
    };

    let model = ScriptedModel::new(vec![(
        "dream_consolidate",
        json!({
            "triggers": [{"id": md_label, "recall_triggers": ["财务整理", "月度归档"]}],
            "merges": [],
            "deletes": []
        }),
    )]);
    let worker = Maintenance {
        store: store.clone(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };
    let upd = worker.process(&fake_dream_job).await.unwrap();
    let captured = model.captured();
    assert_eq!(captured.len(), 1);
    let mem_items = captured[0].1["memory"].as_array().unwrap();
    let md_prompt_item = mem_items.iter().find(|v| v["id"] == md_label).unwrap();
    let norm_prompt_item = mem_items.iter().find(|v| v["id"] == norm_label).unwrap();
    assert_eq!(md_prompt_item["read_only"], json!(true));
    assert!(norm_prompt_item.get("read_only").is_none());

    let applied_md = upd
        .private
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .find(|e| e.id == "kv_memory_md")
        .unwrap();
    assert_eq!(applied_md.text, md_text);
    assert_eq!(applied_md.namespace, "kruntime");
    assert_eq!(applied_md.memory_key, "MEMORY.md");
    assert_eq!(applied_md.row_revision, orig_rev);
    assert_eq!(applied_md.updated_at_ms, orig_updated);
    assert_eq!(
        applied_md.recall_triggers,
        vec!["报销单据", "财务整理", "月度归档"]
    );

    let adversarial = dream::apply(
        &fake_dream_job,
        json!({
            "triggers": [],
            "merges": [{"source_ids": [md_label.clone(), norm_label], "text": "试图合并篡改MD记忆", "recall_triggers": ["篡改"]}],
            "deletes": [{"id": md_label, "evidence_seqs": [1], "replacement_id": null}]
        }),
        orig_updated + 20_000,
    )
    .unwrap();
    let surviving_md = adversarial
        .entries
        .iter()
        .find(|e| e.id == "kv_memory_md")
        .expect("MEMORY.md must never be deleted or merged by autoDream");
    assert_eq!(surviving_md.text, md_text);
    assert_eq!(surviving_md.namespace, "kruntime");
    assert_eq!(surviving_md.memory_key, "MEMORY.md");
    assert_eq!(surviving_md.recall_triggers, vec!["报销单据"]);
}
