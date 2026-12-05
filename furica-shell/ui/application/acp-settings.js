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

  function card(name, config, preset) {
    const element = node("div"), actions = node("div");
    element.className = "acp-card";
    element.setAttribute("role", "group");
    element.setAttribute("aria-label", name);
    element.append(node("strong", name));
    actions.className = "acp-actions";
    if (preset && !preset.command) {
      const state = node("span", preset.installed ? "不可用" : "未检测");
      state.className = "acp-status";
      actions.append(state);
    }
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
      const selectDefault = button("默认", () => {
        if (!config || config === agents[0]) return;
        agents = [config, ...agents.filter((a) => a !== config)];
        refreshSelection();
      });
      selectDefault.className = "acp-default";
      selectDefault.setAttribute("aria-label", `${name} · 默认`);
      const update = () => {
        const isDefault = Boolean(config && config === agents[0]);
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
    element.append(actions);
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

  function render() {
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
    renderForm();
  }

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
    async detect() {
      const current = ++generation;
      try {
        const found = await call("acp_detect");
        if (current === generation && Array.isArray(found)) {
          presets = found; render();
        }
      } catch { /* Keep the existing cards and manual connection form available. */ }
    },
    configuration() {
      const configs = [...agents];
      if (draft) configs.push({ ...draft.config, args: JSON.parse(draft.argsText) });
      return { acp: configs[0] ?? null, ...(configs.length > 1 ? { acp_fallbacks: configs.slice(1) } : {}) };
    },
  };
}
