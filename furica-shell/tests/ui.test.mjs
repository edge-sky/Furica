import assert from "node:assert/strict";
import { webcrypto } from "node:crypto";
import test from "node:test";
import { readFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createContext, SourceTextModule } from "node:vm";

// Minimal DOM fixture for interaction tests; the real HTML supplies the IDs.
class Element {
  children = []; attributes = {}; value = ""; disabled = false; hidden = false;
  textContent = ""; scrollTop = 0; scrollHeight = 0; clientHeight = 0; dataset = {};
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; this.textContent = ""; }
  setAttribute(key, value) { this.attributes[key] = value; }
  getAttribute(key) { return this.attributes[key] ?? null; }
  focus() {}
  setPointerCapture() {}
}

async function page(invoke, selectPath = () => null) {
  const root = fileURLToPath(new URL("../ui/", import.meta.url));
  const html = await readFile(resolve(root, "index.html"), "utf8");
  const elements = new Map([...html.matchAll(/\bid="([^"]+)"/g)].map((m) => [m[1], new Element()]));
  for (const tag of html.matchAll(/<[^>]+\bid="([^"]+)"[^>]*>/g)) elements.get(tag[1]).hidden = /\bhidden\b/.test(tag[0]);
  elements.get("tabs").children = [...html.matchAll(/data-resource="([^"]+)"/g)].map((m) => Object.assign(new Element(), { dataset: { resource: m[1] } }));
  const listeners = new Map(), calls = [], modules = new Map();
  const context = createContext({
    crypto: webcrypto,
    document: {
      body: new Element(), addEventListener() {},
      getElementById: (id) => { assert.ok(elements.has(id), `Missing HTML element ${id}`); return elements.get(id); },
      createElement: () => new Element(), createTextNode: (text) => ({ textContent: text }),
    },
    window: { addEventListener() {}, __TAURI__: {
      core: { invoke: async (command, payload) => {
        if (command === "select_local_path") {
          calls.push({ command, args: payload });
          return selectPath(payload);
        }
        assert.equal(command, "orchestrator_call");
        const { operation, args } = payload;
        calls.push({ operation, args });
        if (operation === "health") return { ready: true, text_available: true, storage: "healthy", ...await invoke(operation, args) };
        if (operation === "sessions") return await invoke(operation, args) ?? { items: [], total: 0 };
        return invoke(operation, args);
      } },
      event: { listen: async (name, fn) => listeners.set(name, fn) },
    } },
    setTimeout: () => 1, setInterval: () => 1,
  });
  async function load(path) {
    if (modules.has(path)) return modules.get(path);
    const module = new SourceTextModule(await readFile(path, "utf8"), { context, identifier: path });
    modules.set(path, module);
    await module.link((specifier, parent) => load(resolve(dirname(parent.identifier), specifier)));
    return module;
  }
  await (await load(resolve(root, "app.js"))).evaluate();
  // Flush the app's asynchronous listener registration and initial refresh.
  for (let i = 0; i < 30; ++i) await Promise.resolve();
  const get = (id) => elements.get(id);
  return {
    get, calls,
    tab: async (resource) => get("tabs").children.find((b) => b.dataset.resource === resource).onclick(),
    emit: (payload) => listeners.get("orchestrator-event")({ payload }),
    refresh: () => get("refresh").onclick(),
  };
}

const event = () => ({ preventDefault() {} });

test("global task pagination, targeted steering/cancel, and terminal controls", async () => {
  let state = "Running";
  const ui = await page((op, args) => {
    if (op === "tasks") return Array.from({ length: args.offset ? 1 : 51 }, (_, i) => ({ task_id: `task-${args.offset + i}`, purpose: "reply", session_id: null, state }));
    if (op === "task") return { task_id: args.task_id, state, result: { text: "reply" }, error: null };
    return null;
  });
  await ui.tab("tasks");
  assert.equal(ui.get("tasks-list").children.length, 50);
  assert.equal(ui.get("tasks-next").disabled, false);
  await ui.get("tasks-list").children[0].onclick();
  assert.equal(ui.get("task-result").textContent, "reply");
  assert.equal(ui.get("task-cancel").disabled, false);
  ui.get("steering-input").value = "change direction";
  ui.get("steering-input").oninput();
  await ui.get("steering").onsubmit(event());
  assert.ok(ui.calls.some((c) => c.operation === "task_steering" && c.args.task_id === "task-0" && c.args.text === "change direction"));
  await ui.get("task-cancel").onclick();
  assert.ok(ui.calls.some((c) => c.operation === "task_cancel" && c.args.task_id === "task-0"));
  state = "Completed";
  await ui.refresh();
  assert.equal(ui.get("task-cancel").disabled, true);
  assert.equal(ui.get("steering-input").disabled, true);
  await ui.get("tasks-next").onclick();
  assert.equal(ui.get("tasks-list").children.length, 1);
  assert.equal(ui.get("tasks-next").disabled, true);
  assert.ok(ui.calls.some((c) => c.operation === "tasks" && c.args.offset === 50));
});

test("pending input keeps interrupt and queries usable and preserves edited draft", async () => {
  let finishInput;
  const ui = await page((op) => op === "input" ? new Promise((resolve) => { finishInput = resolve; }) : null);
  ui.get("input").value = "first request";
  const pending = ui.get("composer").onsubmit(event());
  assert.equal(ui.get("send").disabled, true);
  assert.equal(ui.get("interrupt").disabled, false);
  assert.equal(ui.get("input").disabled, false);
  await ui.get("interrupt").onclick();
  assert.ok(ui.calls.some((c) => c.operation === "interrupt"));
  assert.ok(ui.calls.filter((c) => c.operation === "health").length > 1);
  ui.get("input").value = "next draft";
  finishInput(null); await pending;
  assert.equal(ui.get("input").value, "next draft");
  assert.deepEqual(JSON.parse(JSON.stringify(ui.calls.find((c) => c.operation === "input").args)), { text: "first request" });
});

test("concurrent task previews stay separate and code-only errors stay readable", async () => {
  const ui = await page(() => null);
  ui.emit({ kind: "transcript", task_id: "task-one", user: false, text: "one", final_chunk: false });
  ui.emit({ kind: "transcript", task_id: "task-two", user: false, text: "two", final_chunk: false });
  ui.emit({ kind: "transcript", task_id: "task-one", user: false, text: "one finished", final_chunk: true });
  assert.equal(ui.get("transcript").children.length, 2);
  assert.match(ui.get("transcript").children[0].textContent, /one finished/);
  assert.match(ui.get("transcript").children[1].textContent, /two/);
  ui.emit({ kind: "error", code: "reply_failed" });
  assert.equal(ui.get("error").textContent, "reply_failed");
});

test("interruption freezes old text and accepts a new generation on the same primary task", async () => {
  const ui = await page(() => null);
  ui.emit({ kind: "transcript", task_id: "primary", generation: 1, user: false, text: "heard ", final_chunk: false });
  ui.emit({ kind: "transcript", task_id: "primary", generation: 1, user: false, text: "prefix", final_chunk: false });
  assert.match(ui.get("transcript").children[0].textContent, /heard prefix/);
  ui.emit({ kind: "output_interrupted", task_id: "primary", interrupted_generation: 1, generation: 2 });
  ui.emit({ kind: "transcript", task_id: "primary", generation: 1, user: false, text: "late text", final_chunk: false });
  ui.emit({ kind: "transcript", task_id: "primary", generation: 1, user: false, text: "late final", final_chunk: true });
  assert.equal(ui.get("transcript").children.length, 1);
  assert.match(ui.get("transcript").children[0].textContent, /heard prefix/);
  ui.emit({ kind: "transcript", task_id: "primary", generation: 3, user: false, text: "new answer", final_chunk: true });
  assert.equal(ui.get("transcript").children.length, 2);
  assert.match(ui.get("transcript").children[1].textContent, /new answer/);
});

function findElement(root, predicate) {
  if (predicate(root)) return root;
  for (const child of root.children ?? []) { const found = findElement(child, predicate); if (found) return found; }
  return undefined;
}
const labelControl = (root, label) => {
  const wrapper = findElement(root, (e) => e.textContent === label && e.children?.length >= 1);
  assert.ok(wrapper, `Missing field ${label}`); return wrapper.children[0];
};
const namedButton = (root, label) => { const found = findElement(root, (e) => e.textContent === label && e.type === "button"); assert.ok(found, `Missing button ${label}`); return found; };
const edit = (control, value) => { control.value = value; control.oninput(); };
const choose = (control, value) => { control.value = value; control.onchange(); };

test("provider presets initialize independent editable drafts and preserve existing model selections", async () => {
  const reference = { provider: "existing", model: "general" };
  let saved = { http: { token: "TOKEN" }, workspace: "/workspace", models: {
    providers: [{ id: "existing", name: "Existing", base_url: "https://provider.example/v1", protocol: "openai_compatible", api_key: "EXISTING_KEY", models: [{ id: "general" }] }],
    default: reference, overrides: { route: reference },
  }, speech: null };
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
    return null;
  });
  await ui.get("settings").onclick();
  const picker = ui.get("provider-preset"), cards = () => ui.get("model-providers").children;
  assert.equal(picker.value, "");
  assert.equal(picker.children.length, 9);
  picker.value = "anthropic";
  ui.get("provider-add").onclick();
  assert.equal(labelControl(cards()[1], "供应商名").value, "Anthropic");
  assert.equal(labelControl(cards()[1], "Base URL（包含 API 版本前缀）").value, "https://api.anthropic.com/v1");
  assert.equal(labelControl(cards()[1], "响应协议").value, "anthropic");
  assert.equal(labelControl(cards()[1], "API 版本").value, "2023-06-01");
  assert.equal(labelControl(cards()[1], "API Key").value, "");
  assert.equal(cards()[1].children.filter((e) => e.className === "model-row").length, 0);
  await ui.get("config-save").onclick();
  assert.equal(ui.calls.filter((c) => c.operation === "configuration_save").length, 0);
  assert.equal(labelControl(cards()[1], "API Key").getAttribute("aria-invalid"), "true");
  edit(labelControl(cards()[1], "API Key"), "NEW_KEY");
  edit(labelControl(cards()[1], "供应商名"), "My gateway");
  edit(labelControl(cards()[1], "Base URL（包含 API 版本前缀）"), "https://gateway.example/custom/v1");
  edit(labelControl(cards()[1], "API 版本"), "custom-version");
  // Selecting a different preset only affects the next addition.
  picker.value = "gemini";
  assert.equal(labelControl(cards()[1], "供应商名").value, "My gateway");
  // A second account starts from the original preset, with a fresh ID and no key.
  picker.value = "anthropic";
  ui.get("provider-add").onclick();
  assert.equal(labelControl(cards()[2], "供应商名").value, "Anthropic");
  assert.equal(labelControl(cards()[2], "API 版本").value, "2023-06-01");
  assert.equal(labelControl(cards()[2], "API Key").value, "");
  edit(labelControl(cards()[2], "API Key"), "SECOND_KEY");
  await ui.get("config-save").onclick();
  assert.equal(saved.models.providers.length, 3);
  assert.equal(new Set(saved.models.providers.map((p) => p.id)).size, 3);
  assert.deepEqual(saved.models.default, reference);
  assert.deepEqual(saved.models.overrides.route, reference);
  assert.equal(saved.models.providers[0].api_key, "EXISTING_KEY");
  assert.equal(saved.models.providers[1].name, "My gateway");
  assert.equal(saved.models.providers[1].base_url, "https://gateway.example/custom/v1");
  assert.equal(saved.models.providers[1].version, "custom-version");
  assert.equal(saved.models.providers[2].base_url, "https://api.anthropic.com/v1");
  assert.deepEqual(saved.models.providers[1].models, []);
  assert.ok(!JSON.stringify(saved).includes("preset"));
  // Custom creation still offers blank fields after using a preset.
  picker.value = "";
  ui.get("provider-add").onclick();
  assert.equal(labelControl(cards()[3], "供应商名").value, "新供应商");
  assert.equal(labelControl(cards()[3], "Base URL（包含 API 版本前缀）").value, "");
  assert.equal(labelControl(cards()[3], "响应协议").value, "openai_compatible");
});

