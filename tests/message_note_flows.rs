use agent_session_service::{
    contract::*,
    error::{Error, Result},
    lifecycle::{Maintenance, MaintenanceConfig},
    model::Model,
    shared::Policy,
    store::Store,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

fn scope(agent: &str) -> Scope {
    Scope {
        owner_id: "owner".into(),
        home_id: "home".into(),
        thread_id: "thread".into(),
        agent_id: agent.into(),
    }
}
fn message(
    turn: &str,
    ordinal: u32,
    role: Role,
    text: &str,
    _final_message: bool,
) -> MessageInput {
    MessageInput {
        message_id: format!("{turn}-{ordinal}"),
        turn_id: turn.into(),
        ordinal,
        role,
        content: text.into(),
        lang: "zh-Hans".into(),
    }
}
fn alias() -> Value {
    json!({"shared":[{"category":"device_aliases","operation":"upsert","value":[{"alias":"宝宝房","map":"次卧"}],"evidence":"宝宝房就是次卧"}]})
}
struct ModelQueue {
    outputs: Mutex<VecDeque<(&'static str, Result<Value>)>>,
    inputs: Mutex<Vec<Value>>,
}
#[async_trait]
impl Model for ModelQueue {
    async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
        self.inputs.lock().unwrap().push(input);
        let (expected, output) = self
            .outputs
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected model call");
        assert_eq!(task, expected);
        output
    }
}
async fn worker(outputs: Vec<(&'static str, Result<Value>)>) -> (Maintenance, Arc<ModelQueue>) {
    let model = Arc::new(ModelQueue {
        outputs: Mutex::new(outputs.into()),
        inputs: Mutex::new(vec![]),
    });
    let worker = Maintenance {
        store: Store::open(":memory:").await.unwrap(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };
    (worker, model)
}
async fn final_reply(store: &Store, s: &Scope, turn: &str, ordinal: u32) {
    store
        .append(
            s.clone(),
            message(turn, ordinal, Role::Assistant, "好的", true),
        )
        .await
        .unwrap();
}
#[tokio::test]
async fn user_extracts_memory_without_assistant_job_and_summary_is_independent() {
    let (w, model) = worker(vec![("extract_public_memory", Ok(alias()))]).await;
    let s = scope(DEFAULT_PUBLIC_AGENT);
    w.store
        .append(
            s.clone(),
            message("one", 0, Role::User, "宝宝房就是次卧", false),
        )
        .await
        .unwrap();
    let user = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(user.turn.messages.len(), 1);
    final_reply(&w.store, &s, "one", 1).await;
    assert!(w.store.claim_job_kind("memory").await.unwrap().is_none());
    assert!(w.store.claim_job_kind("summary").await.unwrap().is_some());
    let update = w.process(&user).await.unwrap();
    assert!(!update.shared.is_empty());
    w.store.finish_job(user, update).await.unwrap();
    assert!(w.store.claim_job_kind("memory").await.unwrap().is_none());
    assert_eq!(model.inputs.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn noop_user_does_not_reextract_on_assistant_reply() {
    let (w, model) = worker(vec![
        ("extract_public_memory", Ok(json!({"shared":[]}))),
        ("extract_private_memory", Ok(json!({"private":[]}))),
    ]).await;
    let s = scope(DEFAULT_PUBLIC_AGENT);
    let input = message("one", 0, Role::User, "宝宝房就是次卧", false);
    w.store.append(s.clone(), input.clone()).await.unwrap();
    let user = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    let update = w.process(&user).await.unwrap();
    assert!(update.shared.is_empty());
    w.store.finish_job(user, update).await.unwrap();
    final_reply(&w.store, &s, "one", 1).await;
    assert!(w.store.claim_job_kind("memory").await.unwrap().is_none());
    let duplicate = w.store.append(s.clone(), input).await.unwrap();
    assert_eq!(duplicate["duplicate"], true);
    let inputs = model.inputs.lock().unwrap();
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0]["messages"].as_array().unwrap().len(), 1);
}
#[tokio::test]
async fn nonfinal_and_tool_do_not_extract() {
    let (w, _) = worker(vec![]).await;
    let s = scope("uclaw");
    w.store
        .append(s.clone(), message("one", 0, Role::User, "你好", false))
        .await
        .unwrap();
    w.store
        .append(
            s.clone(),
            message("one", 1, Role::Assistant, "处理中", false),
        )
        .await
        .unwrap();
    w.store
        .append(s.clone(), message("one", 2, Role::Tool, "工具结果", false))
        .await
        .unwrap();
    let job = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    let update = w.process(&job).await.unwrap();
    assert!(update.private.is_none());
    w.store.finish_job(job, update).await.unwrap();
    assert!(w.store.claim_job_kind("memory").await.unwrap().is_none());
    assert_eq!(w.store.jobs(s).await.unwrap()["counts"]["done"], 1);
}
#[tokio::test]
async fn rollback_keeps_shared_memory_empty() {
    let (w, _) = worker(vec![("extract_public_memory", Ok(alias()))]).await;
    let s = scope(DEFAULT_PUBLIC_AGENT);
    w.store
        .append(
            s.clone(),
            message("one", 0, Role::User, "宝宝房就是次卧", false),
        )
        .await
        .unwrap();
    let job = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    let mut update = w.process(&job).await.unwrap();
    update.shared[0].expected_revision = 99;
    assert!(w.store.finish_job(job.clone(), update).await.is_err());
    let duplicate = w
        .store
        .append(
            s.clone(),
            message("one", 0, Role::User, "宝宝房就是次卧", false),
        )
        .await
        .unwrap();
    assert_eq!(duplicate["duplicate"], true);
    assert!(w.store.shared(s).await.unwrap().is_empty());
}
#[tokio::test]
async fn owner_fifo_spans_threads_and_other_owners_can_progress() {
    let store = Store::open(":memory:").await.unwrap();
    let a = scope("a");
    let mut b = scope("a");
    b.thread_id = "other-thread".into();
    let mut c = b.clone();
    c.owner_id = "other-owner".into();
    c.home_id = "other-home".into();
    for s in [&a, &b, &c] {
        store
            .append(s.clone(), message("t", 0, Role::User, "你好", false))
            .await
            .unwrap();
    }
    let first = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(first.job.scope, a);
    let next = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(next.job.scope, c);
    assert!(store.claim_job_kind("memory").await.unwrap().is_none());
    store
        .finish_job(first, MaintenanceUpdate::default())
        .await
        .unwrap();
    assert_eq!(
        store
            .claim_job_kind("memory")
            .await
            .unwrap()
            .unwrap()
            .job
            .scope,
        b
    );
}
#[tokio::test]
async fn unmarked_greeting_after_a_recorded_setting_does_not_force_a_model_call() {
    let (w, model) = worker(vec![("extract_public_memory", Ok(alias()))]).await;
    let s = scope(DEFAULT_PUBLIC_AGENT);
    w.store
        .append(
            s.clone(),
            message("one", 0, Role::User, "宝宝房就是次卧", false),
        )
        .await
        .unwrap();
    let j = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    w.store
        .finish_job(j.clone(), w.process(&j).await.unwrap())
        .await
        .unwrap();
    w.store
        .append(s.clone(), message("one", 1, Role::User, "你好", false))
        .await
        .unwrap();
    let j = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    w.store
        .finish_job(j.clone(), w.process(&j).await.unwrap())
        .await
        .unwrap();
    final_reply(&w.store, &s, "one", 2).await;
    assert!(w.store.claim_job_kind("memory").await.unwrap().is_none());
    assert_eq!(model.inputs.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn second_user_message_in_turn_extracts_independently() {
    let text = "以后回复我请简洁一些。";
    let (w, model) = worker(vec![
        ("extract_public_memory", Ok(alias())),
        ("extract_public_memory", Ok(json!({"shared":[{"category":"reply_preferences","operation":"upsert","value":[{"text":text}],"evidence":text}]}))),
    ]).await;
    let s = scope(DEFAULT_PUBLIC_AGENT);
    let mut last_update = MaintenanceUpdate::default();
    for (ordinal, content) in [(0, "宝宝房就是次卧"), (1, text)] {
        w.store
            .append(
                s.clone(),
                message("one", ordinal, Role::User, content, false),
            )
            .await
            .unwrap();
        let j = w.store.claim_job_kind("memory").await.unwrap().unwrap();
        last_update = w.process(&j).await.unwrap();
        w.store.finish_job(j, last_update.clone()).await.unwrap();
    }
    final_reply(&w.store, &s, "one", 2).await;
    assert!(w.store.claim_job_kind("memory").await.unwrap().is_none());
    assert_eq!(last_update.shared[0].category, "reply_preferences");
    assert_eq!(model.inputs.lock().unwrap().len(), 2);
}

async fn note_state(w: &Maintenance, text: &str) -> JobSnapshot {
    let s = scope(DEFAULT_PUBLIC_AGENT);
    w.store
        .append(s.clone(), message("one", 0, Role::User, text, false))
        .await
        .unwrap();
    final_reply(&w.store, &s, "one", 1).await;
    w.store.claim_job_kind("summary").await.unwrap().unwrap()
}
#[tokio::test]
async fn exact_threshold_appends_then_next_pass_compresses_before_refining() {
    let refined = "中文实体".repeat(30);
    let (w, model) = worker(vec![
        (
            "note_refine",
            Ok(json!({"has_value":true,"refined_dialogue":refined})),
        ),
        (
            "note_compress",
            Ok(json!("已有计划涉及苏州北站，出发时间尚未确定。")),
        ),
        (
            "note_refine",
            Ok(json!({"has_value":true,"refined_dialogue":"用户：计划去苏州北站。"})),
        ),
    ])
    .await;
    let mut s = note_state(&w, "计划去苏州北站").await;
    s.summary.text = "a".repeat(WINDOW_BYTES);
    let first = w.process(&s).await.unwrap().summary.unwrap();
    assert!(first.text.len() > WINDOW_BYTES);
    assert!(first.text.len() <= NOTE_STORAGE_BYTES);
    assert_eq!(first.document.compression_count, 0);
    let line = &first.document.refined[0].text;
    assert!(line.ends_with("..."));
    assert!(line.len() <= NOTE_REFINED_BYTES);
    s.summary = first;
    let second = w.process(&s).await.unwrap().summary.unwrap();
    assert_eq!(second.document.compression_count, 1);
    assert!(second.text.starts_with("##已经总结过的对话摘要:\n"));
    assert!(second
        .text
        .contains("\n\n##已经进行的对话精炼:\n用户：计划去苏州北站。"));
    assert!(second.text.len() <= WINDOW_BYTES);
    let inputs = model.inputs.lock().unwrap();
    assert!(inputs[0].get("notes").is_none());
    assert_eq!(inputs[0]["messages"].as_array().unwrap().len(), 2);
    assert!(inputs[1]["notes"].as_str().unwrap().len() > WINDOW_BYTES);
    assert!(inputs[2].get("notes").is_none());
}
#[tokio::test]
async fn compression_failure_keeps_old_notes_and_never_refines_current_turn() {
    for output in [
        Err(Error::Model),
        Ok(json!({"text":"wrong protocol"})),
        Ok(json!("中".repeat(1400))),
        Ok(json!("")),
    ] {
        let (w, model) = worker(vec![("note_compress", output)]).await;
        let mut s = note_state(&w, "计划去苏州北站").await;
        s.summary.text = "a".repeat(WINDOW_BYTES + 1);
        let original = s.summary.text.clone();
        assert!(w.process(&s).await.is_err());
        assert_eq!(s.summary.text, original);
        assert_eq!(model.inputs.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn dead_rows_retire_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("restart.sqlite");
    let s = scope("uclaw");
    let store = Store::open(&path).await.unwrap();
    store
        .append(s.clone(), message("one", 0, Role::User, "记住规则", false))
        .await
        .unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job.job.message_seq, 1);
    assert!(!job.turn.messages[0].memory_extracted);
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute(
        "UPDATE jobs SET state='dead',attempts=3 WHERE id=?1",
        [job.job.id],
    )
    .unwrap();
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS dead_jobs(job_id INTEGER PRIMARY KEY, status TEXT NOT NULL, failed_at_ms INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS maintenance_notifications(id INTEGER PRIMARY KEY, job_id INTEGER NOT NULL);"
    )
    .unwrap();
    c.execute(
        "INSERT INTO dead_jobs(job_id,status,failed_at_ms) VALUES(?1,'pending',0)",
        [job.job.id],
    )
    .unwrap();
    assert!(store
        .retry_job(s.clone(), "memory".into(), "one".into())
        .await
        .is_err());
    drop(store);
    let store = Store::open(&path).await.unwrap();
    assert!(store.claim_job_kind("memory").await.unwrap().is_none());
    let state: String = c
        .query_row("SELECT state FROM jobs WHERE id=?1", [job.job.id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(state, "canceled");
    let dlq_tables: i64 = c
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('dead_jobs','maintenance_notifications')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dlq_tables, 0);
    assert_eq!(
        c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        20
    );
    assert!(c
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .query([])
        .unwrap()
        .next()
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn pure_device_turn_and_its_final_receipt_never_call_memory_model() {
    let (w, _) = worker(vec![]).await;
    let s = scope("uclaw");
    w.store
        .append(
            s.clone(),
            message("device", 0, Role::User, "打开窗帘。", false),
        )
        .await
        .unwrap();
    final_reply(&w.store, &s, "device", 1).await;
    let job = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    let update = w.process(&job).await.unwrap();
    assert!(update.private.is_none());
    w.store.finish_job(job, update).await.unwrap();
    assert!(w.store.claim_job_kind("memory").await.unwrap().is_none());
}

#[tokio::test]
async fn note_compression_succeeds_without_qualifier_post_filter() {
    for text in [
        "项目青溪每日16:30在南区开会，预算500元。",
        "Mom blood pressure 150/95: low-salt meals and weekly monitoring advised.",
    ] {
        let (w, _) = worker(vec![
            ("note_compress", Ok(json!(text))),
            (
                "note_refine",
                Ok(json!({"has_value":false,"refined_dialogue":""})),
            ),
        ])
        .await;
        let mut state =
            note_state(&w, "项目青溪会议在南区，时间16:30，预算500元，尚未完成。").await;
        state.summary.text = "项目青溪会议在南区，时间16:30，预算500元，尚未完成。".repeat(65);
        assert!(state.summary.text.len() > 4096);
        assert!(w.process(&state).await.is_ok());
    }
}

#[tokio::test]
async fn turn_id_manages_multi_message_turns_without_manual_ordinal() {
    let (w, _model) = worker(vec![
        ("extract_private_memory", Ok(json!({"private":[]}))),
        (
            "note_refine",
            Ok(json!({"has_value":true,"refined_dialogue":"用户：周六去苏州北站。助手：已查高铁票。"})),
        ),
    ])
    .await;
    let s = scope(DEFAULT_PUBLIC_AGENT);
    let turn_1 = "run_0195f1e2-7b3c-7000-8000-000000000001";
    let turn_2 = "run_0195f1e2-7b3c-7000-8000-000000000002";
    let u1 = MessageInput {
        message_id: "m-u1".into(),
        turn_id: turn_1.into(),
        ordinal: 0,
        role: Role::User,
        content: "帮我查周六去苏州北站的高铁票".into(),
        lang: "zh-Hans".into(),
    };
    let a1_mid = MessageInput {
        message_id: "m-a1-mid".into(),
        turn_id: turn_1.into(),
        ordinal: 0,
        role: Role::Assistant,
        content: "正在查询列车".into(),
        lang: "zh-Hans".into(),
    };
    let t1 = MessageInput {
        message_id: "m-t1".into(),
        turn_id: turn_1.into(),
        ordinal: 0,
        role: Role::Tool,
        content: "train_search: G7002 09:00".into(),
        lang: "zh-Hans".into(),
    };
    let a1_final = MessageInput {
        message_id: "m-a1-final".into(),
        turn_id: turn_1.into(),
        ordinal: 0,
        role: Role::Assistant,
        content: "已查到周六09:00的G7002次列车。".into(),
        lang: "zh-Hans".into(),
    };
    assert_eq!(w.store.append(s.clone(), u1).await.unwrap()["completed"], false);
    assert_eq!(
        w.store.append(s.clone(), a1_mid).await.unwrap()["completed"],
        true
    );
    assert_eq!(w.store.append(s.clone(), t1).await.unwrap()["completed"], false);
    assert_eq!(
        w.store.append(s.clone(), a1_final).await.unwrap()["completed"],
        true
    );

    let mem_user = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(mem_user.turn.turn_id, turn_1);
    assert_eq!(mem_user.turn.messages.len(), 1);
    assert_eq!(mem_user.turn.messages[0].input.role, Role::User);
    w.store
        .finish_job(mem_user.clone(), w.process(&mem_user).await.unwrap())
        .await
        .unwrap();
    assert!(w.store.claim_job_kind("memory").await.unwrap().is_none());

    let summary_job = w.store.claim_job_kind("summary").await.unwrap().unwrap();
    assert_eq!(summary_job.turn.turn_id, turn_1);
    assert_eq!(summary_job.turn.messages.len(), 4);
    assert_eq!(summary_job.turn.messages[0].input.ordinal, 0);
    assert_eq!(summary_job.turn.messages[1].input.ordinal, 1);
    assert_eq!(summary_job.turn.messages[2].input.ordinal, 2);
    assert_eq!(summary_job.turn.messages[3].input.ordinal, 3);
    w.store
        .finish_job(summary_job.clone(), w.process(&summary_job).await.unwrap())
        .await
        .unwrap();

    w.store
        .append(
            s.clone(),
            MessageInput {
                message_id: "m-u2".into(),
                turn_id: turn_2.into(),
                ordinal: 0,
                role: Role::User,
                content: "好的谢谢".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    w.store
        .append(
            s.clone(),
            MessageInput {
                message_id: "m-a2".into(),
                turn_id: turn_2.into(),
                ordinal: 0,
                role: Role::Assistant,
                content: "不客气".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    let private_recent = w.store.recent(s.clone(), false, 5).await.unwrap();
    assert_eq!(private_recent.len(), 2);
    assert_eq!(private_recent[0].turn_id, turn_1);
    assert_eq!(private_recent[0].messages.len(), 4);
    assert_eq!(private_recent[1].turn_id, turn_2);
    assert_eq!(private_recent[1].messages.len(), 2);
    let public_recent = w.store.recent(s, true, 5).await.unwrap();
    assert_eq!(public_recent.len(), 2);
    assert_eq!(public_recent[0].turn_id, turn_1);
    assert_eq!(public_recent[0].messages.len(), 3);
    assert_eq!(public_recent[1].turn_id, turn_2);
    assert_eq!(public_recent[1].messages.len(), 2);
}
