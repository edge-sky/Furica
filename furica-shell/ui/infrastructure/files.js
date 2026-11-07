export const selectLocalPath = (directory, current, title) =>
  window.__TAURI__.core.invoke("select_local_path", { directory, current, title });