test("provider/model forms keep activation explicit and save default and purpose references", async () => {
  let saved = { http: { token: "TOKEN" }, workspace: "/workspace", models: { providers: [], default: null, overrides: {} }, speech: null };
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
    return null;
  });
  await ui.get("settings").onclick();
  ui.get("provider-add").onclick();
  let card = ui.get("model-providers").children[0];
  edit(labelControl(card, "供应商名"), "Main provider");
  edit(labelControl(card, "Base URL（包含 API 版本前缀）"), "https://provider.example/v1");
  edit(labelControl(card, "API Key"), "PROVIDER_KEY");
  namedButton(card, "添加模型").onclick();
  card = ui.get("model-providers").children[0];
  edit(labelControl(card, "模型 ID"), "general");
  assert.equal(labelControl(ui.get("model-selections"), "默认文本模型").value, "");
  const generalChoice = labelControl(ui.get("model-selections"), "默认文本模型").children.find((option) => option.value);
  const providerId = JSON.parse(generalChoice.value)[0];
  choose(labelControl(ui.get("model-selections"), "默认文本模型"), generalChoice.value);
  namedButton(card, "添加模型").onclick();
  card = ui.get("model-providers").children[0];
  const rows = card.children.filter((e) => e.className === "model-row");
  edit(labelControl(rows[1], "模型 ID"), "fast");
  choose(labelControl(ui.get("model-selections"), "路由判断"), JSON.stringify([providerId, "fast"]));
  await ui.get("config-save").onclick();
  assert.deepEqual(saved.models.default, { provider: providerId, model: "general" });
  assert.deepEqual(saved.models.overrides.route, { provider: providerId, model: "fast" });
  assert.equal(saved.models.providers[0].models.length, 2);
  assert.equal(saved.workspace, "/workspace");
  assert.equal(saved.models.providers[0].api_key, "PROVIDER_KEY");
  assert.ok(!JSON.stringify(saved).includes("isolation_scope"));
  assert.ok(!("models" in JSON.parse(ui.get("config").value)));
  // Removing the active model clears its references without activating another model.
  namedButton(ui.get("model-providers").children[0], "删除模型").onclick();
  await ui.get("config-save").onclick();
  assert.equal(saved.models.default, null);
  assert.deepEqual(saved.models.overrides, {});
  assert.equal(saved.models.providers[0].models[0].id, "fast");
  namedButton(ui.get("model-providers").children[0], "删除供应商").onclick();
  ui.get("provider-add").onclick();
  const replacement = ui.get("model-providers").children[0];
  edit(labelControl(replacement, "Base URL（包含 API 版本前缀）"), "https://provider.example/v1");
  edit(labelControl(replacement, "API Key"), "PROVIDER_KEY");
  await ui.get("config-save").onclick();
  assert.notEqual(saved.models.providers[0].id, providerId, "new providers must not inherit the identity of deleted providers");
});

