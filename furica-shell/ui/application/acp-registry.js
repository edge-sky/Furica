import { call } from "../infrastructure/orchestrator.js";
import { $ } from "../infrastructure/dom.js";
import { registryRelease, newer } from "../domain/configuration/acp-agents.js";

export function acpRegistry({ node, button }, agents, apply, renderCards) {
  const panel = $("acp-directory"), toggle = $("acp-browse"), status = $("acp-directory-status");
  const list = $("acp-directory-list"), search = $("acp-search"), refresh = $("acp-refresh");
  let entries = new Map(), generation = 0, pending = null;

  function render() {
    const term = search.value.trim().toLowerCase();
    const connected = new Map();
    const configs = agents();
    for (const config of configs) {
      const release = registryRelease(config);
      if (release) connected.set(release.id, { config, version: release.version });
    }
    const rows = [...entries.values()].filter(entry => [entry.name, entry.id, entry.description]
      .some(s => s.toLowerCase().includes(term))).map(entry => {
      const row = node("div"), info = node("div");
      row.className = "registry-row";
      const { config, version: installed } = connected.get(entry.id) ?? {};
      const source = { binary: "macOS", npx: "npm", uvx: "uvx" }[entry.source];
      const update = source && installed && newer(entry.version, installed);
      const version = update ? `${installed} → ${entry.version}` : installed || entry.version;
      const role = config && (config === configs[0] ? "默认" : "备用");
      info.append(node("strong", entry.name), node("span", [version, source, role].filter(Boolean).join(" · ")),
        node("p", entry.description));
      const label = pending === entry.id ? "接入中…" : update ? "更新" : config ? "已接入"
        : source ? "接入" : "暂不支持";
      const action = button(label, () => connect(entry, config));
      action.setAttribute("aria-label", `${entry.name} · ${label}`);
      action.disabled = !source || Boolean(pending) || Boolean(config && !update);
      row.append(info, action);
      return row;
    });
    if (!rows.length && entries.size) rows.push(node("p", "未找到匹配的 Agent。"));
    list.replaceChildren(...rows);
    refresh.disabled = Boolean(pending);
  }

  async function load() {
    const current = ++generation;
    pending = true;
    status.textContent = "正在读取官方目录…";
    render();
    try {
      const result = await call("acp_registry");
      if (current !== generation) return;
      if (!Array.isArray(result)) throw new Error("目录格式无效");
      entries = new Map(result.map(entry => [entry.id, entry]));
      renderCards();
      status.textContent = `共 ${entries.size} 个条目。接入将下载所选版本，保存并应用后生效。uvx 在首次启动时下载。`;
    } catch (error) {
      if (current === generation) status.textContent = `无法读取目录。${error?.message ?? error}`;
    } finally {
      if (current === generation) { pending = null; render(); }
    }
  }

  async function connect(entry, previous) {
    if (pending) return;
    const current = ++generation;
    pending = entry.id;
    status.textContent = `正在准备 ${entry.name} ${entry.version}…`;
    render();
    try {
      const config = await call("acp_registry_connect", { id: entry.id, version: entry.version });
      if (current !== generation) return;
      if (config?.agent_id !== `registry:${entry.id}` || registryRelease(config)?.version !== entry.version) {
        throw new Error("返回的版本与所选条目不一致。");
      }
      if (previous && !agents().includes(previous)) {
        status.textContent = `${entry.name} 已移除。`;
        return;
      }
      apply(config, previous);
      status.textContent = `${entry.name} ${entry.version} 已加入草稿。请按需设为默认，然后保存并应用。`;
    } catch (error) {
      if (current === generation) status.textContent = `${entry.name} 接入失败。${error?.message ?? error}`;
    } finally {
      if (current === generation) { pending = null; render(); }
    }
  }

  search.oninput = render;
  refresh.onclick = load;
  toggle.onclick = () => {
    panel.hidden = !panel.hidden;
    toggle.setAttribute("aria-expanded", String(!panel.hidden));
    if (!panel.hidden) {
      search.focus();
      if (!entries.size && !pending) return load();
      render();
    }
  };
  return {
    render,
    name(id) { return entries.get(id)?.name ?? id; },
    removed(id) {
      if (!pending && entries.has(id)) status.textContent = `${entries.get(id).name} 已从草稿移除。保存并应用后生效。`;
    },
    reset() {
      generation++;
      pending = null;
      entries.clear();
      search.value = "";
      panel.hidden = true;
      toggle.setAttribute("aria-expanded", "false");
      status.textContent = "";
    },
    get connecting() { return typeof pending === "string"; },
  };
}
