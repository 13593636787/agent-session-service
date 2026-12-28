use crate::{
    api::{router, ApiState},
    error::{Error, Result},
};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    sync::Semaphore,
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

pub struct SocketGuard {
    path: PathBuf,
    inode: u64,
}
impl Drop for SocketGuard {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.ino() == self.inode && m.file_type().is_socket())
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
pub async fn bind(path: &Path) -> Result<(UnixListener, SocketGuard)> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if !metadata.file_type().is_socket() {
            return Err(Error::Invalid("socket_path_exists"));
        }
        let own_uid = std::fs::metadata("/proc/self")
            .map_err(|_| Error::Storage)?
            .uid();
        if metadata.uid() != own_uid {
            return Err(Error::Forbidden);
        }
        match tokio::time::timeout(Duration::from_millis(500), UnixStream::connect(path)).await {
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                std::fs::remove_file(path).map_err(|_| Error::Storage)?
            }
            _ => return Err(Error::Conflict("socket_in_use")),
        }
    }
    let listener = UnixListener::bind(path).map_err(|_| Error::Storage)?;
    let guard = SocketGuard {
        path: path.to_path_buf(),
        inode: std::fs::symlink_metadata(path)
            .map_err(|_| Error::Storage)?
            .ino(),
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))
        .map_err(|_| Error::Storage)?;
    Ok((listener, guard))
}
fn is_connection_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::Interrupted
    )
}

pub async fn serve(
    listener: UnixListener,
    state: ApiState,
    max_connections: usize,
    cancel: CancellationToken,
) -> Result<()> {
    let app = router(state.clone());
    let slots = Arc::new(Semaphore::new(max_connections));
    let mut tasks = JoinSet::new();
    let mut rejected_connections: u64 = 0;
    loop {
        tokio::select! {
            _=cancel.cancelled()=>break,
            Some(result)=tasks.join_next(),if !tasks.is_empty()=>{if result.is_err(){tracing::warn!(stage="http_connection",status="task_failed");}},
            result=listener.accept()=>{
                let (stream, _) = match result {
                    Ok(pair) => pair,
                    Err(err) => {
                        tracing::warn!(
                            stage = "accept",
                            agent_id = %state.caller.agent_id,
                            error = %err,
                            kind = ?err.kind(),
                        );
                        if !is_connection_error(&err) {
                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                            }
                        }
                        continue;
                    }
                };
                let Ok(peer)=stream.peer_cred() else {continue};
                if !state.caller.allowed_uids.contains(&peer.uid()){continue}
                let Ok(permit)=slots.clone().try_acquire_owned() else {
                    rejected_connections = rejected_connections.saturating_add(1);
                    if rejected_connections == 1 || rejected_connections.is_multiple_of(64) {
                        tracing::warn!(
                            stage = "accept",
                            agent_id = %state.caller.agent_id,
                            status = "max_connections_reached",
                            max_connections,
                            rejected_connections
                        );
                    }
                    continue;
                };
                let service=TowerToHyperService::new(app.clone());
                let limit=state.request_timeout+Duration::from_secs(1);
                tasks.spawn(async move {
                    let _permit=permit;
                    let mut builder=http1::Builder::new();
                    builder.keep_alive(false).timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(2)).max_buf_size(32*1024);
                    let _=tokio::time::timeout(limit,builder.serve_connection(TokioIo::new(stream),service)).await;
                });
            }
        }
    }
    if tokio::time::timeout(Duration::from_secs(5), async {
        while tasks.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_connection_error;
    use std::io::{Error, ErrorKind};

    #[test]
    fn accept_error_classification_separates_peer_drops_from_resource_pressure() {
        for kind in [
            ErrorKind::ConnectionRefused,
            ErrorKind::ConnectionAborted,
            ErrorKind::ConnectionReset,
            ErrorKind::Interrupted,
        ] {
            assert!(is_connection_error(&Error::from(kind)), "{kind:?}");
        }
        for raw in [23, 24] {
            assert!(!is_connection_error(&Error::from_raw_os_error(raw)), "{raw}");
        }
    }
}
