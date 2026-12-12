import { acpSettings } from "./acp-settings.js";
import { call } from "../infrastructure/orchestrator.js";
import { $ } from "../infrastructure/dom.js";
import { selectLocalPath } from "../infrastructure/files.js";
import { providerPresets } from "../domain/configuration/provider-presets.js";

const purposes = { reply: "业务回复", route: "消息路由与标签" };
const protocols = { openai_compatible: "Chat Completions", openai_responses: "Responses", anthropic: "Anthropic Messages" };
const randomId = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
const clone = (value) => JSON.parse(JSON.stringify(value));
const node = (tag, text) => { const n = document.createElement(tag); if (text !== undefined) n.textContent = text; return n; };
const button = (text, action) => { const n = node("button", text); n.type = "button"; n.onclick = action; return n; };
function maskSecret(value) {
  if (!value) return "";
  const characters = Array.from(value);
  if (characters.length <= 4) return "********";
  const edge = Math.min(3, Math.floor((characters.length - 2) / 2));
  return `${characters.slice(0, edge).join("")}********${characters.slice(-edge).join("")}`;
}

function eyeIcon() {
  const ns = "http://www.w3.org/2000/svg";
  const icon = document.createElementNS(ns, "svg");
  icon.setAttribute("aria-hidden", "true");
  icon.setAttribute("viewBox", "0 0 24 24");
  const outline = document.createElementNS(ns, "path");
  outline.setAttribute("d", "M2 12s3.5-6 10-6 10 6 10 6-3.5 6-10 6S2 12 2 12Z");
  const pupil = document.createElementNS(ns, "circle");
  pupil.setAttribute("cx", "12"); pupil.setAttribute("cy", "12"); pupil.setAttribute("r", "2.5");
  const slash = document.createElementNS(ns, "path");
  slash.setAttribute("class", "eye-slash");
  slash.setAttribute("d", "M4 4l16 16");
  icon.append(outline, pupil, slash);
  return icon;
}

function input(label, value, change, type = "text") {
  const wrapper = node("label", label), control = node("input");
  control.type = type;
  if (type === "checkbox") control.checked = !!value; else control.value = value ?? "";
  control.oninput = () => change(type === "checkbox" ? control.checked : type === "number" ? Number(control.value) : control.value);
  wrapper.append(control); return wrapper;
}
function select(label, choices, value, change) {
  const wrapper = node("label", label), control = node("select");
  for (const [key, name] of choices) { const option = node("option", name); option.value = key; control.append(option); }
  control.value = value;
  control.onchange = () => change(control.value);
  wrapper.append(control); return wrapper;
}
const refValue = (ref) => ref ? JSON.stringify([ref.provider, ref.model]) : "";
const readRef = (value) => { if (!value) return null; const [provider, model] = JSON.parse(value); return { provider, model }; };

let replySnapshot = "", replyAvailable = false;
export function replyModelControls(busy, ready) {
  $("reply-model").disabled = busy || !ready || !replyAvailable;
}
export async function refreshReplyModel() {
  const configuration = await call("configuration_active");
  const models = configuration?.models;
  replyAvailable = Boolean(models?.default);
  const snapshot = JSON.stringify(models ?? null);
  if (snapshot === replySnapshot) return;
  replySnapshot = snapshot;
  const name = (ref) => {
    const provider = models?.providers.find((p) => p.id === ref?.provider);
    return provider ? `${provider.name} / ${ref.model}` : "未配置";
  };
  const choices = [["", replyAvailable ? `默认 · ${name(models.default)}` : "请先配置默认模型"]];
  for (const provider of models?.providers ?? []) for (const model of provider.models) {
    choices.push([refValue({ provider: provider.id, model: model.id }), `${provider.name} / ${model.id}`]);
  }
  const menu = $("reply-model");
  menu.replaceChildren(...choices.map(([value, label]) => { const option = node("option", label); option.value = value; return option; }));
  menu.value = refValue(models?.overrides?.reply);
  menu.title = choices.find(([value]) => value === menu.value)?.[1] ?? choices[0][1];
}

