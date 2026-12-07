use agent_session_service::{
    api::ApiState,
    config::Config,
    error::{Error, Result},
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
    let parent = path.parent().ok_or(Error::Invalid("missing_parent"))?;
    if !parent.exists() {
        std::fs::create_dir_all(parent).map_err(|_| Error::Storage)?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| Error::Storage)?;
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
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 || args[1] != "--config" {
        return Err(Error::Invalid("usage_ug_agent_sessiond_--config_path"));
    }
    let source =
        std::fs::read_to_string(&args[2]).map_err(|_| Error::Invalid("config_unreadable"))?;
    if source.len() > 65536 {
        return Err(Error::Invalid("config_too_large"));
    }
    let config = Config::parse(&source)?;
    let policy = if let Some(path) = &config.memory_policy_path {
        let text = std::fs::read_to_string(path)
            .map_err(|_| Error::Invalid("memory_policy_unreadable"))?;
        if text.len() > 65536 {
            return Err(Error::Invalid("memory_policy_too_large"));
        }
        Policy::parse(&text)?
    } else {
        Policy::defaults()?
    };
    private_parent(&config.database_path)?;
    let public_agent_id = config
        .agents
        .iter()
        .find(|agent| agent.public_writer)
        .map(|agent| agent.agent_id.clone())
        .ok_or(Error::Invalid("public_writer_required"))?;
    let store = Store::open_with_public_agent(&config.database_path, public_agent_id)
        .await?
        .with_dream_enabled(config.maintenance.dream_enabled);
    std::fs::set_permissions(
        &config.database_path,
        std::fs::Permissions::from_mode(0o600),
    )
    .map_err(|_| Error::Storage)?;
    let model = Arc::new(QwenModel::with_maintenance_workers(
        config.model.clone(),
        config.maintenance.workers,
    )?);
    let recall = Arc::new(Recall::new(
        store.clone(),
        model.clone(),
        config.recall.clone(),
    )?);
    let wake = Arc::new(Notify::new());
    let worker = Arc::new(Maintenance {
        store: store.clone(),
        model,
        policy: Arc::new(policy),
        config: config.maintenance.clone(),
        wake: wake.clone(),
    });
    let cancel = CancellationToken::new();
    let mut listeners = Vec::new();
    let mut guards = Vec::new();
    // All listeners bind successfully before starting any writer/worker.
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
    for kind in
        std::iter::repeat_n("memory", config.maintenance.workers).chain(std::iter::once("summary"))
    {
        let worker = worker.clone();
        let stop = cancel.clone();
        tasks.spawn(async move {
            worker.run(stop, kind).await;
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
    while let Some(result) = tasks.join_next().await {
        if result.is_err() {
            tracing::warn!(stage = "shutdown", status = "task_failed");
        }
    }
    drop(guards);
    tracing::info!(stage = "service", status = "stopped");
    if unexpected {
        Err(Error::Storage)
    } else {
        Ok(())
    }
}
