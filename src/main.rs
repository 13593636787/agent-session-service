use agent_session_service::{
    api::ApiState,
    config::Config,
    error::{Error, Result},
    langfuse::LangfuseClient,
    lifecycle::Maintenance,
    model::QwenModel,
    recall::Recall,
    server,
    shared::Policy,
    store::Store,
};
use std::{
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Notify, task::JoinSet};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into()))
        .init();
    if let Err(error) = run().await {
        tracing::error!(stage="service",code=%error);
        std::process::exit(1)
    }
}
fn private_parent(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    let parent = path.parent().ok_or(Error::Invalid("missing_parent"))?;
    if !parent.exists() {
        if let Some(gp) = parent.parent() {
            if !gp.exists() {
                std::fs::create_dir_all(gp).map_err(|_| Error::Storage)?;
            }
        }
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(parent)
            .map_err(|_| Error::Storage)?;
    }
    if let Ok(db_meta) = std::fs::symlink_metadata(path) {
        if !db_meta.is_file() || db_meta.file_type().is_symlink() {
            return Err(Error::Invalid("invalid_database_path"));
        }
    }
    let meta = std::fs::symlink_metadata(parent).map_err(|_| Error::Storage)?;
    let uid = std::fs::metadata("/proc/self")
        .map_err(|_| Error::Storage)?
        .uid();
    if !meta.is_dir() || meta.uid() != uid || meta.permissions().mode() & 0o077 != 0 {
        return Err(Error::Invalid("database_directory_must_be_private"));
    }
    Ok(())
}
fn socket_parent(path: &Path) -> Result<()> {
    let parent = path.parent().ok_or(Error::Invalid("missing_parent"))?;
    if !parent.exists() {
        std::fs::create_dir_all(parent).map_err(|_| Error::Storage)?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o750))
            .map_err(|_| Error::Storage)?;
    }
    let meta = std::fs::symlink_metadata(parent).map_err(|_| Error::Storage)?;
    if !meta.is_dir() || meta.permissions().mode() & 0o022 != 0 {
        return Err(Error::Invalid("socket_directory_insecure"));
    }
    Ok(())
}
async fn run() -> Result<()> {
    let cli = agent_session_service::config::CliOverrides::parse_args(std::env::args())?;
    let source = agent_session_service::config::read_bounded_regular_file(
        &cli.config_path,
        65536,
        "config_unreadable",
        "config_too_large",
    )?;
    let mut config = Config::parse_unvalidated(&source)?;
    config.apply_overrides(&cli)?;
    if config.rsi.enabled {
        agent_session_service::rsi::init(&config.rsi)?;
    }
    let policy = Arc::new(if let Some(path) = &config.memory_policy_path {
        let text = agent_session_service::config::read_bounded_regular_file(
            path,
            65536,
            "memory_policy_unreadable",
            "memory_policy_too_large",
        )?;
        Policy::parse(&text)?
    } else {
        Policy::defaults()?
    });
    private_parent(&config.database_path)?;
    let public_agent_id = config
        .agents
        .iter()
        .find(|agent| agent.public_writer)
        .map(|agent| agent.agent_id.clone())
        .ok_or(Error::Invalid("public_writer_required"))?;
    let default_lang =
        agent_session_service::lang::Lang::parse_strict(&config.default_lang)
            .unwrap_or(agent_session_service::lang::Lang::ZhHans);
    let langfuse = LangfuseClient::from_config_with_policy(&config.langfuse, Some(policy.clone()));
    let store = Store::open_with_public_agent(&config.database_path, public_agent_id)
        .await?
        .with_dream_enabled(config.maintenance.dream_enabled)
        .with_summary_enabled(config.maintenance.summary_enabled)
        .with_summary_max_bytes(config.maintenance.summary_max_bytes)
        .with_default_lang(default_lang)
        .with_langfuse(langfuse.clone());
    std::fs::set_permissions(
        &config.database_path,
        std::fs::Permissions::from_mode(0o600),
    )
    .map_err(|_| Error::Storage)?;
    let model = Arc::new(
        QwenModel::with_maintenance_workers(config.model.clone(), config.maintenance.workers)?
            .with_langfuse(langfuse.clone()),
    );
    let recall = Arc::new(
        Recall::new(store.clone(), model.clone(), config.recall.clone())?
            .with_default_lang(default_lang),
    );
    let wake = Arc::new(Notify::new());
    let worker = Arc::new(Maintenance {
        store: store.clone(),
        model,
        policy,
        config: config.maintenance.clone(),
        wake: wake.clone(),
    });
    let cancel = CancellationToken::new();
    let mut listeners = Vec::new();
    let mut guards = Vec::new();
    for caller in config.agents {
        socket_parent(&caller.socket_path)?;
        let (listener, guard) = server::bind(&caller.socket_path).await?;
        if caller.admin {
            std::fs::set_permissions(&caller.socket_path, std::fs::Permissions::from_mode(0o600))
                .map_err(|_| Error::Storage)?;
        }
        guards.push(guard);
        let state = ApiState {
            store: store.clone(),
            recall: recall.clone(),
            caller,
            wake: wake.clone(),
            request_timeout: Duration::from_millis(config.request_timeout_ms),
            model_socket: config.model.socket_path.clone(),
        };
        listeners.push((listener, state));
    }
    let mut tasks = JoinSet::new();
    for (listener, state) in listeners {
        let stop = cancel.clone();
        let capacity = config.max_connections;
        tasks.spawn(async move { server::serve(listener, state, capacity, stop).await });
    }
    let mut worker_kinds: Vec<&'static str> =
        std::iter::repeat_n("memory", config.maintenance.workers).collect();
    if config.maintenance.summary_enabled {
        worker_kinds.push("summary");
    }
    for kind in worker_kinds {
        let worker = worker.clone();
        let stop = cancel.clone();
        tasks.spawn(async move {
            worker.run(stop, kind).await;
            Ok(())
        });
    }
    {
        let cleanup_store = store.clone();
        let stop = cancel.clone();
        tasks.spawn(async move {
            let mut delay = Duration::from_secs(60);
            loop {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    _ = tokio::time::sleep(delay) => {
                        delay = Duration::from_secs(900);
                        let now = agent_session_service::contract::now_ms();
                        match cleanup_store.cleanup_expired_records_with_cancel(now, &stop).await {
                            Ok(report) => {
                                if report.expired_entries > 0
                                    || report.superseded_entries > 0
                                    || report.expired_tombstones > 0
                                    || report.expired_private_memories > 0
                                {
                                    tracing::info!(
                                        stage = "cleanup",
                                        expired_entries = report.expired_entries,
                                        superseded_entries = report.superseded_entries,
                                        expired_tombstones = report.expired_tombstones,
                                        expired_private_memories = report.expired_private_memories
                                    );
                                }
                                if let Err(err) = cleanup_store.wal_checkpoint_passive().await {
                                    tracing::warn!(stage = "wal_checkpoint", code = %err);
                                }
                            }
                            Err(err) => {
                                tracing::warn!(stage = "cleanup", code = %err);
                            }
                        }
                    }
                }
            }
            Ok(())
        });
    }
    tracing::info!(stage = "service", status = "started");
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|_| Error::Storage)?;
    let unexpected = tokio::select! {
        _=tokio::signal::ctrl_c()=>false,_ =terminate.recv()=>false,
        result=tasks.join_next()=>{tracing::error!(stage="service",status="task_stopped",unexpected=true);if let Some(Ok(Err(error)))=result {tracing::error!(stage="service",code=%error);}true}
    };
    cancel.cancel();
    drop(guards);
    if tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(stage = "shutdown", status = "task_error", code = %error);
                }
                Err(_) => {
                    tracing::warn!(stage = "shutdown", status = "task_failed");
                }
            }
        }
    })
    .await
    .is_err()
    {
        tracing::warn!(stage = "shutdown", status = "drain_timeout_aborting");
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
    if let Err(error) = store.flush_touches().await {
        tracing::warn!(
            stage = "shutdown",
            code = %error,
            "failed to flush buffered memory touches"
        );
    }
    if config.rsi.enabled {
        let _ = tokio::task::spawn_blocking(agent_session_service::rsi::flush_io).await;
    }
    langfuse.shutdown().await;
    tracing::info!(stage = "service", status = "stopped");
    if unexpected {
        Err(Error::Storage)
    } else {
        Ok(())
    }
}