test("speech forms independently configure local STT and cloud TTS with built-in VAD", async () => {
  let saved = { http: { token: "TOKEN" }, workspace: "/workspace", speech: null };
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
    return null;
  }, ({ title }) => title === "ONNX 模型绝对路径" ? "/models/stt.onnx" : "/models/tokens.txt");
  await ui.get("settings").onclick();
  choose(labelControl(ui.get("speech-settings").children[0], "实现"), "sensevoice");
  const paths = ui.get("speech-settings").children[0].children.find((e) => e.className === "config-grid").children;
  for (const path of paths) {
    assert.equal(path.children[0].children[0].readOnly, true);
    await namedButton(path, "选择文件…").onclick();
  }
  choose(labelControl(ui.get("speech-settings").children[1], "实现"), "aliyun");
  const tts = ui.get("speech-settings").children[1];
  edit(labelControl(tts, "完整接入地址"), "wss://provider.example/tts");
  edit(labelControl(tts, "模型 ID"), "tts-model");
  edit(labelControl(tts, "API Key"), "TTS_KEY");
  edit(labelControl(tts, "音色"), "voice");
  await ui.get("config-save").onclick();
  assert.deepEqual(saved.speech.stt, { provider: "sensevoice", model_path: "/models/stt.onnx", tokens_path: "/models/tokens.txt" });
  assert.equal(saved.speech.tts.provider, "aliyun");
  assert.equal(saved.speech.tts.voice, "voice");
  assert.ok(!("vad_model" in saved.speech));
  assert.equal(saved.models.default, null);
});

