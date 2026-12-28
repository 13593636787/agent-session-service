pub mod admin;
pub mod bounds;
pub mod config;
pub mod profile;
pub mod shadow;
pub mod signals;

pub use config::RsiConfig;
pub use profile::{
    CURRENT_RSI_SCHEMA_VERSION, HarnessProfile, PrefilterOverlayHarness, TextOverlayHarness,
};

use crate::{
    error::{Error, Result},
    text_norm::{fold_for_search, matches_word_boundary},
};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
};

const MAX_ROLLBACK_DEPTH: usize = 8;

static RSI_ENABLED: AtomicBool = AtomicBool::new(false);
static RSI_SHADOW_ACTIVE: AtomicBool = AtomicBool::new(false);
static RSI_RUNTIME: OnceLock<RwLock<Option<Arc<RsiRuntime>>>> = OnceLock::new();
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct RsiRuntime {
    pub config: RsiConfig,
    active: RwLock<Arc<HarnessProfile>>,
    history: RwLock<Vec<Arc<HarnessProfile>>>,
    shadow: RwLock<Option<Arc<HarnessProfile>>>,
    pub stats: signals::RsiStats,
    pub writer: signals::AsyncJsonlWriter,
    persist_lock: Mutex<()>,
}

impl RsiRuntime {
    pub fn active_profile(&self) -> Arc<HarnessProfile> {
        self.active
            .read()
            .map(|g| Arc::clone(&g))
            .unwrap_or_else(|_| Arc::new(HarnessProfile::baseline()))
    }

    pub fn active_version(&self) -> String {
        self.active_profile().version.clone()
    }

    pub fn previous_profile(&self) -> Option<Arc<HarnessProfile>> {
        self.history.read().ok().and_then(|g| g.last().cloned())
    }

    pub fn shadow_profile(&self) -> Option<Arc<HarnessProfile>> {
        self.shadow.read().ok().and_then(|g| g.clone())
    }

    pub fn signals_path(&self) -> PathBuf {
        self.config.state_dir.join("signals.jsonl")
    }

    pub fn shadow_diff_path(&self) -> PathBuf {
        self.config.state_dir.join("shadow_diff.jsonl")
    }

    pub fn backflow_dir(&self) -> PathBuf {
        self.config.state_dir.join("backflow")
    }

    fn active_persist_path(&self) -> PathBuf {
        self.config
            .active_profile_path
            .clone()
            .unwrap_or_else(|| self.config.state_dir.join("active_profile.json"))
    }

    fn prev_persist_path(&self) -> PathBuf {
        self.config.state_dir.join("prev_profile.json")
    }

    fn shadow_persist_path(&self) -> PathBuf {
        self.config
            .shadow_profile_path
            .clone()
            .unwrap_or_else(|| self.config.state_dir.join("shadow_profile.json"))
    }
}

fn runtime_slot() -> &'static RwLock<Option<Arc<RsiRuntime>>> {
    RSI_RUNTIME.get_or_init(|| RwLock::new(None))
}

pub fn with_runtime<R>(f: impl FnOnce(&RsiRuntime) -> R) -> Option<R> {
    if !is_enabled() {
        return None;
    }
    let rt = runtime_slot().read().ok()?.clone()?;
    Some(f(&rt))
}

#[cfg(unix)]
fn set_dir_0700(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_dir_0700(_path: &Path) {}

#[cfg(unix)]
fn set_file_0600(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_file_0600(_path: &Path) {}

fn load_profile_file(path: &Path) -> Result<HarnessProfile> {
    let text = crate::config::read_bounded_regular_file(
        path,
        256 * 1024,
        "rsi_profile_unreadable",
        "rsi_profile_too_large",
    )?;
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') {
        HarnessProfile::parse_json(&text)
    } else {
        HarnessProfile::parse_toml(&text)
    }
}

fn ensure_non_symlink_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|_| Error::Storage)?;
    let meta = fs::symlink_metadata(path).map_err(|_| Error::Storage)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(Error::Invalid("rsi_symlink_dir_forbidden"));
    }
    set_dir_0700(path);
    Ok(())
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or(Error::Storage)?;
    ensure_non_symlink_dir(parent)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(Error::Invalid("rsi_symlink_target_forbidden"));
        }
    }
    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(Error::Storage)?;
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!("{base_name}.rsi_tmp.{}.{seq}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp).map_err(|_| Error::Storage)?;
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(Error::Storage);
    }
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(Error::Storage);
    }
    set_file_0600(path);
    Ok(())
}

