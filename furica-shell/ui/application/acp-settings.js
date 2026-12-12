import { $ } from "../infrastructure/dom.js";
import { manualName, registryRelease } from "../domain/configuration/acp-agents.js";
import { acpRegistry } from "./acp-registry.js";
import { manualAgentForm } from "./acp-manual.js";

export function acpSettings(controls) {
  const { randomId, node, button, forget } = controls;
  let agents = [], draft = null;
  const registry = acpRegistry(controls, () => agents, (config, previous) => {
    if (previous) {
      Object.assign(previous, config, { agent_id: previous.agent_id });
    } else {
      // A legacy manual profile may already use the installer's suggested ID.
      if (agents.some(a => a.agent_id === config.agent_id)) config.agent_id += `:${randomId()}`;
      agents.push(config);
    }
    render();
  }, renderCards);

  function card(config, index) {
    const release = registryRelease(config);
    const name = release ? registry.name(release.id) : manualName(config.agent_id);
    const element = node("div"), actions = node("div");
    element.className = "acp-card";
    element.setAttribute("role", "group");
    element.setAttribute("aria-label", name);
    element.dataset.default = String(index === 0);
    element.append(node("strong", name), node("small", release
      ? `官方目录 · ${release.version}` : `手动添加 · ${config.command}`));
    const selectDefault = button(index === 0 ? "默认" : "设为默认", () => {
      if (index === 0) return;
      agents.splice(index, 1);
      agents.unshift(config);
      renderCards();
      registry.render();
    });
    selectDefault.className = "acp-default";
    selectDefault.setAttribute("aria-label", `${name} · ${selectDefault.textContent}`);
    selectDefault.setAttribute("aria-pressed", String(index === 0));
    actions.className = "acp-actions";
    actions.append(selectDefault, button("删除", () => {
      agents.splice(index, 1);
      if (release) registry.removed(release.id);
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
    const path = agents.length ? `acp_fallbacks[${agents.length - 1}]` : "acp";
    form.replaceChildren(...(draft ? [manualAgentForm(draft, path, controls, () => {
      draft = null; renderForm(); $("acp-connect").focus();
    })] : []));
  }

  function renderCards() {
    $("acp-agents").replaceChildren(...agents.map(card));
  }

  function render() {
    renderCards();
    renderForm();
    registry.render();
  }

  $("acp-connect").onclick = () => {
    draft = { id: randomId(), name: "", config: { command: "" }, argsText: "[]" };
    renderForm();
    $("acp-manual").querySelector?.("input")?.focus();
  };

  return {
    load(defaultAgent, fallbacks) {
      registry.reset();
      agents = [defaultAgent, ...(fallbacks ?? [])].filter(Boolean);
      draft = null;
      render();
    },
    get connecting() { return registry.connecting; },
    configuration() {
      const configs = [...agents];
      if (draft) configs.push({
        ...draft.config, agent_id: `manual:${draft.id}:${draft.name}`, args: JSON.parse(draft.argsText),
      });
      return { acp: configs[0] ?? null, ...(configs.length > 1 ? { acp_fallbacks: configs.slice(1) } : {}) };
    },
  };
}