test("system path selection saves absolute paths, preserves drafts on cancel/error, and keeps ACP parameters", async () => {
  let saved = {
    http: { token: "TOKEN" }, workspace: "/old workspace", speech: null,
    acp: { command: "/old/agent", agent_id: "my-agent", args: ["--stdio"], auth_method: null },
    limits: { max_runs: 3 },
  };
  let selected = "/Users/测试/工作 空间";
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
    return null;
  }, () => { if (selected instanceof Error) throw selected; return selected; });
  await ui.get("settings").onclick();
  let paths = ui.get("runtime-paths").children;
  assert.equal(labelControl(paths[0], "工作区文件夹").readOnly, true);
  assert.equal(labelControl(paths[2], "ACP 可执行文件").readOnly, true);
  assert.ok(!("workspace" in JSON.parse(ui.get("config").value)));
  assert.ok(!("command" in JSON.parse(ui.get("config").value).acp));
  await namedButton(paths[0], "选择文件夹…").onclick();
  assert.equal(labelControl(paths[0], "工作区文件夹").value, selected);
  assert.equal(saved.workspace, "/old workspace", "selection must not apply the configuration");
  const folderCall = ui.calls.find((c) => c.command === "select_local_path");
  assert.equal(folderCall.args.directory, true);
  assert.equal(folderCall.args.current, "/old workspace");
  selected = null;
  await namedButton(paths[0], "选择文件夹…").onclick();
  assert.equal(labelControl(paths[0], "工作区文件夹").value, "/Users/测试/工作 空间");
  selected = new Error("无法打开系统选择器");
  await namedButton(paths[2], "选择文件…").onclick();
  assert.equal(labelControl(paths[2], "ACP 可执行文件").value, "/old/agent");
  assert.match(ui.get("error").textContent, /无法打开系统选择器/);
  selected = "/Applications/Agent Tools/agent";
  await namedButton(paths[2], "选择文件…").onclick();
  assert.equal(ui.calls.filter((c) => c.command === "select_local_path").at(-1).args.directory, false);
  await ui.get("config-save").onclick();
  assert.equal(saved.workspace, "/Users/测试/工作 空间");
  assert.deepEqual(saved.acp, { command: selected, agent_id: "my-agent", args: ["--stdio"], auth_method: null });
  assert.deepEqual(saved.limits, { max_runs: 3 });
  paths = ui.get("runtime-paths").children;
  assert.equal(labelControl(paths[0], "工作区文件夹").value, saved.workspace);
  assert.equal(labelControl(paths[2], "ACP 可执行文件").value, saved.acp.command);
  const draft = JSON.parse(ui.get("config").value);
  draft.workspace = "/typed/path";
  edit(ui.get("config"), JSON.stringify(draft));
  const saves = ui.calls.filter((c) => c.operation === "configuration_save").length;
  await ui.get("config-save").onclick();
  assert.equal(ui.calls.filter((c) => c.operation === "configuration_save").length, saves);
  assert.match(ui.get("config-json-feedback").textContent, /请通过系统选择器填写本地路径/);
});

