//! Current message-event FIFO and pre-append note contracts.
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
fn message(turn: &str, ordinal: u32, role: Role, text: &str, final_message: bool) -> MessageInput {
    MessageInput {
        message_id: format!("{turn}-{ordinal}"),
        turn_id: turn.into(),
        ordinal,
        role,
        content: text.into(),
        lang: "zh-Hans".into(),
        final_message,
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
async fn user_commits_before_assistant_checks_marker_and_summary_is_independent() {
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
    assert!(update.memory_extracted);
    w.store.finish_job(user, update).await.unwrap();
    let final_job = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    assert!(final_job.turn.messages[0].memory_extracted);
    let update = w.process(&final_job).await.unwrap();
    assert!(!update.memory_extracted);
    assert!(update.shared.is_empty());
    w.store.finish_job(final_job, update).await.unwrap();
    assert_eq!(model.inputs.lock().unwrap().len(), 1);
    assert!(w.store.recent(s, false, 2).await.unwrap()[0].messages[0].memory_extracted);
}
#[tokio::test]
async fn noop_user_is_unmarked_and_final_turn_extracts_once() {
    let (w, model) = worker(vec![
        ("extract_public_memory", Ok(json!({"shared":[]}))),
        ("extract_public_memory", Ok(alias())),
    ])
    .await;
    let s = scope(DEFAULT_PUBLIC_AGENT);
    let input = message("one", 0, Role::User, "宝宝房就是次卧", false);
    w.store.append(s.clone(), input.clone()).await.unwrap();
    let user = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    let update = w.process(&user).await.unwrap();
    assert!(!update.memory_extracted);
    w.store.finish_job(user, update).await.unwrap();
    final_reply(&w.store, &s, "one", 1).await;
    let final_job = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    assert!(!final_job.turn.messages[0].memory_extracted);
    let update = w.process(&final_job).await.unwrap();
    assert!(update.memory_extracted);
    w.store.finish_job(final_job, update).await.unwrap();
    let duplicate = w.store.append(s.clone(), input).await.unwrap();
    assert_eq!(duplicate["memory_extracted"], true);
    assert!(w.store.claim_job_kind("memory").await.unwrap().is_none());
    let inputs = model.inputs.lock().unwrap();
    assert_eq!(inputs[0]["messages"].as_array().unwrap().len(), 1);
    assert_eq!(inputs[1]["messages"].as_array().unwrap().len(), 2);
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
    for _ in 0..2 {
        let job = w.store.claim_job_kind("memory").await.unwrap().unwrap();
        let update = w.process(&job).await.unwrap();
        assert!(!update.memory_extracted);
        w.store.finish_job(job, update).await.unwrap();
    }
    assert!(w.store.claim_job_kind("memory").await.unwrap().is_none());
    assert_eq!(w.store.jobs(s).await.unwrap()["counts"]["done"], 2);
}
#[tokio::test]
async fn no_memory_and_rollback_never_mark_the_user() {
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
    assert_eq!(duplicate["memory_extracted"], false);
    assert!(w.store.shared(s).await.unwrap().is_empty());
    assert!(w
        .store
        .finish_job(
            job,
            MaintenanceUpdate {
                memory_extracted: true,
                ..Default::default()
            }
        )
        .await
        .is_err());
}
#[tokio::test]
async fn owner_fifo_spans_threads_and_other_owners_can_progress() {
    let store = Store::open(":memory:").await.unwrap();
    let a = scope("a");
    let mut b = scope("a");
    b.thread_id = "other-thread".into();
    let mut c = b.clone();
    c.owner_id = "other-owner".into();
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
    let j = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(j.turn.messages.len(), 2);
    assert!(!j.turn.messages[0].memory_extracted);
    let update = w.process(&j).await.unwrap();
    assert!(!update.memory_extracted);
    assert!(update.shared.is_empty());
    assert_eq!(model.inputs.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn final_turn_still_processes_an_unmarked_eligible_user_setting() {
    let text = "以后回复我请简洁一些。";
    let (w, model) = worker(vec![
        ("extract_public_memory", Ok(alias())),
        ("extract_public_memory", Ok(json!({"shared":[]}))),
        ("extract_public_memory", Ok(json!({"shared":[{"category":"reply_preferences","operation":"upsert","value":[{"text":text}],"evidence":text}]}))),
    ]).await;
    let s = scope(DEFAULT_PUBLIC_AGENT);
    for (ordinal, content) in [(0, "宝宝房就是次卧"), (1, text)] {
        w.store
            .append(
                s.clone(),
                message("one", ordinal, Role::User, content, false),
            )
            .await
            .unwrap();
        let j = w.store.claim_job_kind("memory").await.unwrap().unwrap();
        w.store
            .finish_job(j.clone(), w.process(&j).await.unwrap())
            .await
            .unwrap();
    }
    final_reply(&w.store, &s, "one", 2).await;
    let j = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(j.turn.messages.len(), 2);
    assert!(!j.turn.messages[0].memory_extracted);
    let update = w.process(&j).await.unwrap();
    assert!(update.memory_extracted);
    assert_eq!(update.shared[0].category, "reply_preferences");
    assert_eq!(model.inputs.lock().unwrap().len(), 3);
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
async fn legacy_dead_rows_retire_on_restart_and_schema_five_migrates_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("migration.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(include_str!("../evaluation/schema_v5.sql"))
            .unwrap();
        c.execute_batch("INSERT INTO owner_state(owner_id,home_id) VALUES('owner','home'); INSERT INTO private_state(owner_id,home_id,agent_id) VALUES('owner','home','uclaw'); INSERT INTO turns(owner_id,home_id,thread_id,agent_id,turn_id,created_at_ms,last_seq,next_ordinal) VALUES('owner','home','thread','uclaw','one',1,1,1); INSERT INTO private_messages(seq,owner_id,home_id,thread_id,agent_id,turn_id,message_id,ordinal,role,content,content_folded,final_message,created_at_ms) VALUES(1,'owner','home','thread','uclaw','one','one-0',0,'user','记住规则','记住规则',0,1);").unwrap();
    }
    let s = scope("uclaw");
    let store = Store::open(&path).await.unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job.job.message_seq, 1);
    assert!(!job.turn.messages[0].memory_extracted);
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute(
        "UPDATE jobs SET state='dead',attempts=3 WHERE id=?1",
        [job.job.id],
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
    assert_eq!(
        c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        13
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
    for _ in 0..2 {
        let job = w.store.claim_job_kind("memory").await.unwrap().unwrap();
        let update = w.process(&job).await.unwrap();
        assert!(!update.memory_extracted);
        w.store.finish_job(job, update).await.unwrap();
    }
}

#[tokio::test]
async fn note_compression_cannot_invent_a_recurrence_or_completion_status() {
    for text in [
        "项目青溪每日16:30在南区开会，预算500元。",
        "项目青溪已经完成，会议在南区。",
    ] {
        let (w, _) = worker(vec![("note_compress", Ok(json!(text)))]).await;
        let mut state =
            note_state(&w, "项目青溪会议在南区，时间16:30，预算500元，尚未完成。").await;
        state.summary.text = "项目青溪会议在南区，时间16:30，预算500元，尚未完成。".repeat(65);
        assert!(state.summary.text.len() > 4096);
        assert!(w.process(&state).await.is_err());
    }
}

#[tokio::test]
async fn user_tool_assistant_boundaries_work_without_ordinal_or_final_message() {
    let (w, _model) = worker(vec![(
        "note_refine",
        Ok(json!({"has_value":true,"refined_dialogue":"用户：周六去苏州北站。助手：已查高铁票。"})),
    )])
    .await;
    let s = scope(DEFAULT_PUBLIC_AGENT);
    let u1 = MessageInput {
        message_id: "m-u1".into(),
        turn_id: "shared-tid".into(),
        ordinal: 0,
        role: Role::User,
        content: "帮我查周六去苏州北站的高铁票".into(),
        lang: "zh-Hans".into(),
        final_message: false,
    };
    let t1 = MessageInput {
        message_id: "m-t1".into(),
        turn_id: "shared-tid".into(),
        ordinal: 0,
        role: Role::Tool,
        content: "train_search: G7002 09:00".into(),
        lang: "zh-Hans".into(),
        final_message: false,
    };
    let a1 = MessageInput {
        message_id: "m-a1".into(),
        turn_id: "shared-tid".into(),
        ordinal: 0,
        role: Role::Assistant,
        content: "已查到周六09:00的G7002次列车。".into(),
        lang: "zh-Hans".into(),
        final_message: false,
    };
    let r_u1 = w.store.append(s.clone(), u1).await.unwrap();
    assert_eq!(r_u1["completed"], false);
    let r_t1 = w.store.append(s.clone(), t1).await.unwrap();
    assert_eq!(r_t1["completed"], false);
    assert!(w.store.claim_job_kind("summary").await.unwrap().is_none());
    let r_a1 = w.store.append(s.clone(), a1).await.unwrap();
    assert_eq!(r_a1["completed"], true);

    // User memory job sees only the single user message; Assistant memory & summary jobs see [User, Tool, Assistant].
    let mem_user = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(mem_user.turn.messages.len(), 1);
    assert_eq!(mem_user.turn.messages[0].input.role, Role::User);
    w.store
        .finish_job(mem_user.clone(), w.process(&mem_user).await.unwrap())
        .await
        .unwrap();

    let mem_assistant = w.store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(mem_assistant.turn.messages.len(), 3);
    assert_eq!(mem_assistant.turn.messages[0].input.role, Role::User);
    assert_eq!(mem_assistant.turn.messages[1].input.role, Role::Tool);
    assert_eq!(mem_assistant.turn.messages[2].input.role, Role::Assistant);
    w.store
        .finish_job(
            mem_assistant.clone(),
            w.process(&mem_assistant).await.unwrap(),
        )
        .await
        .unwrap();

    let summary_job = w.store.claim_job_kind("summary").await.unwrap().unwrap();
    assert_eq!(summary_job.turn.messages.len(), 3);
    assert_eq!(summary_job.turn.messages[0].input.role, Role::User);
    assert_eq!(summary_job.turn.messages[1].input.role, Role::Tool);
    assert_eq!(summary_job.turn.messages[2].input.role, Role::Assistant);
    w.store
        .finish_job(summary_job.clone(), w.process(&summary_job).await.unwrap())
        .await
        .unwrap();

    // Second turn with reused turn_id, ordinal=0, final_message=false forms a clean 2-message turn.
    w.store
        .append(
            s.clone(),
            MessageInput {
                message_id: "m-u2".into(),
                turn_id: "shared-tid".into(),
                ordinal: 0,
                role: Role::User,
                content: "好的谢谢".into(),
                lang: "zh-Hans".into(),
                final_message: false,
            },
        )
        .await
        .unwrap();
    w.store
        .append(
            s.clone(),
            MessageInput {
                message_id: "m-a2".into(),
                turn_id: "shared-tid".into(),
                ordinal: 0,
                role: Role::Assistant,
                content: "不客气".into(),
                lang: "zh-Hans".into(),
                final_message: false,
            },
        )
        .await
        .unwrap();
    let private_recent = w.store.recent(s.clone(), false, 5).await.unwrap();
    assert_eq!(private_recent.len(), 2);
    assert_eq!(private_recent[0].messages.len(), 3);
    assert_eq!(private_recent[1].messages.len(), 2);
    let public_recent = w.store.recent(s, true, 5).await.unwrap();
    assert_eq!(public_recent.len(), 2);
    assert_eq!(public_recent[0].messages.len(), 2);
    assert_eq!(public_recent[1].messages.len(), 2);
}
