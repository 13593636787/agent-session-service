use crate::{contract::now_ms, text_norm::fold_for_search};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
        Mutex,
    },
    thread,
};

const BOUNDARY_MARGIN: f64 = 0.06;
const IO_CHANNEL_CAPACITY: usize = 512;
const LATENCY_RING_CAP: usize = 128;

const GENERIC_TRIGGER_POLLUTANTS: &[&str] = &[
    "注意", "事项", "注意事项", "提醒", "日常", "习惯", "记录", "信息", "备注", "用户", "事情",
    "东西", "问题", "安排", "计划", "内容", "情况", "相关", "note", "notes", "info", "thing",
    "stuff", "user", "reminder", "general", "daily",
];

pub enum IoCommand {
    Write {
        path: PathBuf,
        max_bytes: u64,
        line: String,
    },
    Flush(mpsc::SyncSender<()>),
}

pub struct AsyncJsonlWriter {
    tx: SyncSender<IoCommand>,
}

impl AsyncJsonlWriter {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::sync_channel::<IoCommand>(IO_CHANNEL_CAPACITY);
        let _ = thread::Builder::new()
            .name("rsi-io-writer".to_owned())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        IoCommand::Write {
                            path,
                            max_bytes,
                            line,
                        } => {
                            let _ = write_bounded_line(&path, max_bytes, &line);
                        }
                        IoCommand::Flush(ack) => {
                            let _ = ack.send(());
                        }
                    }
                }
            });
        Self { tx }
    }

    pub fn enqueue(&self, path: PathBuf, max_bytes: u64, record: &Value) -> bool {
        let Ok(line) = serde_json::to_string(record) else {
            return false;
        };
        self.tx
            .try_send(IoCommand::Write {
                path,
                max_bytes,
                line,
            })
            .is_ok()
    }

    pub fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(IoCommand::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }
}

#[cfg(unix)]
fn restrict_dir_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_dir_mode(_path: &Path) {}

#[cfg(unix)]
fn restrict_file_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file_mode(_path: &Path) {}

fn write_bounded_line(path: &Path, max_bytes: u64, line: &str) -> bool {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
        if fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_symlink()) {
            return false;
        }
        restrict_dir_mode(parent);
    }
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return false;
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.len().saturating_add(line.len() as u64 + 1) > max_bytes {
            let rotated = path.with_extension("jsonl.prev");
            let _ = fs::remove_file(&rotated);
            if fs::rename(path, &rotated).is_err() {
                let _ = fs::remove_file(path);
            }
        }
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let Ok(mut file) = opts.open(path) else {
        return false;
    };
    restrict_file_mode(path);
    writeln!(file, "{line}").is_ok()
}

pub struct RsiStats {
    pub signals_written: AtomicU64,
    pub io_dropped: AtomicU64,
    pub manual_mutations: AtomicU64,
    pub manual_deletes: AtomicU64,
    pub boundary_events: AtomicU64,
    pub shadow_comparisons: AtomicU64,
    pub shadow_branch_flips: AtomicU64,
    pub shadow_top1_changes: AtomicU64,
    pub hot_swaps: AtomicU64,
    pub rollbacks: AtomicU64,
    pub extract_attempts: AtomicU64,
    pub extract_pass_noop: AtomicU64,
    pub extract_retries: AtomicU64,
    pub extract_ops_written: AtomicU64,
    pub recall_total: AtomicU64,
    pub recall_degraded: AtomicU64,
    pub trigger_checked: AtomicU64,
    pub trigger_low_cardinality: AtomicU64,
    pub trigger_literal_copy: AtomicU64,
    pub trigger_generic_polluted: AtomicU64,
    latencies_ms: Mutex<VecDeque<u64>>,
}

impl Default for RsiStats {
    fn default() -> Self {
        Self {
            signals_written: AtomicU64::new(0),
            io_dropped: AtomicU64::new(0),
            manual_mutations: AtomicU64::new(0),
            manual_deletes: AtomicU64::new(0),
            boundary_events: AtomicU64::new(0),
            shadow_comparisons: AtomicU64::new(0),
            shadow_branch_flips: AtomicU64::new(0),
            shadow_top1_changes: AtomicU64::new(0),
            hot_swaps: AtomicU64::new(0),
            rollbacks: AtomicU64::new(0),
            extract_attempts: AtomicU64::new(0),
            extract_pass_noop: AtomicU64::new(0),
            extract_retries: AtomicU64::new(0),
            extract_ops_written: AtomicU64::new(0),
            recall_total: AtomicU64::new(0),
            recall_degraded: AtomicU64::new(0),
            trigger_checked: AtomicU64::new(0),
            trigger_low_cardinality: AtomicU64::new(0),
            trigger_literal_copy: AtomicU64::new(0),
            trigger_generic_polluted: AtomicU64::new(0),
            latencies_ms: Mutex::new(VecDeque::with_capacity(LATENCY_RING_CAP)),
        }
    }
}