export function initConfiguration(action, showSettings) {
  let models = { providers: [], default: null, overrides: {} }, speech = null;
  let workspace = "", fieldSequence = 0;
  const fields = new Map();
  const missing = (label) => (value) => typeof value !== "string" || !value.trim() ? `请填写${label}。` : "";
  function forget(prefix) {
    for (const key of fields.keys()) if (key === prefix || key.startsWith(`${prefix}.`) || key.startsWith(`${prefix}[`)) fields.delete(key);
  }
  function message(field, text) {
    const [control, feedback] = field;
    feedback.textContent = text; feedback.hidden = !text;
    control?.setAttribute("aria-invalid", String(Boolean(text)));
  }
  function bind(path, wrapper, check) {
    const control = wrapper.children[0], feedback = node("small");
    feedback.className = "field-feedback"; feedback.hidden = true;
    feedback.id = `config-field-${++fieldSequence}`;
    feedback.setAttribute("aria-live", "polite");
    control.setAttribute("data-config-field", path);
    control.setAttribute("aria-describedby", feedback.id);
    const field = [control, feedback, check]; fields.set(path, field);
    for (const event of ["oninput", "onchange"]) {
      const update = control[event];
      if (update) control[event] = () => {
        update();
        if (!feedback.hidden) message(field, check ? check(control.value) : "");
        $("config-feedback").textContent = "";
      };
    }
    wrapper.append(feedback); return wrapper;
  }
  function moduleFeedback(path, parent) {
    const feedback = node("p"); feedback.className = "field-feedback"; feedback.hidden = true;
    feedback.setAttribute("aria-live", "polite");
    parent.append(feedback); fields.set(path, [null, feedback]);
  }
  function field(path, label, value, change, type = "text", required = false) {
    return bind(path, input(label, value, change, type), required ? missing(label) : undefined);
  }
  function apiKeyField(path, value, change) {
    const label = "API Key";
    let draft = value ?? "";
    let revealed = false;
    const wrapper = node("div"), field = input(label, "", next => {
      if (revealed) { draft = next; change(next); }
    });
    const control = field.children[0];
    control.autocomplete = "off";
    control.spellcheck = false;
    const toggle = button("", () => {
      revealed = !revealed;
      update();
      if (revealed) control.focus();
    });
    toggle.className = "icon-button secret-toggle";
    toggle.append(eyeIcon());
    function update() {
      control.value = revealed ? draft : maskSecret(draft);
      control.readOnly = !revealed;
      control.placeholder = revealed ? "输入 API Key" : "点击右侧图标填写";
      const action = revealed ? "隐藏 API Key" : "显示 API Key";
      toggle.title = action;
      toggle.setAttribute("aria-label", action);
      toggle.dataset.revealed = String(revealed);
    }
    update();
    wrapper.className = "secret-field";
    wrapper.append(bind(path, field, () => missing(label)(draft)), toggle);
    return wrapper;
  }
  function report(error) {
    const path = error?.field ?? "";
    const key = [...fields.keys()].sort((a, b) => b.length - a.length).find((key) => path === key || path.startsWith(`${key}.`) || path.startsWith(`${key}[`));
    const target = fields.get(key) ?? fields.get("configuration");
    message(target, error?.message || String(error));
    const details = target[0]?.closest?.("details");
    if (details) details.open = true;
    if (target[0] === $("config")) $("config-details").open = true;
    (target[0] ?? target[1]).scrollIntoView?.({ block: "center", behavior: "instant" });
    target[0]?.focus({ preventScroll: true });
  }
  const configure = (fn) => action(async () => {
    $("config-feedback").textContent = "";
    for (const value of fields.values()) message(value, "");
    try { await fn(); } catch (error) { report(error); }
  });
  function complete() {
    let first;
    for (const value of fields.values()) {
      if (!value[2]) continue;
      const text = value[2](value[0].value); message(value, text);
      if (text && !first) first = value[0];
    }
    first?.scrollIntoView?.({ block: "center", behavior: "instant" }); first?.focus({ preventScroll: true });
    return !first;
  }
  const providers = () => models.providers;
  function pathInput(label, value, change, directory = false, path) {
    const wrapper = node("div"), field = input(label, value, change), control = field.children[0];
    if (path) bind(path, field, missing(label));
    wrapper.className = "path-field";
    control.readOnly = true;
    control.placeholder = directory ? "尚未选择文件夹" : "尚未选择文件";
    control.title = value || "";
    const picker = button(directory ? "选择文件夹…" : "选择文件…", () => action(async () => {
      const path = await selectLocalPath(directory, control.value, label);
      if (path !== null) {
        control.value = path; control.title = path; change(path);
        control.oninput();
      }
    }));
    picker.setAttribute("aria-label", `选择${label}`);
    wrapper.append(field, picker); return wrapper;
  }
  const agents = acpSettings({ randomId, node, button, input, field, bind, pathInput, forget });
  function renderRuntimePaths() {
    forget("workspace");
    const picker = pathInput("工作区文件夹", workspace, value => { workspace = value; }, true, "workspace");
    const hint = node("p", "更改工作区后，点击「保存并应用」即可切换。切换会结束正在运行的任务和语音输入。");
    hint.id = "workspace-path-hint";
    const control = picker.children[0].children[0];
    control.setAttribute("aria-describedby", `${control.getAttribute("aria-describedby")} ${hint.id}`);
    $("runtime-paths").replaceChildren(picker, hint);
  }
  function rewriteReferences(oldProvider, oldModel, replacement) {
    const matches = (ref) => ref?.provider === oldProvider && (oldModel === undefined || ref.model === oldModel);
    if (matches(models.default)) models.default = replacement;
    for (const purpose of Object.keys(models.overrides)) {
      if (matches(models.overrides[purpose])) {
        if (replacement) models.overrides[purpose] = replacement; else delete models.overrides[purpose];
      }
    }
    if (!models.default) models.overrides = {};
  }
  function renderSelections() {
    forget("models.default"); forget("models.overrides");
    const choices = providers().flatMap((p) => p.models.filter((m) => m.id).map((m) => [refValue({ provider: p.id, model: m.id }), `${p.name} / ${m.id}`]));
    const defaults = select("默认文本模型", [["", "不启用文本模型"], ...choices], refValue(models.default), (value) => {
      models.default = readRef(value);
      if (!models.default) models.overrides = {};
      renderSelections();
    });
    bind("models.default", defaults);
    defaults.children[0].id = "model-default";
    const fields = Object.entries(purposes).map(([purpose, label]) => {
      const field = select(label, [["", "使用全局默认"], ...choices], refValue(models.overrides[purpose]), (value) => {
        const ref = readRef(value); if (ref) models.overrides[purpose] = ref; else delete models.overrides[purpose];
      });
      bind(`models.overrides.${purpose}`, field);
      field.children[0].id = `model-purpose-${purpose}`;
      field.children[0].disabled = !models.default;
      return field;
    });
    $("model-selections").replaceChildren(defaults, ...fields);
    moduleFeedback("models", $("model-selections"));
  }
  function renderProviders() {
    forget("models.providers");
    fields.set("models.providers", [null, $("providers-feedback")]);
    $("providers-empty").hidden = providers().length > 0;
    $("model-providers").replaceChildren(...providers().map((provider, i) => {
      const path = `models.providers[${i}]`;
      const card = node("fieldset"), legend = node("legend", provider.name || "供应商"), fields = node("div"); fields.className = "config-grid";
      fields.append(
        field(`${path}.name`, "供应商名", provider.name, (v) => { provider.name = v; legend.textContent = v || "供应商"; renderSelections(); }, "text", true),
        field(`${path}.base_url`, "Base URL（包含 API 版本前缀）", provider.base_url, (v) => { provider.base_url = v; }, "text", true),
        select("响应协议", Object.entries(protocols), provider.protocol, (v) => {
          provider.protocol = v;
          for (const model of provider.models) {
            model.max_tokens_field = "max_completion_tokens";
            model.supports_reasoning_effort = model.supports_reasoning = model.supports_adaptive_thinking = model.supports_thinking_budget = false;
          }
          renderProviders();
        }),
        apiKeyField(`${path}.api_key`, provider.api_key, (v) => { provider.api_key = v; }),
        field(`${path}.connect_timeout_ms`, "连接超时（毫秒）", provider.connect_timeout_ms ?? 10000, (v) => { provider.connect_timeout_ms = v; }, "number"),
      );
      if (provider.protocol === "anthropic") fields.append(field(`${path}.version`, "API 版本", provider.version ?? "2023-06-01", (v) => { provider.version = v; }, "text", true));
      card.append(legend, fields);
      for (const [j, model] of provider.models.entries()) {
        const modelPath = `${path}.models[${j}]`;
        const row = node("div"); row.className = "model-row";
        row.append(field(`${modelPath}.id`, "模型 ID", model.id, (v) => {
          const old = model.id; model.id = v;
          rewriteReferences(provider.id, old, v ? { provider: provider.id, model: v } : null);
          renderSelections();
        }, "text", true));
        const capability = (label, key) => field(`${modelPath}.${key}`, label, model[key], (v) => { model[key] = v; }, "checkbox");
        if (provider.protocol === "openai_compatible") row.append(
          select("输出 Token 字段", [["max_completion_tokens", "max_completion_tokens"], ["max_tokens", "max_tokens"]], model.max_tokens_field ?? "max_completion_tokens", (v) => { model.max_tokens_field = v; }),
          capability("支持 reasoning_effort", "supports_reasoning_effort"),
        );
        if (provider.protocol === "openai_responses") row.append(capability("支持推理参数", "supports_reasoning"));
        if (provider.protocol === "anthropic") row.append(capability("支持自适应思考", "supports_adaptive_thinking"), capability("支持思考预算", "supports_thinking_budget"));
        row.append(button("删除模型", () => {
          rewriteReferences(provider.id, model.id, null);
          provider.models.splice(provider.models.indexOf(model), 1); renderProviders(); renderSelections();
        }));
        moduleFeedback(modelPath, row);
        card.append(row);
      }
      const actions = node("div"); actions.className = "toolbar";
      actions.append(button("添加模型", () => { provider.models.push({ id: "" }); renderProviders(); }), button("删除供应商", () => {
        rewriteReferences(provider.id, undefined, null);
        providers().splice(providers().indexOf(provider), 1); renderProviders(); renderSelections();
      }));
      card.append(actions); moduleFeedback(path, card); return card;
    }));
  }
  function renderSpeech() {
    forget("speech");
    $("speech-settings").replaceChildren(...["stt", "tts"].map((kind) => {
      const card = node("fieldset"); card.append(node("legend", kind === "stt" ? "语音识别 STT" : "语音合成 TTS"));
      const current = speech?.[kind];
      const choices = [["", "不启用"], ["aliyun", "阿里云"], ["volcengine", "火山引擎"]];
      if (kind === "stt") choices.push(["sensevoice", "本地 SenseVoice"]);
      card.append(select("服务来源", choices, current?.provider ?? "", (value) => {
        speech ??= { stt: null, tts: null };
        speech[kind] = value ? value === "sensevoice" ? { provider: value, model_path: "", tokens_path: "" } : { provider: value, endpoint: "", model: "", api_key: "", ...(kind === "tts" ? { voice: "" } : {}), ...(value === "volcengine" ? { resource_id: "" } : {}) } : null;
        renderSpeech();
      }));
      if (current) {
        const fields = node("div"); fields.className = "config-grid";
        const labels = current.provider === "sensevoice" ? { model_path: "ONNX 模型绝对路径", tokens_path: "词表绝对路径" } : { endpoint: "完整接入地址", model: "模型 ID", api_key: "API Key", ...(kind === "tts" ? { voice: "音色" } : {}), ...(current.provider === "volcengine" ? { resource_id: "资源 ID" } : {}) };
        for (const [key, label] of Object.entries(labels)) {
          const path = `speech.${kind}.${key}`;
          const change = (v) => { current[key] = v; };
          if (key === "api_key") fields.append(apiKeyField(path, current[key], change));
          else if (current.provider === "sensevoice") fields.append(pathInput(label, current[key], change, false, path));
          else fields.append(field(path, label, current[key], change, "text", true));
        }
        card.append(fields);
      }
      moduleFeedback(`speech.${kind}`, card);
      return card;
    }));
    const vad = node("fieldset"); vad.className = "vad-settings"; vad.append(node("legend", "收音与停顿"));
    const values = speech?.vad ?? {};
    const fields = node("div"); fields.className = "config-grid";
    for (const [key, label, fallback, min, max, step] of [
      ["speech_threshold", "起声阈值", 0.5, 0.01, 0.99, 0.01],
      ["silence_threshold", "结束阈值", 0.35, 0.01, 0.99, 0.01],
      ["min_speech_ms", "起声确认（毫秒）", 64, 1, 1000, 1],
      ["min_silence_ms", "停顿等待（毫秒）", 300, 1, 5000, 1],
    ]) {
      const setting = field(`speech.vad.${key}`, label, values[key] ?? fallback, (value) => {
        speech ??= { stt: null, tts: null };
        speech.vad ??= {};
        speech.vad[key] = value;
      }, "number");
      const control = setting.children[0];
      control.min = min; control.max = max; control.step = step;
      control.setAttribute("aria-describedby", `${control.getAttribute?.("aria-describedby") ?? ""} vad-hint`.trim());
      fields.append(setting);
    }
    const hint = node("p", "降低起声阈值更容易捕捉轻声；延长起声确认可过滤更短的触发声。结束阈值须小于起声阈值。起声确认支持 1–1000 毫秒，停顿等待支持 1–5000 毫秒。");
    hint.id = "vad-hint";
    moduleFeedback("speech.vad", vad);
    vad.append(fields, hint); $("speech-settings").append(vad);
  }
  function load(configuration) {
    fields.clear();
    const value = clone(configuration);
    models = value.models ?? { providers: [], default: null, overrides: {} };
    models.providers ??= []; models.overrides ??= {}; models.default ??= null;
    speech = value.speech ?? null;
    workspace = value.workspace ?? "";
    agents.load(value.acp, value.acp_fallbacks);
    delete value.workspace;
    delete value.acp; delete value.acp_fallbacks;
    delete value.models; delete value.speech;
    $("config").value = JSON.stringify(value, null, 2);
    renderProviders(); renderSelections(); renderSpeech(); renderRuntimePaths();
    const feedback = $("config-json-feedback"); feedback.hidden = true; feedback.textContent = "";
    for (const path of ["configuration", "limits"]) fields.set(path, [$("config"), feedback]);
  }
  $("config").oninput = () => { $("config-json-feedback").hidden = true; };
  $("settings").onclick = () => action(async () => {
    load(await call("configuration"));
    $("config-feedback").textContent = "";
    $("active-config").hidden = true;
    showSettings(true);
  });
  $("provider-preset").replaceChildren(...[["", "自定义"], ...Object.entries(providerPresets).map(([id, preset]) => [id, preset.name])].map(([value, label]) => {
    const option = node("option", label); option.value = value; return option;
  }));
  $("provider-preset").value = "";
  $("provider-add").onclick = () => {
    const id = `provider-${randomId()}`;
    const preset = providerPresets[$("provider-preset").value] ?? { name: "新供应商", base_url: "", protocol: "openai_compatible" };
    providers().push({ id, ...preset, api_key: "", models: [] });
    renderProviders(); renderSelections();
  };
  $("config-close").onclick = () => showSettings(false);
  $("reply-model").onchange = () => {
    const value = $("reply-model").value;
    replySnapshot = "";
    return action(async () => {
      // Read the latest saved configuration so a shortcut cannot overwrite unrelated
      // settings with an old UI draft. Reuse OrchestratorConfig and its existing reply reference.
      const configuration = clone(await call("configuration"));
      if (!configuration.models?.default) throw new Error("请先在设置中配置默认文本模型。");
      configuration.models.overrides ??= {};
      if (value) configuration.models.overrides.reply = readRef(value);
      else delete configuration.models.overrides.reply;
      await call("configuration_save", { configuration });
    });
  };
  $("config-save").onclick = () => configure(async () => {
    if (agents.connecting) {
      $("config-feedback").textContent = "请等待 Agent 接入完成后再保存。";
      return;
    }
    if (!complete()) return;
    let configuration;
    try { configuration = JSON.parse($("config").value); }
    catch { throw { field: "configuration", message: "Orchestrator 配置不是有效的 JSON，请检查括号、逗号和引号。" }; }
    if (!configuration || typeof configuration !== "object" || Array.isArray(configuration)) throw { field: "configuration", message: "Orchestrator 配置须为 JSON 对象。" };
    if ("models" in configuration || "speech" in configuration || "model" in configuration) throw { field: "configuration", message: "请通过上方表单配置模型与语音能力。" };
    if ("workspace" in configuration) throw { field: "configuration", message: "请通过系统选择器填写本地路径。" };
    if ("acp" in configuration || "acp_fallbacks" in configuration) throw { field: "configuration", message: "请通过 ACP Agent 表单配置启动程序和参数。" };
    await call("configuration_save", { configuration: { ...configuration, ...agents.configuration(), workspace, models, speech } });
    load(await call("configuration"));
    $("config-feedback").textContent = "已保存并应用。";
    $("active-config").hidden = true;
  });
  $("config-reload").onclick = () => configure(async () => {
    await call("configuration_reload"); load(await call("configuration"));
    $("config-feedback").textContent = "已重新加载。"; $("active-config").hidden = true;
  });
  $("config-active").onclick = () => configure(async () => {
    const active = clone(await call("configuration_active"));
    if (active.acp) active.acp = active.acp.agent_id;
    if (active.acp_fallbacks) active.acp_fallbacks = active.acp_fallbacks.map((agent) => agent.agent_id);
    $("active-config").textContent = JSON.stringify(active, (key, value) =>
      key === "api_key" && typeof value === "string" ? maskSecret(value) : value, 2);
    $("active-config").hidden = false;
  });
}
