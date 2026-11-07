export const call = (operation, args = {}) => window.__TAURI__.core.invoke("orchestrator_call", { operation, args });
export const listen = (name, handler) => window.__TAURI__.event.listen(name, ({ payload }) => handler(payload));