impl RsiStats {
    pub fn push_latency_ms(&self, ms: u64) {
        if let Ok(mut ring) = self.latencies_ms.lock() {
            if ring.len() >= LATENCY_RING_CAP {
                ring.pop_front();
            }
            ring.push_back(ms);
        }
    }

    pub fn p95_latency_ms(&self) -> f64 {
        let Ok(ring) = self.latencies_ms.lock() else {
            return 0.0;
        };
        if ring.is_empty() {
            return 0.0;
        }
        let mut sorted: Vec<u64> = ring.iter().copied().collect();
        sorted.sort_unstable();
        let idx = ((sorted.len() as f64 * 0.95).ceil() as usize).saturating_sub(1);
        sorted[idx.min(sorted.len() - 1)] as f64
    }

    pub fn snapshot(&self) -> Value {
        let attempts = self.extract_attempts.load(Ordering::Relaxed);
        let noop = self.extract_pass_noop.load(Ordering::Relaxed);
        let retries = self.extract_retries.load(Ordering::Relaxed);
        let ops = self.extract_ops_written.load(Ordering::Relaxed);
        let muts = self.manual_mutations.load(Ordering::Relaxed);
        let dels = self.manual_deletes.load(Ordering::Relaxed);
        let trig_checked = self.trigger_checked.load(Ordering::Relaxed);
        let trig_low = self.trigger_low_cardinality.load(Ordering::Relaxed);
        let trig_lit = self.trigger_literal_copy.load(Ordering::Relaxed);
        let trig_gen = self.trigger_generic_polluted.load(Ordering::Relaxed);
        let pass_noop_rate = if attempts > 0 {
            noop as f64 / attempts as f64
        } else {
            0.0
        };
        let retry_rate = if attempts > 0 {
            retries as f64 / attempts as f64
        } else {
            0.0
        };
        let manual_delete_rate = if dels > 0 {
            dels as f64 / ops.max(dels) as f64
        } else {
            0.0
        };
        json!({
            "signals_written": self.signals_written.load(Ordering::Relaxed),
            "io_dropped": self.io_dropped.load(Ordering::Relaxed),
            "manual_mutations": muts,
            "manual_deletes": dels,
            "boundary_events": self.boundary_events.load(Ordering::Relaxed),
            "shadow_comparisons": self.shadow_comparisons.load(Ordering::Relaxed),
            "shadow_branch_flips": self.shadow_branch_flips.load(Ordering::Relaxed),
            "shadow_top1_changes": self.shadow_top1_changes.load(Ordering::Relaxed),
            "hot_swaps": self.hot_swaps.load(Ordering::Relaxed),
            "rollbacks": self.rollbacks.load(Ordering::Relaxed),
            "extract_attempts": attempts,
            "extract_pass_noop": noop,
            "extract_retries": retries,
            "extract_ops_written": ops,
            "recall_total": self.recall_total.load(Ordering::Relaxed),
            "recall_degraded": self.recall_degraded.load(Ordering::Relaxed),
            "trigger_checked": trig_checked,
            "trigger_low_cardinality": trig_low,
            "trigger_literal_copy": trig_lit,
            "trigger_generic_polluted": trig_gen,
            "derived": {
                "pass_noop_rate": (pass_noop_rate * 10000.0).round() / 10000.0,
                "retry_rate": (retry_rate * 10000.0).round() / 10000.0,
                "manual_delete_rate": (manual_delete_rate * 10000.0).round() / 10000.0,
                "p95_latency_ms": self.p95_latency_ms(),
                "trigger_low_cardinality_rate": if trig_checked > 0 { ((trig_low as f64 / trig_checked as f64) * 10000.0).round() / 10000.0 } else { 0.0 },
                "trigger_literal_copy_rate": if trig_checked > 0 { ((trig_lit as f64 / trig_checked as f64) * 10000.0).round() / 10000.0 } else { 0.0 },
                "trigger_generic_pollution_rate": if trig_checked > 0 { ((trig_gen as f64 / trig_checked as f64) * 10000.0).round() / 10000.0 } else { 0.0 },
            }
        })
    }
}

pub fn record_manual_memory_mutation(
    memory_kind: &str,
    op: &str,
    category: Option<&str>,
    is_kv: bool,
    security_tier: &str,
) {
    if !crate::rsi::is_enabled() {
        return;
    }
    crate::rsi::with_runtime(|rt| {
        let version = rt.active_version();
        let record = json!({
            "ts_ms": now_ms(),
            "kind": "manual_memory_mutation",
            "harness_version": version,
            "memory_kind": memory_kind,
            "op": op,
            "category": category,
            "is_kv": is_kv,
            "security_tier": security_tier,
        });
        rt.stats.manual_mutations.fetch_add(1, Ordering::Relaxed);
        if op == "delete" || op == "clear_all" {
            rt.stats.manual_deletes.fetch_add(1, Ordering::Relaxed);
        }
        if rt.writer.enqueue(
            rt.signals_path(),
            rt.config.signals_max_file_bytes,
            &record,
        ) {
            rt.stats.signals_written.fetch_add(1, Ordering::Relaxed);
        } else {
            rt.stats.io_dropped.fetch_add(1, Ordering::Relaxed);
        }
    });
}

