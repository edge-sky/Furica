mod application;
mod platform;

use application::ShellState;
use std::{
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
};
use tauri::Manager;

async fn start(
    directory: PathBuf,
) -> Result<Arc<furica_orchestrator::Orchestrator>, Box<dyn std::error::Error>> {
    furica_orchestrator::bootstrap::prepare_directory(&directory)?;
    // Create the editable prompt once; never overwrite a user's existing prompt.
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join("system-prompt.toml"))
    {
        Ok(mut file) => file.write_all(include_bytes!(
            "../../../furica-orchestrator/system-prompt.toml"
        ))?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    // Create the editable item list once; never overwrite a user's existing file.
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join("config-items.toml"))
    {
        Ok(mut file) => file.write_all(include_bytes!(
            "../../../furica-orchestrator/config-items.toml"
        ))?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    let initial = std::env::var_os("FURICA_INITIAL_CONFIG").map(PathBuf::from);
    match furica_orchestrator::bootstrap::start_embedded(directory.clone(), initial).await {
        Ok(orchestrator) => Ok(orchestrator),
        Err(error) if error.code == "initialization_required" => {
            let path = directory.join("shell-initial.json");
            let config = serde_json::json!({"workspace":directory.join("workspace")});
            std::fs::write(&path, serde_json::to_vec_pretty(&config)?)?;
            Ok(furica_orchestrator::bootstrap::start_embedded(directory, Some(path)).await?)
        }
        Err(error) => Err(error.into()),
    }
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let directory = std::env::var_os("FURICA_DATA_DIR")
                .map(PathBuf::from)
                .unwrap_or(app.path().app_data_dir()?);
            let orchestrator = tauri::async_runtime::block_on(start(directory))?;
            let state = ShellState::new(orchestrator);
            state.forward_events(app.handle().clone());
            app.manage(state);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            application::orchestrator_call,
            platform::select_local_path
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                // macOS otherwise keeps the application alive after its last window closes.
                window.app_handle().exit(0);
            }
        })
        .build(tauri::generate_context!())
        .expect("无法启动 Furica")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { api, .. } = event {
                let state = app.state::<Arc<ShellState>>().inner().clone();
                if !state.stopped.load(Ordering::Acquire) {
                    api.prevent_exit();
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(error) = state.shutdown().await {
                            eprintln!("Furica cleanup: {error}");
                            app.exit(1);
                        } else {
                            app.exit(0);
                        }
                    });
                }
            }
        });
}
