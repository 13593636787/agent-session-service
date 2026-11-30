//! Single bounded blocking executor boundary for the canonical SQLite store.
mod dream;
mod maintenance;
mod queries;
mod review;
mod scheduling;
pub use review::{ReviewAction, ReviewDecision};
mod writes;

use crate::{
    contract::*,
    error::{Error, Result},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

const MAX_MESSAGES: i64 = 100_000;
const MAX_JOBS: i64 = 1024;
const MAX_FINISHED_JOBS: i64 = 2048;
const JOB_LEASE_MS: i64 = 300_000;
const MAX_ATTEMPTS: u32 = 3;

#[derive(Clone)]
pub struct Store {
    connection: Arc<Mutex<Connection>>,
    slots: Arc<Semaphore>,
}
impl Store {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let connection=tokio::task::spawn_blocking(move || -> Result<Connection> {
            if path!=Path::new(":memory:") {
                if std::fs::symlink_metadata(&path).is_ok_and(|m|!m.is_file()||m.file_type().is_symlink()) {return Err(Error::Invalid("invalid_database_path"));}
                let file=std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).mode(0o600).open(&path).map_err(|_|Error::Storage)?;
                file.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(|_|Error::Storage)?;
            }
            let conn=Connection::open(path)?;
            let version:i64=conn.query_row("PRAGMA user_version",[],|r|r.get(0))?;
            if version>9 {return Err(Error::Invalid("unsupported_database_version"));}
            let app_id:i64=conn.query_row("PRAGMA application_id",[],|r|r.get(0))?;
            if version>0&&app_id!=1095978290{return Err(Error::Invalid("foreign_database"));}
            let tables:i64=conn.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",[],|r|r.get(0))?;
            if version==0&&tables>0 {return Err(Error::Invalid("legacy_database_requires_migration"));}
            if version==1 {conn.execute_batch(include_str!("migrations/v2.sql"))?;}
            if version==1 || version==2 {conn.execute_batch(include_str!("migrations/v3.sql"))?; maintenance::normalize_legacy(&conn)?; conn.execute_batch("PRAGMA user_version=3; COMMIT;")?;}
            if (1..=3).contains(&version) {conn.execute_batch("BEGIN IMMEDIATE;")?; maintenance::normalize_capacity(&conn)?; conn.execute_batch("PRAGMA user_version=4; COMMIT;")?;}
            if (1..=4).contains(&version) {conn.execute_batch("BEGIN IMMEDIATE; ALTER TABLE summaries ADD COLUMN document_json TEXT NOT NULL DEFAULT '{}'; PRAGMA user_version=5; COMMIT;")?;}
            if (1..=5).contains(&version) {
                conn.execute_batch(include_str!("migrations/v6.sql"))?;
                let pending:i64=conn.query_row("SELECT count(*) FROM jobs WHERE state IN ('pending','running','dead')",[],|r|r.get(0))?;
                if pending>MAX_JOBS {return Err(Error::Capacity);}
                conn.execute_batch("COMMIT;")?;
            }
            if (1..=6).contains(&version) {conn.execute_batch(include_str!("migrations/v7.sql"))?;}
            if (1..=7).contains(&version) {conn.execute_batch(include_str!("migrations/v8.sql"))?;}
            if (1..=8).contains(&version) {conn.execute_batch(include_str!("migrations/v9.sql"))?;}
            conn.execute_batch(include_str!("schema.sql"))?;
            Ok(conn)
        }).await.map_err(|_|Error::Storage)??;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            slots: Arc::new(Semaphore::new(32)),
        })
    }
    async fn run<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = tokio::time::timeout(
            Duration::from_millis(200),
            self.slots.clone().acquire_owned(),
        )
        .await
        .map_err(|_| Error::Capacity)?
        .map_err(|_| Error::Storage)?;
        let conn = self.connection.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut conn = conn.lock().map_err(|_| Error::Storage)?;
            op(&mut conn)
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    pub async fn readiness(&self) -> Result<()> {
        self.run(|c| {
            c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?;
            Ok(())
        })
        .await
    }
    pub async fn append(&self, scope: Scope, input: MessageInput) -> Result<Value> {
        scope.validate()?;
        input.validate()?;
        self.run(move |c| writes::append(c, &scope, &input)).await
    }
    pub async fn recent(&self, scope: Scope, public: bool, limit: usize) -> Result<Vec<Turn>> {
        scope.validate()?;
        if limit == 0 || limit > 100 {
            return Err(Error::Invalid("invalid_limit"));
        }
        self.run(move |c| queries::recent(c, &scope, public, limit))
            .await
    }
    pub async fn public_context(&self, scope: Scope) -> Result<(Summary, Vec<Turn>)> {
        scope.validate()?;
        self.run(move |c| {
            let tx = c.transaction()?;
            let summary = queries::summary(&tx, &scope)?;
            let turns = queries::recent(&tx, &scope, true, 2)?;
            tx.commit()?;
            Ok((summary, turns))
        })
        .await
    }
    pub async fn summary(&self, scope: Scope) -> Result<Summary> {
        scope.validate()?;
        self.run(move |c| queries::summary(c, &scope)).await
    }
    pub async fn shared(&self, scope: Scope) -> Result<Vec<SharedCategory>> {
        scope.validate()?;
        self.run(move |c| queries::shared(c, &scope)).await
    }
    pub async fn private(&self, scope: Scope) -> Result<MemorySnapshot> {
        scope.validate()?;
        self.run(move |c| queries::private(c, &scope)).await
    }
    pub async fn search(
        &self,
        scope: Scope,
        since: Option<i64>,
        until: Option<i64>,
        keywords: Vec<String>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        scope.validate()?;
        if limit == 0
            || limit > 100
            || keywords.len() > 8
            || keywords.iter().any(|s| s.is_empty() || s.len() > 128)
            || (since.is_none() && until.is_none() && keywords.is_empty())
            || since.zip(until).is_some_and(|(a, b)| a >= b)
        {
            return Err(Error::Invalid("invalid_search"));
        }
        self.run(move |c| queries::search(c, &scope, since, until, &keywords, limit))
            .await
    }
    pub async fn search_turns(
        &self,
        scope: Scope,
        ranges: Vec<(Option<i64>, Option<i64>)>,
        keywords: Vec<Vec<String>>,
        limit: usize,
    ) -> Result<Vec<Turn>> {
        scope.validate()?;
        if limit == 0
            || limit > 101
            || ranges.is_empty()
            || ranges.len() > 8
            || keywords.len() > 8
            || keywords.iter().any(|group| {
                group.is_empty()
                    || group.len() > 2
                    || group.iter().any(|term| term.is_empty() || term.len() > 128)
            })
            || ranges
                .iter()
                .any(|(a, b)| a.zip(*b).is_some_and(|(a, b)| a >= b))
            || (keywords.is_empty() && ranges.iter().any(|(a, b)| a.is_none() && b.is_none()))
        {
            return Err(Error::Invalid("invalid_search"));
        }
        self.run(move |c| {
            let tx = c.transaction()?;
            let result = queries::search_turns(&tx, &scope, &ranges, &keywords, limit)?;
            tx.commit()?;
            Ok(result)
        })
        .await
    }
    pub async fn enqueue_memory(&self, scope: Scope, turn_id: String) -> Result<Value> {
        scope.validate()?;
        self.run(move |c| maintenance::enqueue(c, &scope, &turn_id))
            .await
    }
    pub async fn retry_job(&self, scope: Scope, kind: String, turn_id: String) -> Result<Value> {
        scope.validate()?;
        if kind != "memory" && kind != "summary" {
            return Err(Error::Invalid("invalid_job_kind"));
        }
        if kind == "summary" && scope.agent_id != MASTER_AGENT {
            return Err(Error::Forbidden);
        }
        self.run(move |c| maintenance::retry(c, &scope, &kind, &turn_id))
            .await
    }
    pub async fn maintenance_notifications(&self, scope: Scope) -> Result<Value> {
        scope.validate()?;
        self.run(move |c| review::notifications(c, &scope)).await
    }
    pub async fn inspect_dead_job(&self, scope: Scope, id: i64) -> Result<Value> {
        scope.validate()?;
        self.run(move |c| review::inspect(c, &scope, id)).await
    }
    pub async fn resolve_dead_job(&self, scope: Scope, decision: ReviewDecision) -> Result<Value> {
        scope.validate()?;
        self.run(move |c| review::resolve(c, &scope, decision))
            .await
    }
    pub async fn purge_owner(&self, scope: Scope) -> Result<()> {
        scope.validate()?;
        self.run(move |c| writes::purge_owner(c, &scope)).await
    }
    pub async fn claim_job(&self) -> Result<Option<JobSnapshot>> {
        self.run(|c| maintenance::claim(c, None)).await
    }
    pub async fn claim_job_kind(&self, kind: &'static str) -> Result<Option<JobSnapshot>> {
        if !matches!(kind, "memory" | "summary") {
            return Err(Error::Invalid("invalid_job_kind"));
        }
        self.run(move |c| maintenance::claim(c, Some(kind))).await
    }
    pub async fn finish_job(&self, snapshot: JobSnapshot, update: MaintenanceUpdate) -> Result<()> {
        self.run(move |c| maintenance::finish(c, &snapshot, update))
            .await
    }
    pub async fn fail_job(&self, job: Job, code: &str) -> Result<()> {
        // Persist only stable classifications, never provider errors or model text.
        let code = match code {
            "deadline_exceeded" => "deadline_exceeded",
            "invalid_model_output" => "invalid_model_output",
            "revision_conflict" => "revision_conflict",
            "stale_dead_replay_requires_review" => "stale_dead_replay_requires_review",
            _ => "maintenance_failed",
        };
        self.run(move |c| maintenance::fail(c, &job, code)).await
    }
    pub async fn touch(&self, scope: Scope, ids: Vec<String>) -> Result<()> {
        scope.validate()?;
        if ids.len() > 5 {
            return Err(Error::Invalid("too_many_memory_ids"));
        }
        self.run(move|c|{
            let tx=c.transaction()?;
            let mut snapshot=queries::private(&tx,&scope)?;
            let original_ids=snapshot.entries.iter().map(|m|m.id.clone()).collect::<Vec<_>>();
            let now=now_ms();
            let before=snapshot.clone();
            let mut promoted=false;
            for m in &mut snapshot.entries {
                if ids.contains(&m.id) && m.superseded_by.is_none() && m.tier!=MemoryTier::Profile {
                    m.last_accessed_at_ms=now;
                    m.usage.last_recalled_at_ms=Some(now);
                    m.usage.recall_count=m.usage.recall_count.saturating_add(1);
                    m.usage.access_count=m.usage.access_count.max(1).saturating_add(1);
                    if m.tier==MemoryTier::Outdated && m.text.len()<ACTIVE_MEMORY_BYTES {
                        m.tier=MemoryTier::Active;
                        m.usage.last_promoted_at_ms=Some(now);
                        m.usage.promotion_count=m.usage.promotion_count.saturating_add(1);
                        m.usage.cold_since_ms=None;
                        promoted=true;
                    }
                }
            }
            crate::lifecycle::enforce_capacity(&mut snapshot);
            crate::tiering::reconcile_promotions(&before, &mut snapshot);
            for id in original_ids {if !snapshot.entries.iter().any(|m|m.id==id){tx.execute("DELETE FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id=?4",params![scope.owner_id,scope.home_id,scope.agent_id,id])?;}}
            for m in snapshot.entries {
                tx.execute("UPDATE private_memories SET tier=?1,last_accessed_at_ms=?2,usage_json=?3 WHERE owner_id=?4 AND home_id=?5 AND agent_id=?6 AND id=?7",params![tier_str(&m.tier),m.last_accessed_at_ms,serde_json::to_string(&m.usage)?,scope.owner_id,scope.home_id,scope.agent_id,m.id])?;
            }
            if promoted {tx.execute("UPDATE private_state SET revision=revision+1 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",params![scope.owner_id,scope.home_id,scope.agent_id])?;}
            tx.commit()?;Ok(())
        }).await
    }

    pub async fn delete_thread(&self, scope: Scope) -> Result<()> {
        scope.validate()?;
        self.run(move |c| writes::delete_thread(c, &scope)).await
    }
    pub async fn clear_memory(&self, scope: Scope, shared: bool) -> Result<()> {
        scope.validate()?;
        self.run(move |c| writes::clear_memory(c, &scope, shared))
            .await
    }
    pub async fn jobs(&self, scope: Scope) -> Result<Value> {
        scope.validate()?;
        self.run(move |c| queries::jobs(c, &scope)).await
    }
}
fn ensure_owner(c: &Connection, s: &Scope) -> Result<()> {
    let owner_exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM owner_state WHERE owner_id=?1 AND home_id=?2)",
        params![s.owner_id, s.home_id],
        |r| r.get(0),
    )?;
    if !owner_exists {
        let count: i64 = c.query_row("SELECT count(*) FROM owner_state", [], |r| r.get(0))?;
        if count >= 10000 {
            return Err(Error::Capacity);
        }
    }
    let private_exists:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM private_state WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3)",params![s.owner_id,s.home_id,s.agent_id],|r|r.get(0))?;
    if !private_exists {
        let count: i64 = c.query_row("SELECT count(*) FROM private_state", [], |r| r.get(0))?;
        if count >= 20000 {
            return Err(Error::Capacity);
        }
    }
    c.execute(
        "INSERT OR IGNORE INTO owner_state(owner_id,home_id) VALUES(?1,?2)",
        params![s.owner_id, s.home_id],
    )?;
    c.execute(
        "INSERT OR IGNORE INTO private_state(owner_id,home_id,agent_id) VALUES(?1,?2,?3)",
        params![s.owner_id, s.home_id, s.agent_id],
    )?;
    Ok(())
}
fn generation(c: &Connection, s: &Scope) -> Result<i64> {
    Ok(c.query_row(
        "SELECT generation FROM owner_state WHERE owner_id=?1 AND home_id=?2",
        params![s.owner_id, s.home_id],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or(0))
}
fn role_str(role: &Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}
fn tier_str(tier: &MemoryTier) -> &'static str {
    match tier {
        MemoryTier::Profile => "profile",
        MemoryTier::Active => "active",
        MemoryTier::Outdated => "outdated",
    }
}
