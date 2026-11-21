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

/// Open the data directory, restore persisted state, and start the embedded runtime.
pub async fn start_embedded(
    data_dir: PathBuf,
    initial: Option<PathBuf>,
) -> Result<Arc<Orchestrator>> {
    let data_dir = if data_dir.is_absolute() {
        data_dir
    } else {
        std::env::current_dir()
            .map_err(|_| Error::config())?
            .join(data_dir)
    };
    prepare_directory(&data_dir)?;
    // Acquire before accessing the session database so only one process can use it.
    let directory_lock = tokio::task::spawn_blocking({
        // Retain the established filename so existing binaries contend for the same lock.
        let path = data_dir.join(".host.lock.sqlite3");
        move || {
            let connection = rusqlite::Connection::open(path).map_err(|_| Error::storage())?;
            connection.execute_batch("BEGIN EXCLUSIVE").map_err(|_| {
                Error::retryable(
                    "orchestrator_data_in_use",
                    "another orchestrator owns this data directory",
                )
            })?;
            Ok::<_, Error>(connection)
        }
    })
    .await
    .map_err(|_| Error::storage())??;
    let path = data_dir.join("configuration.sqlite3");
    let config = tokio::task::spawn_blocking({
        let path = path.clone();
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
            let (_, config) = ConfigStore::open(path, config.as_ref())?;
            Ok::<_, Error>(config)
        }
    })
    .await
    .map_err(|_| Error::storage())??;
    std::fs::create_dir_all(&config.workspace).map_err(|_| Error::config())?;
    let components = crate::infrastructure::components::load(&config, &data_dir).await?;
    let orchestrator = Orchestrator::new(components, path).await?;
    orchestrator.hold_directory_lock(directory_lock).await;
    if let Err(error) = orchestrator.flush().await {
        let _ = orchestrator.shutdown().await;
        return Err(error);
    }
    Ok(orchestrator)
}
