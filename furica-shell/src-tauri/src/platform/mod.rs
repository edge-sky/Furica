pub(crate) mod acp;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::MacAudio;

#[cfg(not(target_os = "macos"))]
compile_error!("furica-shell currently supports macOS only");

/// System UI belongs to the Shell, independently of Orchestrator configuration and locks.
#[tauri::command]
pub async fn select_local_path(
    window: tauri::Window,
    directory: bool,
    current: String,
    title: String,
) -> Result<Option<String>, String> {
    let current = std::ffi::CString::new(current).map_err(|_| "路径包含无效字符")?;
    let title = std::ffi::CString::new(title).map_err(|_| "标题包含无效字符")?;
    let (send, receive) = tokio::sync::oneshot::channel();
    window
        .run_on_main_thread(move || {
            let _ = send.send(macos::select_path(directory, &current, &title));
        })
        .map_err(|error| error.to_string())?;
    receive
        .await
        .map_err(|_| "系统路径选择器已关闭".to_owned())?
}
