//! Single bounded blocking executor boundary for the canonical SQLite store.
mod dream;
mod fts;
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

const MAX_JOBS: i64 = 1024;
const MAX_FINISHED_JOBS: i64 = 2048;
const JOB_LEASE_MS: i64 = 300_000;
const MAX_ATTEMPTS: u32 = 3;
const READER_POOL_SIZE: usize = 8;

#[derive(Clone)]
struct ReaderPool {
    conns: Arc<Mutex<Vec<Connection>>>,
    permits: Arc<Semaphore>,
}

impl ReaderPool {
    fn open(path: &Path, size: usize) -> Result<Self> {
        let mut conns = Vec::with_capacity(size);
        for _ in 0..size {
            let conn = Connection::open_with_flags(
                path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.execute_batch(
                "PRAGMA query_only=ON;
                 PRAGMA busy_timeout=5000;
                 PRAGMA temp_store=MEMORY;",
            )?;
            conns.push(conn);
        }
        Ok(Self {
            conns: Arc::new(Mutex::new(conns)),
            permits: Arc::new(Semaphore::new(size)),
        })
    }
}

struct CheckedOutReader {
    conn: Option<Connection>,
    pool: Arc<Mutex<Vec<Connection>>>,
}

impl Drop for CheckedOutReader {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            if let Ok(mut guard) = self.pool.lock() {
                guard.push(conn);
            }
        }
    }
}