fn atomic_write_profile(path: &Path, profile: &HarnessProfile) -> Result<()> {
    let use_toml = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("toml"));
    let content = if use_toml {
        toml::to_string_pretty(profile).map_err(|_| Error::Storage)?
    } else {
        serde_json::to_string_pretty(profile).map_err(|_| Error::Storage)?
    };
    atomic_write_bytes(path, content.as_bytes())
}

pub fn init(config: &RsiConfig) -> Result<()> {
    config.validate()?;
    if !config.enabled {
        disable();
        return Ok(());
    }
    ensure_non_symlink_dir(&config.state_dir)?;
    ensure_non_symlink_dir(&config.state_dir.join("backflow"))?;
    let active = if let Some(path) = &config.active_profile_path {
        if path.exists() {
            load_profile_file(path)?
        } else {
            HarnessProfile::baseline()
        }
    } else {
        let default_json = config.state_dir.join("active_profile.json");
        let default_toml = config.state_dir.join("active_profile.toml");
        if default_json.exists() {
            load_profile_file(&default_json)?
        } else if default_toml.exists() {
            load_profile_file(&default_toml)?
        } else {
            HarnessProfile::baseline()
        }
    };
    let mut history = Vec::new();
    let prev_path = config.state_dir.join("prev_profile.json");
    if prev_path.exists() {
        if let Ok(prev) = load_profile_file(&prev_path) {
            history.push(Arc::new(prev));
        }
    }
    let shadow = if let Some(path) = &config.shadow_profile_path {
        if path.exists() {
            Some(Arc::new(load_profile_file(path)?))
        } else {
            None
        }
    } else {
        let default_shadow = config.state_dir.join("shadow_profile.json");
        if default_shadow.exists() {
            load_profile_file(&default_shadow).ok().map(Arc::new)
        } else {
            None
        }
    };
    let has_shadow = shadow.is_some();
    let rt = Arc::new(RsiRuntime {
        config: config.clone(),
        active: RwLock::new(Arc::new(active)),
        history: RwLock::new(history),
        shadow: RwLock::new(shadow),
        stats: signals::RsiStats::default(),
        writer: signals::AsyncJsonlWriter::spawn(),
        persist_lock: Mutex::new(()),
    });
    if let Ok(mut guard) = runtime_slot().write() {
        *guard = Some(rt);
    } else {
        return Err(Error::Storage);
    }
    RSI_SHADOW_ACTIVE.store(has_shadow, Ordering::Release);
    RSI_ENABLED.store(true, Ordering::Release);
    Ok(())
}

pub fn flush_io() {
    let _ = with_runtime(|rt| rt.writer.flush());
}

pub fn disable() {
    flush_io();
    RSI_ENABLED.store(false, Ordering::Release);
    RSI_SHADOW_ACTIVE.store(false, Ordering::Release);
    if let Ok(mut guard) = runtime_slot().write() {
        *guard = None;
    }
}

pub fn is_enabled() -> bool {
    RSI_ENABLED.load(Ordering::Acquire)
}

pub fn has_shadow_profile() -> bool {
    is_enabled() && RSI_SHADOW_ACTIVE.load(Ordering::Acquire)
}

pub fn allow_admin_hot_swap() -> bool {
    with_runtime(|rt| rt.config.allow_admin_hot_swap).unwrap_or(false)
}

pub fn active_profile() -> Option<Arc<HarnessProfile>> {
    with_runtime(RsiRuntime::active_profile)
}

pub fn active_version_tag() -> Option<String> {
    if !is_enabled() {
        return None;
    }
    active_profile().map(|p| p.version.clone())
}