test("reply shortcut changes only reply, follows default, and restores active selection after rejection", async () => {
  let rejectSave = false;
  let saved = { workspace: "/workspace", speech: { stt: null, tts: null }, models: {
    providers: [{ id: "p", name: "Provider", models: [{ id: "general" }, { id: "fast" }] }],
    default: { provider: "p", model: "general" }, overrides: { route: { provider: "p", model: "fast" }, summary: { provider: "p", model: "general" } },
  } };
  const ui = await page((op, args) => {
    if (op === "configuration" || op === "configuration_active") return JSON.parse(JSON.stringify(saved));
    if (op === "configuration_save") {
      if (rejectSave) throw new Error("model unavailable");
      saved = JSON.parse(JSON.stringify(args.configuration));
    }
    return null;
  });
  const original = JSON.parse(JSON.stringify(saved));
  ui.get("reply-model").value = JSON.stringify(["p", "fast"]);
  await ui.get("reply-model").onchange();
  assert.deepEqual(saved, { ...original, models: { ...original.models, overrides: { ...original.models.overrides, reply: { provider: "p", model: "fast" } } } });
  assert.equal(ui.get("reply-model").value, JSON.stringify(["p", "fast"]));
  rejectSave = true;
  ui.get("reply-model").value = "";
  await ui.get("reply-model").onchange();
  assert.equal(ui.get("reply-model").value, JSON.stringify(["p", "fast"]));
  assert.match(ui.get("error").textContent, /model unavailable/);
  rejectSave = false;
  ui.get("reply-model").value = "";
  await ui.get("reply-model").onchange();
  assert.deepEqual(saved, original);
  assert.equal(ui.get("reply-model").value, "");
});