#[derive(Clone)]
pub struct Store {
    writer: Arc<Mutex<Connection>>,
    write_slots: Arc<Semaphore>,
    readers: Option<ReaderPool>,
    public_agent_id: Arc<str>,
    dream_enabled: bool,
}
impl Store {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_public_agent(path, DEFAULT_PUBLIC_AGENT).await
    }
    /// Open with the deployment-configured public writer. The legacy `open`
    /// helper keeps synthetic tests deterministic; production always uses this.
    pub async fn open_with_public_agent(
        path: impl AsRef<Path>,
        public_agent_id: impl Into<String>,
    ) -> Result<Self> {
        let public_agent_id: Arc<str> = Arc::from(public_agent_id.into());
        if public_agent_id.is_empty() || public_agent_id.len() > 64 {
            return Err(Error::Invalid("invalid_public_agent"));
        }
        let path = path.as_ref().to_path_buf();
        let connection=tokio::task::spawn_blocking(move || -> Result<(Connection, Option<ReaderPool>)> {
            if path!=Path::new(":memory:") {
                if std::fs::symlink_metadata(&path).is_ok_and(|m|!m.is_file()||m.file_type().is_symlink()) {return Err(Error::Invalid("invalid_database_path"));}
                let file=std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).mode(0o600).open(&path).map_err(|_|Error::Storage)?;
                file.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(|_|Error::Storage)?;
            }
            let conn = Connection::open(&path)?;
            let version:i64=conn.query_row("PRAGMA user_version",[],|r|r.get(0))?;
            if version>13 {return Err(Error::Invalid("unsupported_database_version"));}
            let app_id:i64=conn.query_row("PRAGMA application_id",[],|r|r.get(0))?;
            if version>0&&app_id!=1095978290{return Err(Error::Invalid("foreign_database"));}
            let tables:i64=conn.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",[],|r|r.get(0))?;
            if version==0&&tables>0 {return Err(Error::Invalid("legacy_database_requires_migration"));}
            if version==1 {conn.execute_batch(include_str!("migrations/v2.sql"))?;}
            if version==1 || version==2 {conn.execute_batch(include_str!("migrations/v3.sql"))?; conn.execute_batch("PRAGMA user_version=3; COMMIT;")?;}
            if (1..=3).contains(&version) {conn.execute_batch("BEGIN IMMEDIATE;")?; conn.execute_batch("PRAGMA user_version=4; COMMIT;")?;}
            if (1..=4).contains(&version) {conn.execute_batch("BEGIN IMMEDIATE; ALTER TABLE summaries ADD COLUMN document_json TEXT NOT NULL DEFAULT '{}'; PRAGMA user_version=5; COMMIT;")?;}
            if (1..=5).contains(&version) {
                conn.execute_batch(include_str!("migrations/v6.sql"))?;
                let pending:i64=conn.query_row("SELECT count(*) FROM jobs WHERE state IN ('pending','running')",[],|r|r.get(0))?;
                if pending>MAX_JOBS {return Err(Error::Capacity);}
                conn.execute_batch("COMMIT;")?;
            }
            if (1..=6).contains(&version) {conn.execute_batch(include_str!("migrations/v7.sql"))?;}
            if (1..=7).contains(&version) {conn.execute_batch(include_str!("migrations/v8.sql"))?;}
            if (1..=8).contains(&version) {conn.execute_batch(include_str!("migrations/v9.sql"))?;}
            if (1..=9).contains(&version) {
                conn.execute_batch(include_str!("migrations/v10.sql"))?;
                conn.execute_batch("PRAGMA user_version=10; COMMIT; PRAGMA foreign_keys=ON;")?;
            }
            if (1..=10).contains(&version) {
                conn.execute_batch(include_str!("migrations/v11.sql"))?;
            }
            if (1..=11).contains(&version) {
                conn.execute_batch(include_str!("migrations/v12.sql"))?;
            }
            if (1..=12).contains(&version) {
                conn.execute_batch(include_str!("migrations/v13.sql"))?;
            }
            if (1..=9).contains(&version) {
                maintenance::normalize_capacity(&conn)?;
            }
            conn.execute_batch(include_str!("schema.sql"))?;
            conn.execute_batch(
                "PRAGMA busy_timeout=5000;
                 PRAGMA journal_size_limit=67108864;
                 UPDATE jobs SET state='canceled',lease_until_ms=0 WHERE state='dead';
                 DELETE FROM dead_jobs;
                 DELETE FROM maintenance_notifications;",
            )?;
            let readers = if path != Path::new(":memory:") {
                Some(ReaderPool::open(&path, READER_POOL_SIZE)?)
            } else {
                None
            };
            Ok((conn, readers))
        }).await.map_err(|_|Error::Storage)??;
        let (connection, readers) = connection;
        Ok(Self {
            writer: Arc::new(Mutex::new(connection)),
            write_slots: Arc::new(Semaphore::new(32)),
            readers,
            public_agent_id,
            dream_enabled: true,
        })
    }
    pub fn with_dream_enabled(mut self, enabled: bool) -> Self {
        self.dream_enabled = enabled;
        self
    }
    pub fn dream_enabled(&self) -> bool {
        self.dream_enabled
    }
    pub fn reader_pool_size(&self) -> usize {
        if self.readers.is_some() {
            READER_POOL_SIZE
        } else {
            0
        }
    }
    pub fn is_public_agent(&self, agent_id: &str) -> bool {
        self.public_agent_id.as_ref() == agent_id
    }
    async fn run_write<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = tokio::time::timeout(
            Duration::from_millis(200),
            self.write_slots.clone().acquire_owned(),
        )
        .await
        .map_err(|_| Error::Capacity)?
        .map_err(|_| Error::Storage)?;
        let conn = self.writer.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut conn = conn.lock().map_err(|_| Error::Storage)?;
            op(&mut conn)
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    async fn run_read<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let Some(readers) = &self.readers else {
            return self.run_write(op).await;
        };
        let permit = tokio::time::timeout(
            Duration::from_millis(200),
            readers.permits.clone().acquire_owned(),
        )
        .await
        .map_err(|_| Error::Capacity)?
        .map_err(|_| Error::Storage)?;
        let pool = readers.conns.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let conn = {
                let mut guard = pool.lock().map_err(|_| Error::Storage)?;
                guard.pop().ok_or(Error::Storage)?
            };
            let mut checked_out = CheckedOutReader {
                conn: Some(conn),
                pool,
            };
            op(checked_out.conn.as_mut().ok_or(Error::Storage)?)
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    pub async fn readiness(&self) -> Result<()> {
        self.run_read(|c| {
            c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?;
            Ok(())
        })
        .await
    }
    pub async fn append(&self, scope: Scope, input: MessageInput) -> Result<Value> {
        scope.validate()?;
        input.validate()?;
        let public = self.is_public_agent(&scope.agent_id);
        self.run_write(move |c| writes::append(c, &scope, &input, public))
            .await
    }
    pub async fn recent(&self, scope: Scope, public: bool, limit: usize) -> Result<Vec<Turn>> {
        scope.validate()?;
        if limit == 0 || limit > 100 {
            return Err(Error::Invalid("invalid_limit"));
        }
        self.run_read(move |c| queries::recent(c, &scope, public, limit))
            .await
    }
    pub async fn public_context(&self, scope: Scope) -> Result<(Summary, Vec<Turn>)> {
        scope.validate()?;
        self.run_read(move |c| {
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
        self.run_read(move |c| queries::summary(c, &scope)).await
    }
    pub async fn shared(&self, scope: Scope) -> Result<Vec<SharedCategory>> {
        scope.validate()?;
        self.run_read(move |c| queries::shared(c, &scope)).await
    }
    pub async fn private(&self, scope: Scope) -> Result<MemorySnapshot> {
        scope.validate()?;
        self.run_read(move |c| queries::private(c, &scope)).await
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
        self.run_read(move |c| queries::search(c, &scope, since, until, &keywords, limit))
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
        self.run_read(move |c| {
            let tx = c.transaction()?;
            let result = queries::search_turns(&tx, &scope, &ranges, &keywords, limit)?;
            tx.commit()?;
            Ok(result)
        })
        .await
    }
    pub async fn search_turns_fallback(
        &self,
        scope: Scope,
        ranges: Vec<(Option<i64>, Option<i64>)>,
        terms: Vec<String>,
        limit: usize,
    ) -> Result<Vec<Turn>> {
        scope.validate()?;
        if limit == 0
            || limit > 101
            || ranges.is_empty()
            || ranges.len() > 8
            || terms.len() > 64
            || terms.iter().any(|t| t.is_empty() || t.len() > 128)
            || ranges
                .iter()
                .any(|(a, b)| a.zip(*b).is_some_and(|(a, b)| a >= b))
        {
            return Err(Error::Invalid("invalid_search"));
        }
        self.run_read(move |c| {
            let tx = c.transaction()?;
            let result = queries::search_turns_fts_bm25(&tx, &scope, &ranges, &terms, limit)?;
            tx.commit()?;
            Ok(result)
        })
        .await
    }
    pub async fn enqueue_memory(&self, scope: Scope, turn_id: String) -> Result<Value> {
        scope.validate()?;
        let public = self.is_public_agent(&scope.agent_id);
        self.run_write(move |c| maintenance::enqueue(c, &scope, &turn_id, public))
            .await
    }
    pub async fn retry_job(&self, scope: Scope, kind: String, turn_id: String) -> Result<Value> {
        scope.validate()?;
        if kind != "memory" && kind != "summary" && kind != "dream" {
            return Err(Error::Invalid("invalid_job_kind"));
        }
        if kind == "summary" && !self.is_public_agent(&scope.agent_id) {
            return Err(Error::Forbidden);
        }
        self.run_write(move |c| maintenance::retry(c, &scope, &kind, &turn_id))
            .await
    }
    pub async fn maintenance_notifications(&self, scope: Scope) -> Result<Value> {
        scope.validate()?;
        self.run_read(move |c| review::notifications(c, &scope))
            .await
    }
    pub async fn inspect_dead_job(&self, scope: Scope, id: i64) -> Result<Value> {
        scope.validate()?;
        self.run_read(move |c| review::inspect(c, &scope, id)).await
    }
    pub async fn resolve_dead_job(&self, scope: Scope, decision: ReviewDecision) -> Result<Value> {
        scope.validate()?;
        let public_writer = self.is_public_agent(&scope.agent_id);
        self.run_write(move |c| review::resolve(c, &scope, decision, public_writer))
            .await
    }
    pub async fn purge_owner(&self, scope: Scope) -> Result<()> {
        scope.validate()?;
        self.run_write(move |c| writes::purge_owner(c, &scope))
            .await
    }
    pub async fn claim_job(&self) -> Result<Option<JobSnapshot>> {
        let public_agent_id = self.public_agent_id.clone();
        let dream_enabled = self.dream_enabled;
        self.run_write(move |c| maintenance::claim(c, None, public_agent_id.as_ref(), dream_enabled))
            .await
    }
    pub async fn claim_job_kind(&self, kind: &'static str) -> Result<Option<JobSnapshot>> {
        if !matches!(kind, "memory" | "summary" | "dream") {
            return Err(Error::Invalid("invalid_job_kind"));
        }
        let public_agent_id = self.public_agent_id.clone();
        let dream_enabled = self.dream_enabled;
        self.run_write(move |c| {
            maintenance::claim(c, Some(kind), public_agent_id.as_ref(), dream_enabled)
        })
        .await
    }
    pub async fn finish_job(&self, snapshot: JobSnapshot, update: MaintenanceUpdate) -> Result<()> {
        let public_agent_id = self.public_agent_id.clone();
        let dream_enabled = self.dream_enabled;
        self.run_write(move |c| {
            maintenance::finish(
                c,
                &snapshot,
                update,
                public_agent_id.as_ref(),
                dream_enabled,
            )
        })
        .await
    }
    pub async fn release_job(&self, job: Job) -> Result<()> {
        self.run_write(move |c| maintenance::release(c, &job)).await
    }
    pub async fn fail_job(&self, job: Job, code: &str) -> Result<()> {
        // Persist only stable snake_case error codes, never provider errors or model text.
        let stable = if !code.is_empty()
            && code.len() <= 64
            && code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            code.to_owned()
        } else {
            "maintenance_failed".to_owned()
        };
        self.run_write(move |c| maintenance::fail(c, &job, &stable))
            .await
    }
    pub async fn touch(&self, scope: Scope, ids: Vec<String>) -> Result<()> {
        scope.validate()?;
        if ids.len() > 5 {
            return Err(Error::Invalid("too_many_memory_ids"));
        }
        self.run_write(move |c| {
            let tx = c.transaction()?;
            let mut snapshot = queries::private(&tx, &scope)?;
            let now = now_ms();
            for m in &mut snapshot.entries {
                if ids.contains(&m.id) {
                    m.last_accessed_at_ms = now;
                    m.usage.last_recalled_at_ms = Some(now);
                    m.usage.recall_count = m.usage.recall_count.saturating_add(1);
                    m.usage.access_count = m.usage.access_count.max(1).saturating_add(1);
                    tx.execute("UPDATE private_memories SET last_accessed_at_ms=?1,usage_json=?2 WHERE owner_id=?3 AND home_id=?4 AND agent_id=?5 AND id=?6",params![now,serde_json::to_string(&m.usage)?,scope.owner_id,scope.home_id,scope.agent_id,m.id])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn delete_thread(&self, scope: Scope) -> Result<()> {
        scope.validate()?;
        self.run_write(move |c| writes::delete_thread(c, &scope))
            .await
    }
    pub async fn clear_memory(&self, scope: Scope, shared: bool) -> Result<()> {
        scope.validate()?;
        let public_agent_id = self.public_agent_id.clone();
        self.run_write(move |c| writes::clear_memory(c, &scope, shared, public_agent_id.as_ref()))
            .await
    }
    pub async fn jobs(&self, scope: Scope) -> Result<Value> {
        scope.validate()?;
        self.run_read(move |c| queries::jobs(c, &scope)).await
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
fn kind_str(_: &MemoryKind) -> &'static str {
    "memory"
}