pub fn swap_active_profile(mut next: HarnessProfile) -> Result<(String, String)> {
    next.normalize_and_validate()?;
    let rt = runtime_slot()
        .read()
        .ok()
        .and_then(|g| g.clone())
        .ok_or(Error::Forbidden)?;
    let _persist = rt.persist_lock.lock().map_err(|_| Error::Storage)?;
    let prev = rt.active_profile();
    let prev_ver = prev.version.clone();
    let next_ver = next.version.clone();
    atomic_write_profile(&rt.active_persist_path(), &next)?;
    let _ = atomic_write_profile(&rt.prev_persist_path(), &prev);
    {
        let mut h = rt.history.write().map_err(|_| Error::Storage)?;
        h.push(prev);
        if h.len() > MAX_ROLLBACK_DEPTH {
            let excess = h.len() - MAX_ROLLBACK_DEPTH;
            h.drain(0..excess);
        }
    }
    {
        let mut g = rt.active.write().map_err(|_| Error::Storage)?;
        *g = Arc::new(next);
    }
    rt.stats.hot_swaps.fetch_add(1, Ordering::Relaxed);
    tracing::info!(
        rsi_event = "swap_active_profile",
        previous_version = %prev_ver,
        active_version = %next_ver
    );
    Ok((prev_ver, next_ver))
}

pub fn set_shadow_profile(profile: Option<HarnessProfile>) -> Result<()> {
    let rt = runtime_slot()
        .read()
        .ok()
        .and_then(|g| g.clone())
        .ok_or(Error::Forbidden)?;
    let _persist = rt.persist_lock.lock().map_err(|_| Error::Storage)?;
    let next = match profile {
        Some(mut p) => {
            p.normalize_and_validate()?;
            atomic_write_profile(&rt.shadow_persist_path(), &p)?;
            Some(Arc::new(p))
        }
        None => {
            let _ = fs::remove_file(rt.shadow_persist_path());
            None
        }
    };
    let active = next.is_some();
    let shadow_ver = next.as_ref().map(|p| p.version.clone());
    {
        let mut g = rt.shadow.write().map_err(|_| Error::Storage)?;
        *g = next;
    }
    RSI_SHADOW_ACTIVE.store(active, Ordering::Release);
    tracing::info!(
        rsi_event = "set_shadow_profile",
        shadow_enabled = active,
        shadow_version = ?shadow_ver
    );
    Ok(())
}

pub fn rollback_active_profile(to_baseline: bool) -> Result<(String, String)> {
    let rt = runtime_slot()
        .read()
        .ok()
        .and_then(|g| g.clone())
        .ok_or(Error::Forbidden)?;
    let _persist = rt.persist_lock.lock().map_err(|_| Error::Storage)?;
    let cur = rt.active_profile();
    let cur_ver = cur.version.clone();
    let (target, next_prev) = if to_baseline {
        (Arc::new(HarnessProfile::baseline()), None)
    } else {
        let h = rt.history.read().map_err(|_| Error::Storage)?;
        let tgt = h
            .last()
            .cloned()
            .unwrap_or_else(|| Arc::new(HarnessProfile::baseline()));
        let nxt = if h.len() >= 2 {
            Some(Arc::clone(&h[h.len() - 2]))
        } else {
            None
        };
        (tgt, nxt)
    };
    let target_ver = target.version.clone();
    atomic_write_profile(&rt.active_persist_path(), &target)?;
    if let Some(ref np) = next_prev {
        let _ = atomic_write_profile(&rt.prev_persist_path(), np);
    } else {
        let _ = fs::remove_file(rt.prev_persist_path());
    }
    {
        let mut h = rt.history.write().map_err(|_| Error::Storage)?;
        if to_baseline {
            h.clear();
        } else {
            let _ = h.pop();
        }
    }
    {
        let mut g = rt.active.write().map_err(|_| Error::Storage)?;
        *g = target;
    }
    rt.stats.rollbacks.fetch_add(1, Ordering::Relaxed);
    tracing::info!(
        rsi_event = "rollback_active_profile",
        previous_version = %cur_ver,
        active_version = %target_ver,
        to_baseline = to_baseline
    );
    Ok((cur_ver, target_ver))
}