test("voice presentation follows confirmed channel, preserves draft, and recovers after channel loss", async () => {
  let channel = null, rejectStart = true;
  const ui = await page((op) => {
    if (op === "health") return { voice_available: true, voice_channel_id: channel };
    if (op === "voice_start") { if (rejectStart) throw new Error("permission denied"); channel = "channel"; }
    if (op === "voice_stop") channel = null;
    return null;
  });
  ui.get("input").value = "unfinished draft";
  await ui.get("voice").onclick();
  assert.equal(ui.get("text-entry").hidden, false);
  assert.equal(ui.get("voice-edge").hidden, true);
  rejectStart = false;
  await ui.get("voice").onclick();
  assert.equal(ui.get("text-entry").hidden, true);
  assert.equal(ui.get("voice-panel").hidden, false);
  assert.equal(ui.get("voice-edge").hidden, false);
  assert.equal(ui.get("send").disabled, true);
  await ui.get("composer").onsubmit(event());
  assert.ok(!ui.calls.some((c) => c.operation === "input"));
  await ui.get("voice").onclick();
  assert.equal(ui.get("text-entry").hidden, false);
  assert.equal(ui.get("input").value, "unfinished draft");
  await ui.get("voice").onclick();
  channel = null;
  await ui.refresh();
  assert.equal(ui.get("voice-edge").hidden, true);
  assert.equal(ui.get("voice-panel").hidden, true);
  assert.equal(ui.get("input").value, "unfinished draft");
});

test("VAD controls save numeric values without changing selected speech models", async () => {
  let saved = { workspace: "/workspace", speech: { stt: { provider: "sensevoice", model_path: "/model", tokens_path: "/tokens" }, tts: null } };
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
    return null;
  });
  await ui.get("settings").onclick();
  const vad = ui.get("speech-settings").children[2];
  assert.equal(labelControl(vad, "停顿等待（毫秒）").value, 300);
  edit(labelControl(vad, "起声阈值"), "0.4");
  edit(labelControl(vad, "结束阈值"), "0.25");
  edit(labelControl(vad, "起声确认（毫秒）"), "128");
  edit(labelControl(vad, "停顿等待（毫秒）"), "1200");
  await ui.get("config-save").onclick();
  assert.deepEqual(saved.speech.vad, { speech_threshold: 0.4, silence_threshold: 0.25, min_speech_ms: 128, min_silence_ms: 1200 });
  assert.equal(saved.speech.stt.model_path, "/model");
  assert.equal(saved.speech.tts, null);
});

test("hold-to-pause serializes fast release, supports keyboard and recovers on focus loss", async () => {
  let paused = false, finishPause;
  const ui = await page(async (op) => {
    if (op === "health") return { voice_channel_id: "channel", voice_input_paused: paused };
    if (op === "voice_pause") {
      await new Promise((resolve) => { finishPause = resolve; });
      paused = true;
    }
    if (op === "voice_resume") paused = false;
    return null;
  });
  const button = ui.get("voice-pause");
  const press = button.onpointerdown({ ...event(), button: 0, pointerId: 1 });
  const release = button.onpointerup({ pointerId: 1 });
  await Promise.resolve();
  finishPause();
  await press; await release;
  assert.deepEqual(ui.calls.filter((c) => c.operation.startsWith("voice_")).map((c) => c.operation), ["voice_pause", "voice_resume"]);
  assert.equal(button.attributes["aria-pressed"], "false");
  const keyPress = button.onkeydown({ ...event(), key: " ", repeat: false });
  await Promise.resolve(); finishPause(); await keyPress;
  assert.equal(button.attributes["aria-pressed"], "true");
  assert.equal(ui.get("voice-heading").textContent, "收音已暂停");
  await button.onblur();
  assert.equal(button.attributes["aria-pressed"], "false");
  assert.ok(!ui.calls.some((c) => ["voice_stop", "voice_start", "interrupt"].includes(c.operation)));
  assert.deepEqual(JSON.parse(JSON.stringify(ui.calls.find((c) => c.operation === "voice_pause").args)), { channel_id: "channel" });
});

