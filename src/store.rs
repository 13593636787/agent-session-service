mod dream;
mod fts;
mod maintenance;
mod migrate;
mod queries;
mod scheduling;
pub mod entries;
pub mod memory_crud;
pub mod threads;
mod writes;

use crate::{
    contract::*,
    error::{Error, Result},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tokio::sync::{Notify, Semaphore};

const MAX_JOBS: i64 = 1024;
const MAX_FINISHED_JOBS: i64 = 2048;
const JOB_LEASE_MS: i64 = 300_000;
pub(crate) const MAX_ATTEMPTS: u32 = 3;
const READER_POOL_SIZE: usize = 8;
const TOUCH_FLUSH_INTERVAL_MS: u64 = 150;
const TOUCH_FLUSH_IMMEDIATE_BATCH: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TouchKey {
    owner_id: String,
    home_id: String,
    agent_id: String,
    memory_id: String,
    expected_row_revision: Option<i64>,
}

pub(crate) const MAX_RECALL_TOUCH_BATCH: usize = 16;
pub(crate) const DEGRADED_REINFORCE_COOLDOWN_MS: i64 = 6 * 3_600_000;

fn opt_max_i64(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct TouchDelta {
    pub(crate) recall_delta: u64,
    pub(crate) direct_access_delta: u64,
    pub(crate) direct_access_ts: Option<i64>,
    pub(crate) cooled_reinforce_ts: Option<i64>,
}

impl TouchDelta {
    pub(crate) fn single(now: i64, reinforce_score: bool) -> Self {
        Self::single_for_mode(now, reinforce_score, false)
    }

    pub(crate) fn single_for_mode(now: i64, reinforce_score: bool, degraded_cooled: bool) -> Self {
        if !reinforce_score {
            Self {
                recall_delta: 1,
                direct_access_delta: 0,
                direct_access_ts: None,
                cooled_reinforce_ts: None,
            }
        } else if degraded_cooled {
            Self {
                recall_delta: 1,
                direct_access_delta: 0,
                direct_access_ts: None,
                cooled_reinforce_ts: Some(now),
            }
        } else {
            Self {
                recall_delta: 1,
                direct_access_delta: 1,
                direct_access_ts: Some(now),
                cooled_reinforce_ts: None,
            }
        }
    }

    fn merge(&mut self, other: Self) {
        self.recall_delta = self.recall_delta.saturating_add(other.recall_delta);
        self.direct_access_delta = self
            .direct_access_delta
            .saturating_add(other.direct_access_delta);
        self.direct_access_ts = opt_max_i64(self.direct_access_ts, other.direct_access_ts);
        self.cooled_reinforce_ts =
            opt_max_i64(self.cooled_reinforce_ts, other.cooled_reinforce_ts);
    }

    fn is_empty(&self) -> bool {
        self.recall_delta == 0
            && self.direct_access_delta == 0
            && self.direct_access_ts.is_none()
            && self.cooled_reinforce_ts.is_none()
    }
}

pub(crate) fn apply_touch_delta_to_usage(
    last_accessed_at_ms: &mut i64,
    usage: &mut MemoryUsage,
    delta: TouchDelta,
) {
    usage.recall_count = usage.recall_count.saturating_add(delta.recall_delta);
    if delta.direct_access_delta > 0 {
        usage.access_count = usage
            .access_count
            .max(1)
            .saturating_add(delta.direct_access_delta);
    }
    if let Some(ts) = delta.direct_access_ts {
        *last_accessed_at_ms = (*last_accessed_at_ms).max(ts);
        usage.last_recalled_at_ms = Some(usage.last_recalled_at_ms.map_or(ts, |old| old.max(ts)));
    }
    if let Some(ts) = delta.cooled_reinforce_ts {
        let prev_recalled = usage.last_recalled_at_ms;
        if prev_recalled.is_none_or(|prev| ts.saturating_sub(prev) >= DEGRADED_REINFORCE_COOLDOWN_MS)
        {
            usage.access_count = usage.access_count.max(1).saturating_add(1);
            *last_accessed_at_ms = (*last_accessed_at_ms).max(ts);
            usage.last_recalled_at_ms = Some(prev_recalled.map_or(ts, |old| old.max(ts)));
        }
    }
}

#[derive(Default)]
struct TouchState {
    pending: HashMap<TouchKey, TouchDelta>,
    active_batches: HashMap<u64, HashMap<TouchKey, TouchDelta>>,
    next_batch_id: u64,
    next_epoch: u64,
    global_epoch: u64,
    scope_epochs: HashMap<(String, String, String), u64>,
}

impl TouchState {
    fn bump_epoch(&mut self) -> u64 {
        self.next_epoch = self.next_epoch.wrapping_add(1);
        if self.next_epoch == 0 {
            self.next_epoch = 1;
        }
        self.next_epoch
    }

    fn current_epoch(&self, owner_id: &str, home_id: &str, agent_id: &str) -> u64 {
        let scope_ep = self
            .scope_epochs
            .get(&(owner_id.to_owned(), home_id.to_owned(), agent_id.to_owned()))
            .copied()
            .unwrap_or(0);
        self.global_epoch.max(scope_ep)
    }

    fn mark_scope_invalidated(&mut self, owner_id: &str, home_id: &str, agent_id: &str) {
        let ep = self.bump_epoch();
        self.scope_epochs.insert(
            (owner_id.to_owned(), home_id.to_owned(), agent_id.to_owned()),
            ep,
        );
    }

    fn mark_owner_invalidated(&mut self, owner_id: &str, home_id: Option<&str>) {
        let ep = self.bump_epoch();
        self.global_epoch = ep;
        self.scope_epochs.retain(|(o, h, _), _| {
            o != owner_id || home_id.is_some_and(|target_h| h != target_h)
        });
    }
}

#[derive(Default)]
struct TouchBuffer {
    state: Mutex<TouchState>,
    snapshot_barrier: RwLock<()>,
    flush_lock: tokio::sync::Mutex<()>,
    wake: Notify,
}

type ScopeOverlayMap = HashMap<String, Vec<(Option<i64>, TouchDelta)>>;

impl TouchBuffer {
    fn enqueue_keys_with_epoch(
        &self,
        scope: &Scope,
        items: &[(String, Option<i64>, bool)],
        now: i64,
        degraded_cooled: bool,
        expected_epoch: Option<u64>,
    ) -> usize {
        let Ok(mut st) = self.state.lock() else {
            return 0;
        };
        if let Some(exp) = expected_epoch {
            if exp < st.current_epoch(&scope.owner_id, &scope.home_id, &scope.agent_id) {
                return 0;
            }
        }
        for (id, row_rev, reinforce_item) in items {
            let delta = TouchDelta::single_for_mode(now, *reinforce_item, degraded_cooled);
            let key = TouchKey {
                owner_id: scope.owner_id.clone(),
                home_id: scope.home_id.clone(),
                agent_id: scope.agent_id.clone(),
                memory_id: id.clone(),
                expected_row_revision: *row_rev,
            };
            st.pending.entry(key).or_default().merge(delta);
        }
        let len = st.pending.len();
        drop(st);
        self.wake.notify_one();
        len
    }

    fn pending_len(&self) -> usize {
        self.state.lock().map(|st| st.pending.len()).unwrap_or(0)
    }

    fn has_buffered_work(&self) -> bool {
        self.state
            .lock()
            .map(|st| {
                !st.pending.is_empty()
                    || st.active_batches.values().any(|batch| !batch.is_empty())
            })
            .unwrap_or(false)
    }

    fn take_pending_into_in_flight(&self) -> Option<u64> {
        let Ok(mut st) = self.state.lock() else {
            return None;
        };
        if st.pending.is_empty() {
            return None;
        }
        let batch: HashMap<TouchKey, TouchDelta> = std::mem::take(&mut st.pending);
        st.next_batch_id = st.next_batch_id.wrapping_add(1);
        let batch_id = st.next_batch_id;
        st.active_batches.insert(batch_id, batch);
        Some(batch_id)
    }

    fn surviving_in_flight(&self, batch_id: u64) -> Vec<(TouchKey, TouchDelta)> {
        self.state
            .lock()
            .ok()
            .and_then(|st| {
                st.active_batches
                    .get(&batch_id)
                    .map(|m| m.iter().map(|(k, v)| (k.clone(), *v)).collect())
            })
            .unwrap_or_default()
    }

    fn in_flight_len(&self, batch_id: u64) -> usize {
        self.state
            .lock()
            .ok()
            .and_then(|st| st.active_batches.get(&batch_id).map(HashMap::len))
            .unwrap_or(0)
    }

    fn commit_in_flight(&self, batch_id: u64) {
        if let Ok(mut st) = self.state.lock() {
            st.active_batches.remove(&batch_id);
        }
    }

    fn rollback_in_flight(&self, batch_id: u64) {
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        if let Some(surviving) = st.active_batches.remove(&batch_id) {
            for (key, delta) in surviving {
                st.pending.entry(key).or_default().merge(delta);
            }
        }
    }

    fn clear_scope(&self, scope: &Scope) {
        if let Ok(mut st) = self.state.lock() {
            let pred = |k: &TouchKey| {
                k.owner_id != scope.owner_id
                    || k.home_id != scope.home_id
                    || k.agent_id != scope.agent_id
            };
            st.pending.retain(|k, _| pred(k));
            for batch in st.active_batches.values_mut() {
                batch.retain(|k, _| pred(k));
            }
            st.mark_scope_invalidated(&scope.owner_id, &scope.home_id, &scope.agent_id);
        }
    }

    fn clear_owner(&self, owner_id: &str, home_id: &str) {
        if let Ok(mut st) = self.state.lock() {
            let pred = |k: &TouchKey| k.owner_id != owner_id || k.home_id != home_id;
            st.pending.retain(|k, _| pred(k));
            for batch in st.active_batches.values_mut() {
                batch.retain(|k, _| pred(k));
            }
            st.mark_owner_invalidated(owner_id, Some(home_id));
        }
    }

    fn clear_all_homes_for_owner(&self, owner_id: &str) {
        if let Ok(mut st) = self.state.lock() {
            st.pending.retain(|k, _| k.owner_id != owner_id);
            for batch in st.active_batches.values_mut() {
                batch.retain(|k, _| k.owner_id != owner_id);
            }
            st.mark_owner_invalidated(owner_id, None);
        }
    }

    fn invalidate_memory(&self, owner_id: &str, home_id: &str, agent_id: &str, memory_id: &str) {
        if let Ok(mut st) = self.state.lock() {
            let pred = |k: &TouchKey| {
                k.owner_id != owner_id
                    || k.home_id != home_id
                    || k.agent_id != agent_id
                    || k.memory_id != memory_id
            };
            st.pending.retain(|k, _| pred(k));
            for batch in st.active_batches.values_mut() {
                batch.retain(|k, _| pred(k));
            }
            st.mark_scope_invalidated(owner_id, home_id, agent_id);
        }
    }

    fn capture_scope_overlay(
        &self,
        scope: &Scope,
    ) -> (ScopeOverlayMap, u64) {
        let Ok(st) = self.state.lock() else {
            return (HashMap::new(), 0);
        };
        let epoch = st.current_epoch(&scope.owner_id, &scope.home_id, &scope.agent_id);
        if st.pending.is_empty() && st.active_batches.values().all(HashMap::is_empty) {
            return (HashMap::new(), epoch);
        }
        let mut by_id: HashMap<String, Vec<(Option<i64>, TouchDelta)>> = HashMap::new();
        for (k, &delta) in &st.pending {
            if k.owner_id == scope.owner_id
                && k.home_id == scope.home_id
                && k.agent_id == scope.agent_id
            {
                by_id
                    .entry(k.memory_id.clone())
                    .or_default()
                    .push((k.expected_row_revision, delta));
            }
        }
        for batch in st.active_batches.values() {
            for (k, &delta) in batch {
                if k.owner_id == scope.owner_id
                    && k.home_id == scope.home_id
                    && k.agent_id == scope.agent_id
                {
                    by_id
                        .entry(k.memory_id.clone())
                        .or_default()
                        .push((k.expected_row_revision, delta));
                }
            }
        }
        (by_id, epoch)
    }

    fn apply_captured_overlay(
        by_id: &ScopeOverlayMap,
        snapshot: &mut MemorySnapshot,
    ) {
        if by_id.is_empty() {
            return;
        }
        for entry in &mut snapshot.entries {
            let Some(deltas) = by_id.get(entry.id.as_str()) else {
                continue;
            };
            let mut combined = TouchDelta::default();
            for &(exp_rev, delta) in deltas {
                if exp_rev.is_none_or(|exp| exp == entry.row_revision) {
                    combined.merge(delta);
                }
            }
            if !combined.is_empty() {
                apply_touch_delta_to_usage(
                    &mut entry.last_accessed_at_ms,
                    &mut entry.usage,
                    combined,
                );
            }
        }
    }
}

struct OwnedInFlightGuard {
    touches: Arc<TouchBuffer>,
    batch_id: Option<u64>,
}

impl OwnedInFlightGuard {
    fn take_pending(touches: Arc<TouchBuffer>) -> Option<Self> {
        let batch_id = touches.take_pending_into_in_flight()?;
        Some(Self {
            touches,
            batch_id: Some(batch_id),
        })
    }

    fn batch_id(&self) -> u64 {
        self.batch_id.unwrap_or(0)
    }

    fn commit(mut self) {
        if let Some(batch_id) = self.batch_id.take() {
            self.touches.commit_in_flight(batch_id);
        }
    }
}

impl Drop for OwnedInFlightGuard {
    fn drop(&mut self) {
        if let Some(batch_id) = self.batch_id.take() {
            self.touches.rollback_in_flight(batch_id);
            if self.touches.pending_len() > 0 {
                self.touches.wake.notify_one();
            }
        }
    }
}

fn flush_pending_touches_on_conn(c: &mut Connection, touches: &Arc<TouchBuffer>) -> Result<()> {
    let Some(guard) = OwnedInFlightGuard::take_pending(touches.clone()) else {
        return Ok(());
    };
    let batch_id = guard.batch_id();
    for _ in 0..4 {
        let items = touches.surviving_in_flight(batch_id);
        if items.is_empty() {
            guard.commit();
            return Ok(());
        }
        let tx = prepare_touch_tx(c, &items)?;
        let _barrier = touches.snapshot_barrier.write().map_err(|_| Error::Storage)?;
        if touches.in_flight_len(batch_id) != items.len() {
            drop(_barrier);
            drop(tx);
            continue;
        }
        tx.commit()?;
        guard.commit();
        return Ok(());
    }
    Err(Error::Storage)
}

fn prepare_touch_tx<'a>(
    c: &'a mut Connection,
    items: &[(TouchKey, TouchDelta)],
) -> Result<rusqlite::Transaction<'a>> {
    let tx = c.transaction()?;
    for (key, delta) in items {
        let delta = *delta;
        let row: Option<(i64, String, i64)> = tx
            .query_row(
                "SELECT last_accessed_at_ms, usage_json, row_revision FROM private_memories
                 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND id=?4",
                params![key.owner_id, key.home_id, key.agent_id, key.memory_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((old_accessed, usage_json, cur_row_rev)) = row else {
            continue;
        };
        if key
            .expected_row_revision
            .is_some_and(|exp| exp != cur_row_rev)
        {
            continue;
        }
        let mut usage: MemoryUsage = serde_json::from_str(&usage_json).unwrap_or_default();
        let mut next_accessed = old_accessed;
        apply_touch_delta_to_usage(&mut next_accessed, &mut usage, delta);
        tx.execute(
            "UPDATE private_memories SET last_accessed_at_ms=?1, usage_json=?2
             WHERE owner_id=?3 AND home_id=?4 AND agent_id=?5 AND id=?6 AND row_revision=?7",
            params![
                next_accessed,
                serde_json::to_string(&usage)?,
                key.owner_id,
                key.home_id,
                key.agent_id,
                key.memory_id,
                cur_row_rev
            ],
        )?;
    }
    Ok(tx)
}

fn apply_touch_batch(c: &mut Connection, items: &[(TouchKey, TouchDelta)]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let tx = prepare_touch_tx(c, items)?;
    tx.commit()?;
    Ok(())
}

struct CancelState {
    armed: bool,
    handle: Option<rusqlite::InterruptHandle>,
}

struct InterruptOnDrop {
    state: Arc<Mutex<CancelState>>,
}

impl InterruptOnDrop {
    fn new() -> (Self, Arc<Mutex<CancelState>>) {
        let state = Arc::new(Mutex::new(CancelState {
            armed: true,
            handle: None,
        }));
        (
            Self {
                state: state.clone(),
            },
            state,
        )
    }

    fn disarm(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.armed = false;
            guard.handle = None;
        }
    }
}

impl Drop for InterruptOnDrop {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            if guard.armed {
                guard.armed = false;
                if let Some(h) = guard.handle.take() {
                    h.interrupt();
                }
            }
        }
    }
}

