// The editable connection exists only while the user is adding an agent.
export function manualAgentForm(draft, path, { node, button, input, field, bind, pathInput }, cancel) {
  const config = draft.config, form = node("fieldset"), grid = node("div");
  form.append(node("legend", "连接 Agent"));
  grid.className = "config-grid";
  grid.append(
    field(`${path}.agent_id`, "Agent ID", config.agent_id, (v) => { config.agent_id = v; }, "text", true),
    pathInput("ACP 可执行文件", config.command, (v) => { config.command = v; }, false, `${path}.command`),
  );
  const args = input("启动参数（JSON 字符串数组）", draft.argsText, (v) => { draft.argsText = v; });
  grid.append(bind(`${path}.args`, args, (value) => {
    try {
      const parsed = JSON.parse(value);
      if (Array.isArray(parsed) && parsed.every((arg) => typeof arg === "string")) return "";
    } catch { /* The field keeps the user's draft until it is valid. */ }
    return '请填写 JSON 字符串数组，例如 ["acp"]。';
  }));
  const advanced = node("details");
  advanced.append(node("summary", "认证与超时"));
  advanced.append(field(`${path}.auth_method`, "认证方式 ID", config.auth_method, (v) => { config.auth_method = v || null; }));
  for (const [key, label, initial] of [
    ["handshake_timeout_ms", "握手超时", 15000], ["run_timeout_ms", "执行超时", 600000],
    ["cancel_timeout_ms", "取消超时", 5000], ["idle_timeout_ms", "空闲超时", 1800000],
  ]) {
    advanced.append(field(`${path}.${key}`, `${label}（毫秒）`, config[key] ?? initial, (v) => { config[key] = v; }, "number"));
  }
  form.append(grid, advanced, button("取消", cancel));
  return form;
}
