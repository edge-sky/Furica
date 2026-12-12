import { call } from "../infrastructure/orchestrator.js";
import { $ } from "../infrastructure/dom.js";
import { manualAgentForm } from "./acp-manual.js";

export function acpSettings(controls) {
  const { node, button, forget } = controls;
  let agents = [], presets = [], draft = null, generation = 0;
  const selectionUpdates = [];
  const pathAt = (i) => i === 0 ? "acp" : `acp_fallbacks[${i - 1}]`;

  function refreshSelection() {
    for (const update of selectionUpdates) update();
    if (draft) renderForm();
  }

  function detectionHint({ binary, agent_id, installed, binary_found }) {
    const hint = node("div");
    hint.className = "acp-status";
    if (binary_found) {
      hint.textContent = `已找到 ${binary}，请检查文件的执行权限。`;
    } else if (binary !== agent_id) {
      hint.textContent = installed
        ? `已检测到 CLI，未找到 ACP 适配器 ${binary}。`
        : `未找到 ACP 适配器 ${binary}。`;
      const guide = node("details");
      guide.append(node("summary", "安装指引"), node("div", "在终端运行以下命令，完成后点击「重新检测」。"),
        node("code", `npm install -g @agentclientprotocol/${binary}`));
      hint.append(guide);
    } else {
      hint.textContent = `未找到 ${binary}。请安装 CLI 或检查 PATH。`;
    }
    return hint;
  }

  function card(name, config, preset) {
    const element = node("div"), actions = node("div");
    element.className = "acp-card";
    element.setAttribute("role", "group");
    element.setAttribute("aria-label", name);
    element.append(node("strong", name));
    actions.className = "acp-actions";
    if (preset && !preset.command) element.append(detectionHint(preset));
    if (preset?.command || (preset && config)) {
      const label = node("label", "启用"), control = node("input");
      label.className = "acp-enable";
      control.type = "checkbox";
      control.setAttribute("role", "switch");
      control.setAttribute("aria-label", `${name} · 启用`);
      control.checked = Boolean(config);
      control.onchange = () => {
        if (control.checked) {
          config = { agent_id: preset.agent_id, command: preset.command, args: [...preset.args] };
          agents.push(config);
        } else {
          agents = agents.filter((a) => a !== config);
          config = null;
          if (!preset.command) label.hidden = true;
        }
        refreshSelection();
      };
      label.append(control);
      actions.append(label);
    }
    if (!preset) actions.append(node("span", "启用"));
    if (config || preset?.command) {
      const selectDefault = button("设为默认", () => {
        if (!config || config === agents[0]) return;
        agents = [config, ...agents.filter((a) => a !== config)];
        refreshSelection();
      });
      selectDefault.className = "acp-default";
      const update = () => {
        const isDefault = Boolean(config && config === agents[0]);
        selectDefault.textContent = isDefault ? "默认" : "设为默认";
        selectDefault.setAttribute("aria-label", `${name} · ${selectDefault.textContent}`);
        element.dataset.default = String(isDefault);
        selectDefault.hidden = !config;
        selectDefault.setAttribute("aria-pressed", String(isDefault));
      };
      selectionUpdates.push(update);
      update();
      actions.append(selectDefault);
    }
    if (!preset) actions.append(button("删除", () => {
      agents = agents.filter((a) => a !== config);
      render();
    }));
    if (actions.children.length) element.append(actions);
    return element;
  }

  function renderForm() {
    forget("acp"); forget("acp_fallbacks");
    const form = $("acp-manual");
    form.hidden = !draft;
    $("acp-connect").disabled = Boolean(draft);
    $("acp-connect").setAttribute("aria-expanded", String(Boolean(draft)));
    form.replaceChildren(...(draft ? [manualAgentForm(draft, pathAt(agents.length), controls, () => {
      draft = null; renderForm(); $("acp-connect").focus();
    })] : []));
  }

  function renderCards() {
    selectionUpdates.length = 0;
    const manual = new Set(agents);
    const cards = presets.map((preset) => {
      const config = agents.find((a) => a.agent_id === preset.agent_id
        && a.command.split("/").pop() === preset.binary
        && JSON.stringify(a.args ?? []) === JSON.stringify(preset.args));
      if (config) manual.delete(config);
      return card(preset.name, config, preset);
    });
    for (const config of manual) cards.push(card(config.agent_id, config, null));
    $("acp-agents").replaceChildren(...cards);
  }

  function render() {
    renderCards();
    renderForm();
  }

  async function detect() {
    const current = ++generation;
    const retry = $("acp-detect"), feedback = $("acp-feedback");
    retry.disabled = true;
    feedback.textContent = "正在检测本机的 ACP 程序…";
    try {
      const found = await call("acp_detect");
      if (current !== generation) return;
      if (!Array.isArray(found)) throw new Error("Invalid ACP detection result");
      presets = found;
      renderCards();
      const count = found.filter(p => p.command).length;
      feedback.textContent = count ? `找到 ${count} 个可用的 ACP 程序。` : "未找到可用的 ACP 程序，可手动连接。";
    } catch {
      if (current === generation) feedback.textContent = "检测失败，请重新检测或手动连接 Agent。";
    } finally {
      if (current === generation) retry.disabled = false;
    }
  }

  $("acp-detect").onclick = detect;
  $("acp-connect").onclick = () => {
    draft = { config: { agent_id: "", command: "", args: [] }, argsText: "[]" };
    renderForm();
    $("acp-manual").querySelector?.("input")?.focus();
  };

  return {
    load(defaultAgent, fallbacks) {
      agents = [defaultAgent, ...(fallbacks ?? [])].filter(Boolean);
      draft = null;
      render();
    },
    detect,
    configuration() {
      const configs = [...agents];
      if (draft) configs.push({ ...draft.config, args: JSON.parse(draft.argsText) });
      return { acp: configs[0] ?? null, ...(configs.length > 1 ? { acp_fallbacks: configs.slice(1) } : {}) };
    },
  };
}