struct HandleClearGuard {
    state: Arc<Mutex<CancelState>>,
}

impl Drop for HandleClearGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.handle = None;
        }
    }
}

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
    dream_min_interval_ms: i64,
    summary_enabled: bool,
    summary_max_bytes: usize,
    max_private_memories: usize,
    default_lang: crate::lang::Lang,
    touches: Arc<TouchBuffer>,
}
impl Store {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_public_agent(path, DEFAULT_PUBLIC_AGENT).await
    }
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
            let mut conn = Connection::open(&path)?;
            let version:i64=conn.query_row("PRAGMA user_version",[],|r|r.get(0))?;
            let app_id:i64=conn.query_row("PRAGMA application_id",[],|r|r.get(0))?;
            if version>0&&app_id!=1095978290{return Err(Error::Invalid("foreign_database"));}
            if version!=0 && version!=15 && version!=16 && version!=17 && version!=18 && version!=19 && version!=20 && version!=21 {return Err(Error::Invalid("unsupported_database_version"));}
            let tables:i64=conn.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",[],|r|r.get(0))?;
            if version==0&&tables>0 {return Err(Error::Invalid("legacy_database_requires_migration"));}
            if version==0 {
                conn.execute_batch(include_str!("schema.sql"))?;
            } else if version==15 {
                let mut conn_ref = conn;
                migrate::migrate_v15_to_v16(&mut conn_ref)?;
                migrate::migrate_v16_to_v17(&mut conn_ref)?;
                migrate::migrate_v17_to_v18(&mut conn_ref)?;
                migrate::migrate_v18_to_v19(&mut conn_ref)?;
                migrate::migrate_v19_to_v20(&mut conn_ref)?;
                migrate::migrate_v20_to_v21(&mut conn_ref)?;
                conn = conn_ref;
            } else if version==16 {
                let mut conn_ref = conn;
                migrate::migrate_v16_to_v17(&mut conn_ref)?;
                migrate::migrate_v17_to_v18(&mut conn_ref)?;
                migrate::migrate_v18_to_v19(&mut conn_ref)?;
                migrate::migrate_v19_to_v20(&mut conn_ref)?;
                migrate::migrate_v20_to_v21(&mut conn_ref)?;
                conn = conn_ref;
            } else if version==17 {
                let mut conn_ref = conn;
                migrate::migrate_v17_to_v18(&mut conn_ref)?;
                migrate::migrate_v18_to_v19(&mut conn_ref)?;
                migrate::migrate_v19_to_v20(&mut conn_ref)?;
                migrate::migrate_v20_to_v21(&mut conn_ref)?;
                conn = conn_ref;
            } else if version==18 {
                let mut conn_ref = conn;
                migrate::backfill_public_memory_keys(&mut conn_ref)?;
                migrate::migrate_v18_to_v19(&mut conn_ref)?;
                migrate::migrate_v19_to_v20(&mut conn_ref)?;
                migrate::migrate_v20_to_v21(&mut conn_ref)?;
                conn = conn_ref;
            } else if version==19 {
                let mut conn_ref = conn;
                migrate::backfill_public_memory_keys(&mut conn_ref)?;
                migrate::migrate_v19_to_v20(&mut conn_ref)?;
                migrate::migrate_v20_to_v21(&mut conn_ref)?;
                conn = conn_ref;
            } else if version==20 {
                let mut conn_ref = conn;
                migrate::backfill_public_memory_keys(&mut conn_ref)?;
                migrate::migrate_v20_to_v21(&mut conn_ref)?;
                conn = conn_ref;
            } else {
                conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
                migrate::backfill_public_memory_keys(&mut conn)?;
                migrate::ensure_v21_columns(&mut conn)?;
            }
            let now = now_ms();
            conn.execute_batch(
                "PRAGMA busy_timeout=5000;
                 PRAGMA journal_size_limit=67108864;
                 UPDATE jobs SET state='canceled',lease_until_ms=0 WHERE state='dead';
                 UPDATE jobs SET state='pending',attempts=max(attempts-1,0),lease_until_ms=0,next_at_ms=0 WHERE state='running';
                 DROP TABLE IF EXISTS maintenance_notifications;
                 DROP TABLE IF EXISTS dead_jobs;",
            )?;
            conn.execute(
                "UPDATE jobs SET next_at_ms=0 WHERE state='pending' AND next_at_ms>?1",
                params![now.saturating_add(60_000)],
            )?;
            let readers = if path != Path::new(":memory:") {
                Some(ReaderPool::open(&path, READER_POOL_SIZE)?)
            } else {
                None
            };
            Ok((conn, readers))
        }).await.map_err(|_|Error::Storage)??;
        let (connection, readers) = connection;
        let touches = Arc::new(TouchBuffer::default());
        let store = Self {
            writer: Arc::new(Mutex::new(connection)),
            write_slots: Arc::new(Semaphore::new(1)),
            readers,
            public_agent_id,
            dream_enabled: true,
            dream_min_interval_ms: DREAM_MIN_INTERVAL_MS,
            summary_enabled: true,
            summary_max_bytes: WINDOW_BYTES,
            max_private_memories: DEFAULT_MAX_PRIVATE_MEMORIES,
            default_lang: crate::lang::Lang::En,
            touches,
        };
        store.spawn_touch_flusher();
        Ok(store)
    }
    fn spawn_touch_flusher(&self) {
        let touches = Arc::downgrade(&self.touches);
        let writer = Arc::downgrade(&self.writer);
        let write_slots = Arc::downgrade(&self.write_slots);
        tokio::spawn(async move {
            let mut retry_backoff = false;
            while let Some(buf) = touches.upgrade() {
                if retry_backoff {
                    tokio::select! {
                        _ = buf.wake.notified() => {}
                        _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                    }
                } else {
                    buf.wake.notified().await;
                    if buf.pending_len() < TOUCH_FLUSH_IMMEDIATE_BATCH {
                        tokio::time::sleep(Duration::from_millis(TOUCH_FLUSH_INTERVAL_MS)).await;
                    }
                }
                let _flush_guard = buf.flush_lock.lock().await;
                if buf.pending_len() == 0 {
                    retry_backoff = false;
                    continue;
                }
                let (Some(writer), Some(write_slots)) = (writer.upgrade(), write_slots.upgrade())
                else {
                    break;
                };
                if let Ok(permit) = write_slots.acquire_owned().await {
                    let buf_inner = buf.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        let _permit = permit;
                        let mut conn = writer.lock().map_err(|_| Error::Storage)?;
                        flush_pending_touches_on_conn(&mut conn, &buf_inner)
                    })
                    .await;
                    retry_backoff = !matches!(res, Ok(Ok(())));
                } else {
                    break;
                }
            }
        });
    }
    pub fn with_dream_enabled(mut self, enabled: bool) -> Self {
        self.dream_enabled = enabled;
        self
    }
    pub fn with_dream_min_interval_ms(mut self, ms: i64) -> Self {
        self.dream_min_interval_ms = ms.max(0);
        self
    }
    pub fn with_summary_enabled(mut self, enabled: bool) -> Self {
        self.summary_enabled = enabled;
        self
    }
    pub fn with_summary_max_bytes(mut self, max_bytes: usize) -> Self {
        self.summary_max_bytes = max_bytes.clamp(1024, 65536);
        self
    }
    pub fn dream_enabled(&self) -> bool {
        self.dream_enabled
    }
    pub fn summary_enabled(&self) -> bool {
        self.summary_enabled
    }
    pub fn summary_max_bytes(&self) -> usize {
        self.summary_max_bytes
    }
    pub fn with_max_private_memories(mut self, max_entries: usize) -> Self {
        self.max_private_memories = max_entries;
        self
    }
    pub fn max_private_memories(&self) -> usize {
        self.max_private_memories
    }
    pub fn with_default_lang(mut self, lang: crate::lang::Lang) -> Self {
        self.default_lang = lang;
        self
    }
    pub fn default_lang(&self) -> crate::lang::Lang {
        self.default_lang
    }
    pub async fn wal_checkpoint_passive(&self) -> Result<()> {
        self.run_write(|c| {
            let _ = c.execute_batch("PRAGMA wal_checkpoint(PASSIVE); PRAGMA optimize;");
            Ok(())
        })
        .await
    }
    pub fn queue_touch(&self, scope: Scope, ids: Vec<String>, now: i64) -> bool {
        self.queue_touch_with_reinforce(scope, ids, now, true)
    }
    pub fn queue_touch_with_reinforce(
        &self,
        scope: Scope,
        ids: Vec<String>,
        now: i64,
        reinforce_score: bool,
    ) -> bool {
        if ids.is_empty() || ids.len() > MAX_RECALL_TOUCH_BATCH || scope.validate().is_err() {
            return false;
        }
        let items: Vec<(String, Option<i64>, bool)> = ids
            .into_iter()
            .map(|id| (id, None, reinforce_score))
            .collect();
        self.touches
            .enqueue_keys_with_epoch(&scope, &items, now, false, None)
            > 0
    }
    pub fn queue_touch_entries(
        &self,
        scope: Scope,
        entries: &[(String, i64)],
        now: i64,
        reinforce_score: bool,
    ) -> bool {
        self.queue_touch_entries_with_epoch(scope, entries, now, reinforce_score, None)
    }
    pub fn queue_touch_entries_with_epoch(
        &self,
        scope: Scope,
        entries: &[(String, i64)],
        now: i64,
        reinforce_score: bool,
        expected_epoch: Option<u64>,
    ) -> bool {
        let per_item: Vec<(String, i64, bool)> = entries
            .iter()
            .map(|(id, rev)| (id.clone(), *rev, reinforce_score))
            .collect();
        self.queue_touch_items_with_epoch(scope, &per_item, now, false, expected_epoch)
    }
    pub fn queue_touch_items_with_epoch(
        &self,
        scope: Scope,
        entries: &[(String, i64, bool)],
        now: i64,
        degraded_cooled: bool,
        expected_epoch: Option<u64>,
    ) -> bool {
        if entries.is_empty()
            || entries.len() > MAX_RECALL_TOUCH_BATCH
            || scope.validate().is_err()
        {
            return false;
        }
        let items: Vec<(String, Option<i64>, bool)> = entries
            .iter()
            .map(|(id, rev, reinf)| (id.clone(), (*rev > 0).then_some(*rev), *reinf))
            .collect();
        self.touches
            .enqueue_keys_with_epoch(&scope, &items, now, degraded_cooled, expected_epoch)
            > 0
    }
    pub async fn flush_touches(&self) -> Result<()> {
        let _flush_guard = self.touches.flush_lock.lock().await;
        while self.touches.has_buffered_work() {
            let touches = self.touches.clone();
            self.run_write(move |c| flush_pending_touches_on_conn(c, &touches))
                .await?;
        }
        Ok(())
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
            Duration::from_millis(5000),
            self.write_slots.clone().acquire_owned(),
        )
        .await
        .map_err(|_| Error::Capacity)?
        .map_err(|_| Error::Storage)?;
        let conn = self.writer.clone();
        let (drop_guard, cancel_state) = InterruptOnDrop::new();
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut conn = conn.lock().map_err(|_| Error::Storage)?;
            let _clear_guard = HandleClearGuard {
                state: cancel_state.clone(),
            };
            {
                let mut guard = cancel_state.lock().map_err(|_| Error::Storage)?;
                if !guard.armed {
                    return Err(Error::Deadline);
                }
                guard.handle = Some(conn.get_interrupt_handle());
            }
            op(&mut conn)
        })
        .await
        .map_err(|_| Error::Storage)?;
        drop_guard.disarm();
        result
    }
    async fn run_read<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let Some(readers) = &self.readers else {
            return self.run_write(op).await;
        };
        let permit = tokio::time::timeout(
            Duration::from_millis(5000),
            readers.permits.clone().acquire_owned(),
        )
        .await
        .map_err(|_| Error::Capacity)?
        .map_err(|_| Error::Storage)?;
        let pool = readers.conns.clone();
        let (drop_guard, cancel_state) = InterruptOnDrop::new();
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if cancel_state
                .lock()
                .map(|g| !g.armed)
                .unwrap_or(true)
            {
                return Err(Error::Deadline);
            }
            let conn = {
                let mut guard = pool.lock().map_err(|_| Error::Storage)?;
                guard.pop().ok_or(Error::Storage)?
            };
            let mut checked_out = CheckedOutReader {
                conn: Some(conn),
                pool,
            };
            let _clear_guard = HandleClearGuard {
                state: cancel_state.clone(),
            };
            let conn_ref = checked_out.conn.as_mut().ok_or(Error::Storage)?;
            {
                let mut guard = cancel_state.lock().map_err(|_| Error::Storage)?;
                if !guard.armed {
                    return Err(Error::Deadline);
                }
                guard.handle = Some(conn_ref.get_interrupt_handle());
            }
            op(conn_ref)
        })
        .await
        .map_err(|_| Error::Storage)?;
        drop_guard.disarm();
        result
    }
    pub async fn readiness(&self) -> Result<()> {
        self.run_read(|c| {
            c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?;
            Ok(())
        })
        .await
    }
    pub async fn append(&self, scope: Scope, input: MessageInput) -> Result<Value> {
        self.append_with_options(scope, input, true).await
    }
    pub async fn append_with_options(
        &self,
        scope: Scope,
        input: MessageInput,
        manage_memory: bool,
    ) -> Result<Value> {
        self.append_with_options_and_refs(scope, input, manage_memory, None)
            .await
    }
    pub async fn append_with_options_and_refs(
        &self,
        scope: Scope,
        input: MessageInput,
        manage_memory: bool,
        public_refs: Option<Value>,
    ) -> Result<Value> {
        self.append_batch_with_options_and_refs(scope, vec![input], manage_memory, public_refs)
            .await
    }
    pub async fn append_batch_with_options_and_refs(
        &self,
        scope: Scope,
        inputs: Vec<MessageInput>,
        manage_memory: bool,
        public_refs: Option<Value>,
    ) -> Result<Value> {
        self.append_batch_with_session_context(scope, inputs, manage_memory, public_refs, false, None)
            .await
    }
    pub async fn append_batch_with_session_context(
        &self,
        scope: Scope,
        inputs: Vec<MessageInput>,
        manage_memory: bool,
        public_refs: Option<Value>,
        voice_session: bool,
        device_id: Option<String>,
    ) -> Result<Value> {
        scope.validate()?;
        if inputs.is_empty() || inputs.len() > 64 {
            return Err(Error::Invalid("invalid_messages"));
        }
        for input in &inputs {
            input.validate()?;
        }
        let public = self.is_public_agent(&scope.agent_id);
        let summary_enabled = self.summary_enabled;
        let default_lang = self.default_lang;
        self.run_write(move |c| {
            writes::append_batch(
                c,
                &scope,
                &inputs,
                public,
                manage_memory,
                summary_enabled,
                default_lang,
                public_refs.as_ref(),
                voice_session,
                device_id.as_deref(),
            )
        })
        .await
    }
    pub async fn recent(&self, scope: Scope, public: bool, limit: usize) -> Result<Vec<Turn>> {
        scope.validate()?;
        if limit == 0 || limit > 100 {
            return Err(Error::Invalid("invalid_limit"));
        }
        self.run_read(move |c| {
            let tx = c.transaction()?;
            let result = queries::recent(&tx, &scope, public, limit)?;
            tx.commit()?;
            Ok(result)
        })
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
    pub async fn active_public_refs(&self, scope: Scope, limit: usize) -> Result<Vec<Value>> {
        scope.validate()?;
        self.run_read(move |c| {
            threads::active_public_refs_for_thread(
                c,
                &scope.owner_id,
                &scope.home_id,
                &scope.thread_id,
                limit,
            )
        })
        .await
    }
    pub async fn summary(&self, scope: Scope) -> Result<Summary> {
        scope.validate()?;
        self.run_read(move |c| queries::summary(c, &scope)).await
    }
    pub async fn shared(&self, scope: Scope) -> Result<Vec<SharedCategory>> {
        self.shared_for_tier(scope, SecurityTier::Verified).await
    }
    pub async fn shared_for_tier(
        &self,
        scope: Scope,
        tier: SecurityTier,
    ) -> Result<Vec<SharedCategory>> {
        scope.validate()?;
        self.run_read(move |c| {
            let tx = c.transaction()?;
            let result = queries::shared_for_tier(&tx, &scope, tier)?;
            tx.commit()?;
            Ok(result)
        })
        .await
    }
    pub async fn private_revision(&self, scope: Scope) -> Result<i64> {
        scope.validate()?;
        self.run_read(move |c| queries::private_revision(c, &scope))
            .await
    }
    pub async fn private(&self, scope: Scope) -> Result<MemorySnapshot> {
        self.private_with_touch_epoch(scope)
            .await
            .map(|(snap, _)| snap)
    }
    pub async fn private_with_touch_epoch(&self, scope: Scope) -> Result<(MemorySnapshot, u64)> {
        scope.validate()?;
        let touches = self.touches.clone();
        self.run_read(move |c| {
            let (tx, overlay, epoch) = {
                let _barrier = touches.snapshot_barrier.read().map_err(|_| Error::Storage)?;
                let tx = c.transaction()?;
                let _ = queries::private_revision(&tx, &scope)?;
                let (overlay, epoch) = touches.capture_scope_overlay(&scope);
                (tx, overlay, epoch)
            };
            let mut result = queries::private(&tx, &scope)?;
            TouchBuffer::apply_captured_overlay(&overlay, &mut result);
            tx.commit()?;
            Ok((result, epoch))
        })
        .await
    }
    pub async fn private_recall_candidates_with_touch_epoch(
        &self,
        scope: Scope,
        today_ymd: String,
        queries_in: Vec<String>,
        lang: Option<crate::lang::Lang>,
    ) -> Result<(MemorySnapshot, u64)> {
        scope.validate()?;
        let touches = self.touches.clone();
        self.run_read(move |c| {
            let (tx, overlay, epoch) = {
                let _barrier = touches.snapshot_barrier.read().map_err(|_| Error::Storage)?;
                let tx = c.transaction()?;
                let _ = queries::private_revision(&tx, &scope)?;
                let (overlay, epoch) = touches.capture_scope_overlay(&scope);
                (tx, overlay, epoch)
            };
            let qrefs: Vec<&str> = queries_in.iter().map(String::as_str).collect();
            let mut result = queries::private_recall_candidates(
                &tx,
                &scope,
                &today_ymd,
                &qrefs,
                lang,
            )?;
            TouchBuffer::apply_captured_overlay(&overlay, &mut result);
            tx.commit()?;
            Ok((result, epoch))
        })
        .await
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
        self.run_read(move |c| queries::search(c, &scope, since, until, &keywords, limit, None))
            .await
    }
    pub async fn search_turns(
        &self,
        scope: Scope,
        ranges: Vec<(Option<i64>, Option<i64>)>,
        keywords: Vec<Vec<String>>,
        limit: usize,
    ) -> Result<Vec<Turn>> {
        self.search_turns_with_lang(scope, ranges, keywords, limit, None)
            .await
    }
    pub async fn search_turns_with_lang(
        &self,
        scope: Scope,
        ranges: Vec<(Option<i64>, Option<i64>)>,
        keywords: Vec<Vec<String>>,
        limit: usize,
        lang: Option<crate::lang::Lang>,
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
            let result = queries::search_turns(&tx, &scope, &ranges, &keywords, limit, lang)?;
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
        self.search_turns_fallback_with_lang(scope, ranges, terms, limit, None)
            .await
    }
    pub async fn search_turns_fallback_with_lang(
        &self,
        scope: Scope,
        ranges: Vec<(Option<i64>, Option<i64>)>,
        terms: Vec<String>,
        limit: usize,
        lang: Option<crate::lang::Lang>,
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
            let result = queries::search_turns_fts_bm25(&tx, &scope, &ranges, &terms, limit, lang)?;
            tx.commit()?;
            Ok(result)
        })
        .await
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn search_turns_fallback_dual_with_lang(
        &self,
        scope: Scope,
        ranges: Vec<(Option<i64>, Option<i64>)>,
        cur_terms: Vec<String>,
        ctx_terms: Vec<String>,
        cur_limit: usize,
        ctx_limit: usize,
        lang: Option<crate::lang::Lang>,
    ) -> Result<(Vec<Turn>, Vec<Turn>, usize)> {
        scope.validate()?;
        if cur_limit > 101
            || ctx_limit > 101
            || ranges.is_empty()
            || ranges.len() > 8
            || cur_terms.len() > 64
            || ctx_terms.len() > 64
            || cur_terms.iter().any(|t| t.is_empty() || t.len() > 128)
            || ctx_terms.iter().any(|t| t.is_empty() || t.len() > 128)
            || ranges
                .iter()
                .any(|(a, b)| a.zip(*b).is_some_and(|(a, b)| a >= b))
        {
            return Err(Error::Invalid("invalid_search"));
        }
        self.run_read(move |c| {
            let tx = c.transaction()?;
            let result = queries::search_turns_fallback_dual(
                &tx,
                &scope,
                &ranges,
                &cur_terms,
                &ctx_terms,
                cur_limit,
                ctx_limit,
                lang,
            )?;
            tx.commit()?;
            Ok(result)
        })
        .await
    }
    pub async fn enqueue_memory(&self, scope: Scope, turn_id: String) -> Result<Value> {
        scope.validate()?;
        validate_turn_id(&turn_id)?;
        let public = self.is_public_agent(&scope.agent_id);
        self.run_write(move |c| maintenance::enqueue(c, &scope, &turn_id, public))
            .await
    }
    pub async fn retry_job(&self, scope: Scope, kind: String, turn_id: String) -> Result<Value> {
        scope.validate()?;
        validate_turn_id(&turn_id)?;
        if kind != "memory" && kind != "summary" && kind != "dream" {
            return Err(Error::Invalid("invalid_job_kind"));
        }
        if kind == "summary" && !self.is_public_agent(&scope.agent_id) {
            return Err(Error::Forbidden);
        }
        self.run_write(move |c| maintenance::retry(c, &scope, &kind, &turn_id))
            .await
    }
    pub async fn purge_owner(&self, scope: Scope) -> Result<()> {
        scope.validate()?;
        let _flush_guard = self.touches.flush_lock.lock().await;
        let touches = self.touches.clone();
        let public_agent_id = self.public_agent_id.clone();
        self.run_write(move |c| {
            let _barrier = touches.snapshot_barrier.write().map_err(|_| Error::Storage)?;
            writes::purge_owner(c, &scope, public_agent_id.as_ref())?;
            touches.clear_owner(&scope.owner_id, &scope.home_id);
            Ok(())
        })
        .await
    }

    pub async fn list_public_memories(
        &self,
        principal: CallerPrincipal,
        input: memory_crud::ListPublicMemoriesInput,
    ) -> Result<Value> {
        self.run_read(move |c| {
            let tx = c.transaction()?;
            let res = memory_crud::list_public_memories(&tx, &principal, &input)?;
            tx.commit()?;
            Ok(res)
        })
        .await
    }

    pub async fn upsert_public_memory(
        &self,
        principal: CallerPrincipal,
        public_writer: bool,
        input: memory_crud::UpsertPublicMemoryInput,
    ) -> Result<Value> {
        self.run_write(move |c| {
            memory_crud::upsert_public_memory(c, &principal, public_writer, &input)
        })
        .await
    }

    pub async fn delete_public_memory(
        &self,
        principal: CallerPrincipal,
        public_writer: bool,
        memory_id: String,
        input: memory_crud::DeletePublicMemoryInput,
    ) -> Result<Value> {
        self.run_write(move |c| {
            memory_crud::delete_public_memory(c, &principal, public_writer, &memory_id, &input)
        })
        .await
    }

    pub async fn list_private_memories(
        &self,
        principal: CallerPrincipal,
        input: memory_crud::ListPrivateMemoriesInput,
    ) -> Result<Value> {
        self.run_read(move |c| {
            let tx = c.transaction()?;
            let res = memory_crud::list_private_memories(&tx, &principal, &input)?;
            tx.commit()?;
            Ok(res)
        })
        .await
    }

    pub async fn upsert_private_memory(
        &self,
        principal: CallerPrincipal,
        input: memory_crud::UpsertPrivateMemoryInput,
    ) -> Result<Value> {
        let _flush_guard = self.touches.flush_lock.lock().await;
        let touches = self.touches.clone();
        let max_private_memories = self.max_private_memories;
        self.run_write(move |c| {
            flush_pending_touches_on_conn(c, &touches)?;
            let _barrier = touches.snapshot_barrier.write().map_err(|_| Error::Storage)?;
            let (res, evicted) =
                memory_crud::upsert_private_memory(c, &principal, &input, max_private_memories)?;
            if let Some(id) = res
                .get("memory")
                .and_then(|m| m.get("id"))
                .and_then(Value::as_str)
            {
                touches.invalidate_memory(
                    &principal.owner_id,
                    &principal.home_id,
                    &principal.agent_id,
                    id,
                );
            }
            for ev_id in &evicted {
                touches.invalidate_memory(
                    &principal.owner_id,
                    &principal.home_id,
                    &principal.agent_id,
                    ev_id,
                );
            }
            Ok(res)
        })
        .await
    }

    pub async fn delete_private_memory_by_id(
        &self,
        principal: CallerPrincipal,
        memory_id: String,
        input: memory_crud::DeletePrivateMemoryInput,
    ) -> Result<Value> {
        let _flush_guard = self.touches.flush_lock.lock().await;
        let touches = self.touches.clone();
        self.run_write(move |c| {
            let _barrier = touches.snapshot_barrier.write().map_err(|_| Error::Storage)?;
            let res = memory_crud::delete_private_memory_by_id(c, &principal, &memory_id, &input)?;
            if res.get("deleted").and_then(Value::as_bool) == Some(true) {
                touches.invalidate_memory(
                    &principal.owner_id,
                    &principal.home_id,
                    &principal.agent_id,
                    &memory_id,
                );
            }
            Ok(res)
        })
        .await
    }

    pub async fn delete_private_memory_by_key(
        &self,
        principal: CallerPrincipal,
        namespace: String,
        memory_key: String,
        input: memory_crud::DeletePrivateMemoryInput,
    ) -> Result<Value> {
        let _flush_guard = self.touches.flush_lock.lock().await;
        let touches = self.touches.clone();
        self.run_write(move |c| {
            let _barrier = touches.snapshot_barrier.write().map_err(|_| Error::Storage)?;
            let res = memory_crud::delete_private_memory_by_key(
                c,
                &principal,
                &namespace,
                &memory_key,
                &input,
            )?;
            if res.get("deleted").and_then(Value::as_bool) == Some(true) {
                if let Some(id) = res.get("id").and_then(Value::as_str) {
                    touches.invalidate_memory(
                        &principal.owner_id,
                        &principal.home_id,
                        &principal.agent_id,
                        id,
                    );
                }
            }
            Ok(res)
        })
        .await
    }

    pub async fn write_private_entry(
        &self,
        principal: CallerPrincipal,
        input: entries::WritePrivateEntryInput,
    ) -> Result<Value> {
        self.run_write(move |c| entries::write_private_entry(c, &principal, &input))
            .await
    }

    pub async fn clear_private_entries(
        &self,
        principal: CallerPrincipal,
        input: entries::ClearPrivateEntriesInput,
    ) -> Result<Value> {
        self.run_write(move |c| entries::clear_private_entries(c, &principal, &input))
            .await
    }

    pub async fn cleanup_expired_records_at(
        &self,
        now_ms: i64,
    ) -> Result<entries::CleanupReport> {
        let cancel = tokio_util::sync::CancellationToken::new();
        self.cleanup_expired_records_with_cancel(now_ms, &cancel)
            .await
    }

    pub async fn cleanup_expired_records_with_cancel(
        &self,
        now_ms: i64,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<entries::CleanupReport> {
        let mut total = entries::CleanupReport::default();
        for _ in 0..entries::CLEANUP_MAX_ROUNDS {
            if cancel.is_cancelled() {
                break;
            }
            let _flush_guard = self.touches.flush_lock.lock().await;
            let touches = self.touches.clone();
            let (batch, has_more) = self
                .run_write(move |c| {
                    let _barrier = touches.snapshot_barrier.write().map_err(|_| Error::Storage)?;
                    let (report, deleted_keys, more) =
                        entries::cleanup_expired_records_batch(c, now_ms)?;
                    for (oid, hid, aid, mid) in &deleted_keys {
                        touches.invalidate_memory(oid, hid, aid, mid);
                    }
                    Ok((report, more))
                })
                .await?;
            total.expired_entries += batch.expired_entries;
            total.superseded_entries += batch.superseded_entries;
            total.expired_tombstones += batch.expired_tombstones;
            total.expired_private_memories += batch.expired_private_memories;
            if !has_more {
                break;
            }
            tokio::task::yield_now().await;
        }
        Ok(total)
    }

    pub async fn list_private_entries(
        &self,
        principal: CallerPrincipal,
        input: entries::ListPrivateEntriesInput,
    ) -> Result<Value> {
        self.run_read(move |c| {
            let tx = c.transaction()?;
            let res = entries::list_private_entries(&tx, &principal, &input)?;
            tx.commit()?;
            Ok(res)
        })
        .await
    }

    pub async fn upsert_public_thread(
        &self,
        principal: CallerPrincipal,
        input: threads::UpsertThreadInput,
    ) -> Result<threads::PublicThread> {
        self.upsert_public_thread_with_context(principal, input, false)
            .await
    }

    pub async fn upsert_public_thread_with_context(
        &self,
        principal: CallerPrincipal,
        input: threads::UpsertThreadInput,
        voice_session: bool,
    ) -> Result<threads::PublicThread> {
        self.run_write(move |c| threads::upsert_thread(c, &principal, &input, voice_session))
            .await
    }

    pub async fn list_public_threads(
        &self,
        principal: CallerPrincipal,
        input: threads::ListThreadsInput,
    ) -> Result<threads::ListThreadsResult> {
        self.run_read(move |c| {
            let tx = c.transaction()?;
            let res = threads::list_threads(&tx, &principal, &input)?;
            tx.commit()?;
            Ok(res)
        })
        .await
    }

    pub async fn delete_public_thread(
        &self,
        principal: CallerPrincipal,
        thread_id: String,
    ) -> Result<Value> {
        self.run_write(move |c| threads::delete_single_thread(c, &principal, &thread_id))
            .await
    }

    pub async fn list_public_thread_messages(
        &self,
        principal: CallerPrincipal,
        thread_id: String,
        input: threads::ListThreadMessagesInput,
    ) -> Result<threads::ListThreadMessagesResult> {
        self.run_read(move |c| {
            let tx = c.transaction()?;
            let res = threads::list_thread_messages(&tx, &principal, &thread_id, &input)?;
            tx.commit()?;
            Ok(res)
        })
        .await
    }

    pub async fn append_non_verified_public_message(
        &self,
        principal: CallerPrincipal,
        thread_id: String,
        input: MessageInput,
    ) -> Result<Value> {
        self.append_non_verified_public_batch_with_refs(principal, thread_id, vec![input], None)
            .await
    }

    pub async fn append_non_verified_public_batch_with_refs(
        &self,
        principal: CallerPrincipal,
        thread_id: String,
        inputs: Vec<MessageInput>,
        public_refs: Option<Value>,
    ) -> Result<Value> {
        self.append_non_verified_public_batch_with_context(
            principal,
            thread_id,
            inputs,
            public_refs,
            false,
            None,
        )
        .await
    }

    pub async fn append_non_verified_public_batch_with_context(
        &self,
        principal: CallerPrincipal,
        thread_id: String,
        inputs: Vec<MessageInput>,
        public_refs: Option<Value>,
        voice_session: bool,
        device_id: Option<String>,
    ) -> Result<Value> {
        self.run_write(move |c| {
            threads::append_non_verified_public_batch(
                c,
                &principal,
                &thread_id,
                &inputs,
                public_refs.as_ref(),
                voice_session,
                device_id.as_deref(),
            )
        })
        .await
    }

    pub async fn purge_subject(
        &self,
        owner_id: String,
        home_id: Option<String>,
        include_home: bool,
    ) -> Result<()> {
        validate_subject_owner_id(&owner_id)?;
        if include_home && home_id.as_deref().is_none_or(|h| h.is_empty() || h.len() > 256 || h.chars().any(char::is_control)) {
            return Err(Error::Invalid("home_id_required_for_include_home"));
        }
        if let Some(ref h) = home_id {
            if h.is_empty() || h.len() > 256 || h.chars().any(char::is_control) {
                return Err(Error::Invalid("invalid_home_id"));
            }
            if owner_id.starts_with("dev:") {
                let (parsed_home, _) = validate_device_principal(&owner_id)
                    .map_err(|_| Error::Invalid("invalid_owner_id"))?;
                if h != &parsed_home {
                    return Err(Error::Invalid("device_home_mismatch"));
                }
            }
        }
        let _flush_guard = self.touches.flush_lock.lock().await;
        let touches = self.touches.clone();
        let public_agent_id = self.public_agent_id.clone();
        self.run_write(move |c| {
            let _barrier = touches.snapshot_barrier.write().map_err(|_| Error::Storage)?;
            writes::purge_subject(
                c,
                &owner_id,
                home_id.as_deref(),
                include_home,
                public_agent_id.as_ref(),
            )?;
            if let Some(ref h) = home_id {
                touches.clear_owner(&owner_id, h);
            } else {
                touches.clear_all_homes_for_owner(&owner_id);
            }
            Ok(())
        })
        .await
    }




    pub async fn claim_job(&self) -> Result<Option<JobSnapshot>> {
        let _flush_guard = self.touches.flush_lock.lock().await;
        let public_agent_id = self.public_agent_id.clone();
        let dream_enabled = self.dream_enabled;
        let dream_min_interval_ms = self.dream_min_interval_ms;
        let summary_enabled = self.summary_enabled;
        let touches = self.touches.clone();
        self.run_write(move |c| {
            flush_pending_touches_on_conn(c, &touches)?;
            maintenance::claim(
                c,
                None,
                public_agent_id.as_ref(),
                dream_enabled,
                dream_min_interval_ms,
                summary_enabled,
            )
        })
        .await
    }
    pub async fn claim_job_kind(&self, kind: &'static str) -> Result<Option<JobSnapshot>> {
        if !matches!(kind, "memory" | "summary" | "dream") {
            return Err(Error::Invalid("invalid_job_kind"));
        }
        let _flush_guard = self.touches.flush_lock.lock().await;
        let public_agent_id = self.public_agent_id.clone();
        let dream_enabled = self.dream_enabled;
        let dream_min_interval_ms = self.dream_min_interval_ms;
        let summary_enabled = self.summary_enabled;
        let touches = self.touches.clone();
        self.run_write(move |c| {
            flush_pending_touches_on_conn(c, &touches)?;
            maintenance::claim(
                c,
                Some(kind),
                public_agent_id.as_ref(),
                dream_enabled,
                dream_min_interval_ms,
                summary_enabled,
            )
        })
        .await
    }
    pub async fn finish_job(&self, snapshot: JobSnapshot, update: MaintenanceUpdate) -> Result<()> {
        let _flush_guard = self.touches.flush_lock.lock().await;
        let public_agent_id = self.public_agent_id.clone();
        let dream_enabled = self.dream_enabled;
        let dream_min_interval_ms = self.dream_min_interval_ms;
        let summary_enabled = self.summary_enabled;
        let summary_max_bytes = self.summary_max_bytes;
        let max_private_memories = self.max_private_memories;
        let touches = self.touches.clone();
        self.run_write(move |c| {
            flush_pending_touches_on_conn(c, &touches)?;
            let _barrier = touches
                .snapshot_barrier
                .write()
                .map_err(|_| Error::Storage)?;
            let scope = snapshot.job.scope.clone();
            let private_before: Option<Vec<(String, String)>> = if update.private.is_some() {
                let mut stmt = c.prepare(
                    "SELECT id, text FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
                )?;
                let rows = stmt
                    .query_map(params![scope.owner_id, scope.home_id, scope.agent_id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Some(rows)
            } else {
                None
            };
            maintenance::finish(
                c,
                &snapshot,
                update,
                public_agent_id.as_ref(),
                dream_enabled,
                dream_min_interval_ms,
                summary_enabled,
                summary_max_bytes,
                max_private_memories,
            )?;
            if let Some(before_rows) = private_before {
                let mut stmt = c.prepare(
                    "SELECT id, text FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
                )?;
                let after_map: HashMap<String, String> = stmt
                    .query_map(params![scope.owner_id, scope.home_id, scope.agent_id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<std::result::Result<HashMap<_, _>, _>>()?;
                for (id, old_text) in before_rows {
                    let changed = after_map
                        .get(&id)
                        .is_none_or(|new_text| new_text != &old_text);
                    if changed {
                        touches.invalidate_memory(
                            &scope.owner_id,
                            &scope.home_id,
                            &scope.agent_id,
                            &id,
                        );
                    }
                }
            }
            Ok(())
        })
        .await
    }
    pub async fn release_job(&self, job: Job) -> Result<()> {
        self.run_write(move |c| maintenance::release(c, &job)).await
    }
    pub async fn update_dream_page_end_seq(&self, job_id: i64, page_end_seq: i64) -> Result<()> {
        self.run_write(move |c| {
            c.execute(
                "UPDATE jobs SET dream_page_end_seq=?1 WHERE id=?2",
                params![page_end_seq, job_id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn fail_job(&self, job: Job, code: &str) -> Result<()> {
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
        if ids.len() > MAX_RECALL_TOUCH_BATCH {
            return Err(Error::Invalid("too_many_memory_ids"));
        }
        let now = now_ms();
        let _flush_guard = self.touches.flush_lock.lock().await;
        let touches = self.touches.clone();
        self.run_write(move |c| {
            flush_pending_touches_on_conn(c, &touches)?;
            let direct: Vec<(TouchKey, TouchDelta)> = ids
                .into_iter()
                .map(|id| {
                    (
                        TouchKey {
                            owner_id: scope.owner_id.clone(),
                            home_id: scope.home_id.clone(),
                            agent_id: scope.agent_id.clone(),
                            memory_id: id,
                            expected_row_revision: None,
                        },
                        TouchDelta::single(now, true),
                    )
                })
                .collect();
            apply_touch_batch(c, &direct)
        })
        .await
    }

    pub async fn delete_thread(&self, scope: Scope) -> Result<()> {
        scope.validate()?;
        self.run_write(move |c| writes::delete_thread(c, &scope))
            .await
    }
    pub async fn clear_memory(&self, scope: Scope, shared: bool) -> Result<()> {
        self.clear_memory_with_scope(scope, shared, SharedClearScope::All)
            .await
    }
    pub async fn clear_public_memory_scoped(
        &self,
        scope: Scope,
        scope_mode: SharedClearScope,
    ) -> Result<()> {
        self.clear_memory_with_scope(scope, true, scope_mode).await
    }
    async fn clear_memory_with_scope(
        &self,
        scope: Scope,
        shared: bool,
        scope_mode: SharedClearScope,
    ) -> Result<()> {
        scope.validate()?;
        let _flush_guard = self.touches.flush_lock.lock().await;
        let touches = self.touches.clone();
        let public_agent_id = self.public_agent_id.clone();
        self.run_write(move |c| {
            let _barrier = touches.snapshot_barrier.write().map_err(|_| Error::Storage)?;
            writes::clear_memory_scoped(c, &scope, shared, scope_mode, public_agent_id.as_ref())?;
            if !shared {
                touches.clear_scope(&scope);
            }
            Ok(())
        })
        .await
    }
    pub async fn shared_barriers(&self, scope: Scope) -> Result<(i64, i64)> {
        scope.validate()?;
        self.run_read(move |c| maintenance::shared_barriers(c, &scope))
            .await
    }
    pub async fn jobs(&self, scope: Scope) -> Result<Value> {
        scope.validate()?;
        self.run_read(move |c| queries::jobs(c, &scope)).await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedClearScope {
    User,
    Home,
    All,
}

impl SharedClearScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Home => "home",
            Self::All => "all",
        }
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
