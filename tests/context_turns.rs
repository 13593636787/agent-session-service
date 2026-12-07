use agent_session_service::{
    contract::*,
    error::Result,
    model::Model,
    recall::{Recall, RecallConfig},
    store::Store,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
struct Search;
#[async_trait]
impl Model for Search {
    async fn complete(&self, _: &str, _: Value, _: Duration) -> Result<Value> {
        Ok(json!({"date_term":[],"keywords":["古镇"]}))
    }
}
fn scope() -> Scope {
    Scope {
        owner_id: "owner".into(),
        home_id: "home".into(),
        thread_id: "thread".into(),
        agent_id: "master-agent".into(),
    }
}
async fn chain(db: &Store, id: &str) {
    for (i, (role, text)) in [
        (Role::User, "查询古镇行程"),
        (Role::Assistant, "查询中"),
        (Role::Tool, "找到古镇记录"),
        (Role::Assistant, "周六出发"),
    ]
    .into_iter()
    .enumerate()
    {
        db.append(
            scope(),
            MessageInput {
                message_id: format!("{id}-{i}"),
                turn_id: id.into(),
                ordinal: i as u32,
                role,
                content: text.into(),
                lang: "zh-Hans".into(),
                final_message: i == 3,
            },
        )
        .await
        .unwrap();
    }
}
#[tokio::test]
async fn tools_roundtrip_privately_but_public_context_does_not_expose_them() {
    let db = Store::open(":memory:").await.unwrap();
    chain(&db, "a").await;
    let private = db.recent(scope(), false, 2).await.unwrap();
    assert_eq!(private[0].messages.len(), 4);
    assert_eq!(private[0].messages[2].input.role, Role::Tool);
    let public = db.public_context(scope()).await.unwrap();
    assert_eq!(public.1[0].messages.len(), 3);
    let mut input = private[0].messages[2].input.clone();
    input.message_id = "bad".into();
    input.final_message = true;
    assert!(input.validate().is_err());
}
#[tokio::test]
async fn recent_count_and_search_whole_turns_obey_content_bytes_and_chronology() {
    let db = Store::open(":memory:").await.unwrap();
    for i in 0..12 {
        chain(&db, &format!("t{i}")).await;
    }
    let recall = Recall::new(db, Arc::new(Search), RecallConfig::default()).unwrap();
    let recent = recall.private_recent(scope(), 5).await.unwrap();
    assert_eq!(recent["recent_turns"].as_array().unwrap().len(), 5);
    let got = recall
        .search_private_context(scope(), "古镇", 10, 4096)
        .await
        .unwrap();
    assert_eq!(got["turn_count"], 10);
    let turns = got["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 10);
    assert_eq!(turns[0]["turn_id"], "t2");
    assert_eq!(turns[9]["turn_id"], "t11");
    assert_eq!(turns[0]["messages"].as_array().unwrap().len(), 4);
    assert!(
        chrono::DateTime::parse_from_rfc3339(turns[0]["create_time"].as_str().unwrap()).is_ok()
    );
    assert_eq!(got["messages"].as_array().unwrap().len(), 40);
    assert_eq!(got["messages"][0]["turn_id"], "t2");
    assert_eq!(got["messages"][39]["turn_id"], "t11");
    let size = got["messages"].as_array().unwrap()[..4]
        .iter()
        .map(|m| m["content"].as_str().unwrap().len())
        .sum::<usize>();
    let one = recall
        .search_private_context(scope(), "古镇", 10, size)
        .await
        .unwrap();
    assert_eq!(one["turn_count"], 1);
    assert_eq!(one["content_bytes"], size);
    assert_eq!(one["messages"][0]["turn_id"], "t11");
    assert_eq!(one["truncated"], true);
    let none = recall
        .search_private_context(scope(), "古镇", 10, size - 1)
        .await
        .unwrap();
    assert_eq!(none["turn_count"], 0);
    assert_eq!(none["content_bytes"], 0);
    assert_eq!(none["limit_reason"], "max_bytes");
    assert!(recall.private_recent(scope(), 0).await.is_err());
    assert!(recall
        .search_private_context(scope(), "古镇", 0, 4096)
        .await
        .is_err());
}