pub fn record_extract_outcome(ops_count: usize, retried: bool) {
    if !crate::rsi::is_enabled() {
        return;
    }
    crate::rsi::with_runtime(|rt| {
        rt.stats.extract_attempts.fetch_add(1, Ordering::Relaxed);
        if ops_count == 0 {
            rt.stats.extract_pass_noop.fetch_add(1, Ordering::Relaxed);
        } else {
            rt.stats
                .extract_ops_written
                .fetch_add(ops_count as u64, Ordering::Relaxed);
        }
        if retried {
            rt.stats.extract_retries.fetch_add(1, Ordering::Relaxed);
        }
    });
}

pub fn lint_emitted_private_triggers(text: &str, triggers: &[String]) {
    if !crate::rsi::is_enabled() {
        return;
    }
    let folded_text = fold_for_search(text);
    let clean: Vec<String> = triggers
        .iter()
        .map(|s| fold_for_search(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    let low_card = clean.len() < 3;
    let literal_hits = clean
        .iter()
        .filter(|t| folded_text.contains(t.as_str()))
        .count();
    let mostly_literal = !clean.is_empty() && (literal_hits * 3 >= clean.len() * 2);
    let has_generic = clean
        .iter()
        .any(|t| GENERIC_TRIGGER_POLLUTANTS.contains(&t.as_str()));
    crate::rsi::with_runtime(|rt| {
        rt.stats.trigger_checked.fetch_add(1, Ordering::Relaxed);
        if low_card {
            rt.stats
                .trigger_low_cardinality
                .fetch_add(1, Ordering::Relaxed);
        }
        if mostly_literal {
            rt.stats.trigger_literal_copy.fetch_add(1, Ordering::Relaxed);
        }
        if has_generic {
            rt.stats
                .trigger_generic_polluted
                .fetch_add(1, Ordering::Relaxed);
        }
    });
}

pub fn record_recall_metrics(latency_ms: u64, degraded: bool) {
    if !crate::rsi::is_enabled() {
        return;
    }
    crate::rsi::with_runtime(|rt| {
        rt.stats.recall_total.fetch_add(1, Ordering::Relaxed);
        if degraded {
            rt.stats.recall_degraded.fetch_add(1, Ordering::Relaxed);
        }
        rt.stats.push_latency_ms(latency_ms);
    });
}

#[allow(clippy::too_many_arguments)]
pub fn maybe_record_recall_boundary(
    harness_version: &str,
    mode: &str,
    branch: &str,
    max_cur_norm: f64,
    norm_cur_floor: f64,
    max_ctx_norm: f64,
    norm_ctx_floor: f64,
    has_pronoun: bool,
    cur_clean_token_count: usize,
    intersection_count: usize,
    single_bigram_override: bool,
    pronoun_zero_intersection_override: bool,
    top_id: Option<&str>,
) {
    if !crate::rsi::is_enabled() {
        return;
    }
    let near_cur = (max_cur_norm - norm_cur_floor).abs() <= BOUNDARY_MARGIN;
    let near_ctx = (max_ctx_norm - norm_ctx_floor).abs() <= BOUNDARY_MARGIN;
    if !near_cur
        && !near_ctx
        && !single_bigram_override
        && !pronoun_zero_intersection_override
    {
        return;
    }
    crate::rsi::with_runtime(|rt| {
        let record = json!({
            "ts_ms": now_ms(),
            "kind": "recall_boundary",
            "harness_version": harness_version,
            "mode": mode,
            "branch": branch,
            "max_cur_norm": (max_cur_norm * 10000.0).round() / 10000.0,
            "norm_cur_floor": norm_cur_floor,
            "max_ctx_norm": (max_ctx_norm * 10000.0).round() / 10000.0,
            "norm_ctx_floor": norm_ctx_floor,
            "has_pronoun": has_pronoun,
            "cur_clean_token_count": cur_clean_token_count,
            "intersection_count": intersection_count,
            "single_bigram_override": single_bigram_override,
            "pronoun_zero_intersection_override": pronoun_zero_intersection_override,
            "top_id": top_id,
        });
        rt.stats.boundary_events.fetch_add(1, Ordering::Relaxed);
        if rt.writer.enqueue(
            rt.signals_path(),
            rt.config.signals_max_file_bytes,
            &record,
        ) {
            rt.stats.signals_written.fetch_add(1, Ordering::Relaxed);
        } else {
            rt.stats.io_dropped.fetch_add(1, Ordering::Relaxed);
        }
    });
}