pub fn status_snapshot() -> Value {
    with_runtime(|rt| {
        let active = rt.active_profile();
        let prev = rt.previous_profile();
        let shadow = rt.shadow_profile();
        let history_depth = rt.history.read().map(|h| h.len()).unwrap_or(0);
        json!({
            "enabled": true,
            "mode": "offline_cloud_l2_flywheel",
            "schema_version": CURRENT_RSI_SCHEMA_VERSION,
            "state_dir": rt.config.state_dir.to_string_lossy(),
            "isolated_backflow_dir": rt.backflow_dir().to_string_lossy(),
            "allow_admin_hot_swap": rt.config.allow_admin_hot_swap,
            "shadow_sample_rate": rt.config.shadow_sample_rate,
            "active_version": active.version,
            "parent_version": active.parent_version,
            "previous_version": prev.as_ref().map(|p| p.version.as_str()),
            "rollback_history_depth": history_depth,
            "shadow_version": shadow.as_ref().map(|p| p.version.as_str()),
            "stats": rt.stats.snapshot(),
            "active_profile": *active,
        })
    })
    .unwrap_or_else(|| json!({"enabled": false}))
}

pub(crate) fn strip_clause_edge_punct(folded: &str) -> &str {
    folded.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '。' | '.' | '!' | '！' | '?' | '？' | '~' | '～' | '，' | ',' | '；' | ';'
                    | '呀' | '啊' | '哦' | '呢' | '嘛' | '啦' | '咯' | '呗'
            )
    })
}

pub fn matches_extra_latin_stop(folded_token: &str) -> bool {
    if !is_enabled() {
        return false;
    }
    active_profile().is_some_and(|p| {
        p.text_overlay
            .extra_latin_stops
            .iter()
            .any(|s| s == folded_token)
    })
}

pub fn matches_extra_private_noise(clause: &str) -> bool {
    if !is_enabled() {
        return false;
    }
    let Some(p) = active_profile() else {
        return false;
    };
    if p.prefilter_overlay.extra_private_noise_phrases.is_empty() {
        return false;
    }
    let folded = fold_for_search(clause);
    let cleaned = strip_clause_edge_punct(&folded);
    if cleaned.is_empty() {
        return false;
    }
    p.prefilter_overlay
        .extra_private_noise_phrases
        .iter()
        .any(|phrase| cleaned == strip_clause_edge_punct(phrase))
}

pub fn matches_extra_private_no_info(text: &str) -> bool {
    if !is_enabled() {
        return false;
    }
    active_profile().is_some_and(|p| {
        p.prefilter_overlay
            .extra_private_no_info_phrases
            .iter()
            .any(|phrase| matches_word_boundary(text, phrase))
    })
}

pub fn matches_extra_private_no_recall(text: &str) -> bool {
    if !is_enabled() {
        return false;
    }
    active_profile().is_some_and(|p| {
        p.prefilter_overlay
            .extra_private_no_recall_phrases
            .iter()
            .any(|phrase| matches_word_boundary(text, phrase))
    })
}

pub fn matches_extra_private_durable(text: &str) -> bool {
    if !is_enabled() {
        return false;
    }
    active_profile().is_some_and(|p| {
        p.prefilter_overlay
            .extra_private_durable_phrases
            .iter()
            .any(|phrase| matches_word_boundary(text, phrase))
    })
}

pub fn matches_extra_public_temporary(text: &str) -> bool {
    if !is_enabled() {
        return false;
    }
    active_profile().is_some_and(|p| {
        p.prefilter_overlay
            .extra_public_temporary_phrases
            .iter()
            .any(|phrase| matches_word_boundary(text, phrase))
    })
}

pub fn matches_extra_public_eligible(category: &str, text: &str) -> bool {
    if !is_enabled() {
        return false;
    }
    active_profile().is_some_and(|p| {
        p.prefilter_overlay
            .extra_public_eligible_phrases
            .get(category)
            .is_some_and(|phrases| {
                phrases
                    .iter()
                    .any(|phrase| matches_word_boundary(text, phrase))
            })
    })
}