const fieldFeedback = (root, label) => {
  const wrapper = findElement(root, (e) => e.textContent === label && e.children?.length >= 1);
  assert.ok(wrapper, `Missing field ${label}`);
  return wrapper.children.find((e) => e.className === "field-feedback");
};

test("missing provider and speech fields block save with local text and preserve drafts", async () => {
  let saved = { http: {}, workspace: "/workspace", speech: null };
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
    return null;
  });
  await ui.get("settings").onclick();
  ui.get("provider-add").onclick();
  choose(labelControl(ui.get("speech-settings").children[0], "实现"), "aliyun");
  await ui.get("config-save").onclick();
  assert.equal(ui.calls.filter((c) => c.operation === "configuration_save").length, 0);
  assert.equal(ui.get("error").hidden, true);
  const provider = ui.get("model-providers").children[0];
  assert.match(fieldFeedback(provider, "Base URL（包含 API 版本前缀）").textContent, /请填写/);
  assert.match(fieldFeedback(provider, "API Key").textContent, /请填写API Key/);
  const stt = ui.get("speech-settings").children[0];
  assert.match(fieldFeedback(stt, "完整接入地址").textContent, /请填写/);
  edit(labelControl(provider, "Base URL（包含 API 版本前缀）"), "https://provider.example/v1");
  edit(labelControl(provider, "API Key"), "direct-private-key");
  assert.equal(fieldFeedback(provider, "API Key").hidden, true);
  choose(labelControl(stt, "实现"), "");
  await ui.get("config-save").onclick();
  assert.equal(saved.models.providers[0].api_key, "direct-private-key");
  assert.equal(saved.models.default, null);
  assert.equal(saved.speech.stt, null);
  assert.equal(saved.http.token, "");
  assert.ok(!JSON.stringify(saved).includes("_env"));
  assert.equal(ui.get("config-feedback").textContent, "已保存并应用。");
});

test("backend field failures stay beside their provider and keep unsaved text", async () => {
  const saved = { http: {}, workspace: "/workspace", models: { providers: [
    { id: "main", name: "Main", base_url: "https://provider.example/v1", protocol: "openai_compatible", api_key: "direct-key", models: [{ id: "model" }] },
  ], default: null, overrides: {} } };
  const ui = await page((op) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") throw { code: "invalid_configuration", field: "models.providers[0].base_url", message: "请填写有效的 HTTPS Base URL。" };
    return null;
  });
  await ui.get("settings").onclick();
  const card = ui.get("model-providers").children[0];
  edit(labelControl(card, "Base URL（包含 API 版本前缀）"), "bad-url");
  await ui.get("config-save").onclick();
  assert.equal(fieldFeedback(card, "Base URL（包含 API 版本前缀）").textContent, "请填写有效的 HTTPS Base URL。");
  assert.equal(labelControl(card, "Base URL（包含 API 版本前缀）").value, "bad-url");
  assert.equal(ui.get("error").hidden, true);
  assert.equal(ui.calls.filter((c) => c.operation === "configuration").length, 1, "failed save must not reload or discard the draft");
});

test("advanced JSON problems are shown in their editor without a global banner", async () => {
  const ui = await page((op) => op === "configuration" ? { http: {}, workspace: "/workspace" } : null);
  await ui.get("settings").onclick();
  ui.get("config").value = "{";
  await ui.get("config-save").onclick();
  assert.equal(ui.get("config-json-feedback").hidden, false);
  assert.equal(ui.get("config-details").open, true);
  assert.equal(ui.get("error").hidden, true);
  assert.equal(ui.calls.filter((c) => c.operation === "configuration_save").length, 0);
});
