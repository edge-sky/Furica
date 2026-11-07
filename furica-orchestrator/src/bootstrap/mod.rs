use crate::{
    Error, Orchestrator, Result, configuration::application::OrchestratorConfig,
    infrastructure::sqlite::ConfigStore,
};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

pub fn prepare_directory(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).map_err(|_| Error::storage())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| Error::storage())?;
    }
    Ok(())
}

pub async fn start(
    data_dir: PathBuf,
    initial: Option<PathBuf>,
) -> Result<(Arc<Orchestrator>, ConfigStore, String)> {
    start_inner(data_dir, initial, true).await
}

/// Embedded clients do not open a listener or require an HTTP access token.
/// Directory ownership, configuration and recovery are identical to standalone mode.
pub async fn start_embedded(
    data_dir: PathBuf,
    initial: Option<PathBuf>,
) -> Result<Arc<Orchestrator>> {
    let (orchestrator, _, _) = start_inner(data_dir, initial, false).await?;
    Ok(orchestrator)
}

async fn start_inner(
    data_dir: PathBuf,
    initial: Option<PathBuf>,
    http_enabled: bool,
) -> Result<(Arc<Orchestrator>, ConfigStore, String)> {
    let data_dir = if data_dir.is_absolute() {
        data_dir
    } else {
        std::env::current_dir()
            .map_err(|_| Error::config())?
            .join(data_dir)
    };
    prepare_directory(&data_dir)?;
    // Acquire before accessing the session database. A second process must not
    // overwrite the live orchestrator's data while discovering that its port is busy.
    let directory_lock = tokio::task::spawn_blocking({
        // Retain the established filename so existing binaries contend for the same lock.
        let path = data_dir.join(".host.lock.sqlite3");
        move || {
            let connection = rusqlite::Connection::open(path).map_err(|_| Error::storage())?;
            connection.execute_batch("BEGIN EXCLUSIVE").map_err(|_| {
                Error::new(
                    503,
                    "orchestrator_data_in_use",
                    "another orchestrator owns this data directory",
                )
            })?;
            Ok::<_, Error>(connection)
        }
    })
    .await
    .map_err(|_| Error::storage())??;
    let (store, config) = tokio::task::spawn_blocking({
        let dir = data_dir.clone();
        move || {
            let config = initial
                .map(|path| {
                    let mut bytes = Vec::new();
                    std::fs::File::open(path)
                        .map_err(|_| Error::config())?
                        .take(1024 * 1024 + 1)
                        .read_to_end(&mut bytes)
                        .map_err(|_| Error::config())?;
                    if bytes.len() > 1024 * 1024 {
                        return Err(Error::config());
                    }
                    serde_json::from_slice::<OrchestratorConfig>(&bytes)
                        .map_err(|_| Error::config())
                })
                .transpose()?;
            ConfigStore::open(dir.join("configuration.sqlite3"), config.as_ref())
        }
    })
    .await
    .map_err(|_| Error::storage())??;
    std::fs::create_dir_all(&config.workspace).map_err(|_| Error::config())?;
    let token = if http_enabled {
        config.http.token.clone()
    } else {
        String::new()
    };
    if http_enabled && token.len() < 32 {
        return Err(Error::new(
            400,
            "weak_access_token",
            "orchestrator access token must contain at least 32 bytes",
        )
        .with_field("http.token"));
    }
    let components = crate::infrastructure::components::load(&config, &data_dir).await?;
    let path = data_dir.join("configuration.sqlite3");
    let orchestrator = Orchestrator::new(components, path).await?;
    orchestrator.hold_directory_lock(directory_lock).await;
    if let Err(error) = orchestrator.flush().await {
        let _ = orchestrator.shutdown().await;
        return Err(error);
    }
    Ok((orchestrator, store, token))
}
