import assert from "node:assert/strict";
import { webcrypto } from "node:crypto";
import test from "node:test";
import { readFile } from "node:fs/promises";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createContext, SourceTextModule } from "node:vm";

// Minimal DOM fixture for interaction tests; the real HTML supplies the IDs.
class Element {
  children = []; attributes = {}; value = ""; disabled = false; hidden = false;
  textContent = ""; scrollTop = 0; scrollHeight = 0; clientHeight = 0; dataset = {};
  append(...nodes) { for (const node of nodes) this.insertBefore(node, null); }
  prepend(...nodes) { for (const node of nodes.reverse()) this.insertBefore(node, this.children[0]); }
  insertBefore(node, before) {
    node.remove?.();
    node.parentNode = this;
    this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, node);
  }
  remove() {
    if (this.parentNode) this.parentNode.children.splice(this.parentNode.children.indexOf(this), 1);
    this.parentNode = null;
  }
  replaceWith(node) { this.parentNode.insertBefore(node, this); this.remove(); }
  getBoundingClientRect() { return { top: 0, bottom: 1 }; }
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
  const listeners = new Map(), calls = [], modules = new Map(), timers = [];
  const context = createContext({
    crypto: webcrypto,
    document: {
      body: new Element(), addEventListener() {},
      getElementById: (id) => { assert.ok(elements.has(id), `Missing HTML element ${id}`); return elements.get(id); },
      createElement: () => new Element(), createElementNS: () => new Element(),
      createTextNode: (text) => ({ textContent: text }),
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
        if (operation === "messages") return await invoke(operation, args) ?? { items: [], total: 0 };
        return invoke(operation, args);
      } },
      event: { listen: async (name, fn) => listeners.set(name, fn) },
    } },
    setTimeout: fn => timers.push(fn),
  });
  async function load(path) {
    if (modules.has(path)) return modules.get(path);
    const module = new SourceTextModule(readFileSync(path, "utf8"), { context, identifier: path });
    modules.set(path, module);
    await module.link((specifier, parent) => load(resolve(dirname(parent.identifier), specifier)));
    return module;
  }
  await (await load(resolve(root, "app.js"))).evaluate();
  // Flush the app's asynchronous listener registration and initial refresh.
  for (let i = 0; i < 30; ++i) await Promise.resolve();
  const get = (id) => elements.get(id);
  return {
    get, calls, timers,
    async flush() { for (const fn of timers.splice(0)) fn(); for (let i = 0; i < 40; i++) await Promise.resolve(); },
    tab: async (resource) => get("tabs").children.find((b) => b.dataset.resource === resource).onclick(),
    emit: (payload) => listeners.get("orchestrator-event")({ payload }),
    refresh: () => get("refresh").onclick(),
  };
}

const event = () => ({ preventDefault() {} });

test("voice and typed input are shown once per stored message, even for identical text", async () => {
  const items = [
    { role: "User", state: "Complete", tags: ["项目A", "发布"], content: { text: "<b>你好</b>" } },
    { role: "Assistant", state: "Streaming", content: { parts: [{ text: "第一行" }, { Text: "第二行" }] } },
    { role: "Assistant", state: "Interrupted", content: { text: "部分回复" } },
    { role: "System", state: "Complete", content: { text: "系统消息" } },
    { role: "Tool", state: "Complete", content: { text: "工具结果" } },
  ];
  const ui = await page((op) => op === "messages" ? { items, total: items.length } : null);
  await ui.refresh();
  const bubbles = ui.get("records").children;
  assert.deepEqual(bubbles.map((b) => b.dataset.role), ["user", "assistant", "assistant", "system", "tool"]);
  assert.deepEqual(bubbles.map((b) => b.children[0].textContent), ["你 · #项目A · #发布", "Furica · 生成中", "Furica · 已打断", "系统", "工具"]);
  assert.equal(bubbles[0].children[1].textContent, "<b>你好</b>");
  assert.equal(bubbles[1].children[1].textContent, "第一行\n第二行");
  ui.emit({ kind: "transcript", user: true, text: "口述内容", final_chunk: true });
  assert.equal(ui.get("pending-replies").children.length, 0);
  for (const [id, source] of [["voice-1", { UserVoice: {stt: null} }], ["text-1", "UserText"]]) {
    items.push({ id, source, role: "User", state: "Complete", content: {text: "口述内容"} });
  }
  await ui.refresh();
  await ui.refresh();
  const repeated = ui.get("records").children.filter(row => row.children[1].textContent === "口述内容");
  assert.equal(repeated.length, 2);
  assert.ok(repeated.every(row => row.dataset.role === "user" && row.children[0].textContent === "你"));
});

test("newest history opens first, older batches prepend, and new messages append without gaps", async () => {
  const rows = Array.from({length: 157}, (_, i) => ({ id: i, role: "User", content: {text: String(i)} }));
  const ui = await page((op, {offset, limit}) => op === "messages"
    ? { items: rows.slice(offset, offset + limit), total: rows.length } : null);
  await ui.refresh();
  const list = ui.get("records"), texts = () => list.children.map(row => row.children[1].textContent);
  assert.deepEqual(texts(), rows.slice(-50).map(row => row.content.text));
  const anchor = list.children[0];
  await ui.get("record-scroll").onscroll();
  assert.equal(list.children.length, 100);
  assert.equal(list.children[50], anchor);
  rows.push({id: 157, role: "Assistant", content: {text: "157"}});
  await ui.refresh();
  await ui.get("record-scroll").onscroll();
  await ui.get("record-scroll").onscroll();
  assert.deepEqual(texts(), rows.map(row => row.content.text));
  assert.equal(ui.get("record-scroll").onscroll(), undefined);
});

test("scrolling appends older tasks and preserves targeted steering, cancel and terminal controls", async () => {
  let state = "Running";
  const ui = await page((op, args) => {
    if (op === "tasks") return Array.from({ length: args.offset ? 1 : 51 }, (_, i) => ({ task_id: `task-${args.offset + i}`, purpose: "reply", state }));
    if (op === "task") return { task_id: args.task_id, state, result: { text: "reply" }, error: null };
    return null;
  });
  await ui.tab("tasks");
  assert.equal(ui.get("tasks-list").children.length, 50);
  assert.equal(ui.get("tasks-list").children[0].dataset.id, "task-0");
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
  await ui.get("tasks-list").onscroll();
  assert.equal(ui.get("tasks-list").children.length, 51);
  assert.equal(ui.get("tasks-list").children[50].dataset.id, "task-50");
  assert.equal(ui.get("tasks-list").children[0].getAttribute("aria-current"), "true");
  assert.equal(ui.get("tasks-list").onscroll(), undefined);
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
  assert.equal(ui.get("pending-replies").children.length, 2);
  const [first, second] = ui.get("pending-replies").children;
  assert.equal(first.dataset.role, "assistant");
  assert.equal(first.children[0].textContent, "Furica");
  assert.equal(first.children[1].textContent, "one finished");
  assert.equal(second.children[1].textContent, "two");
  ui.emit({ kind: "error", code: "reply_failed" });
  assert.equal(ui.get("error").textContent, "reply_failed");
});

test("history takes over the streaming bubble by round ID and ignores delayed events", async () => {
  const items = [];
  const ui = await page(op => op === "messages" ? { items: [...items], total: items.length } : null);
  const delta = {kind: "transcript", task_id: "reply", generation: 1, stream_id: "reply:0", text: "Hello"};
  ui.emit(delta);
  const bubble = ui.get("pending-replies").children[0];
  items.push({id: "m1", role: "Assistant", source_message_id: "reply:0", content: {kind: "assistant", parts: [{ReasoningSummary: "notes"}, {Text: "Hello"}]}});
  await ui.refresh();
  assert.equal(ui.get("records").children[0], bubble);
  assert.equal(bubble.children[1].textContent, "Hello");
  ui.emit(delta);
  ui.emit({...delta, message_id: "m1", snapshot: true, final_chunk: true});
  assert.equal(ui.get("pending-replies").children.length, 0);
  ui.emit({...delta, stream_id: "reply:1"});
  assert.equal(ui.get("pending-replies").children.length, 1);
  items.push({...items[0], id: "m2", source_message_id: "reply:1"});
  await ui.refresh();
  assert.equal(ui.get("records").children.length, 2);
  assert.equal(ui.get("pending-replies").children.length, 0);
});

test("a truncated text snapshot replaces streamed deltas", async () => {
  const ui = await page(() => null);
  const reply = { kind: "transcript", task_id: "partial", generation: 1, user: false, final_chunk: false };
  ui.emit({ ...reply, text: "first " });
  ui.emit({ ...reply, text: "first part", snapshot: true });
  const [label, body] = ui.get("pending-replies").children[0].children;
  assert.equal(label.textContent, "Furica · 生成中");
  assert.equal(body.textContent, "first part");
});

test("interruption freezes old text and accepts a new generation on the same primary task", async () => {
  const ui = await page(() => null);
  ui.emit({ kind: "transcript", task_id: "primary", generation: 1, user: false, text: "heard ", final_chunk: false });
  ui.emit({ kind: "transcript", task_id: "primary", generation: 1, user: false, text: "prefix", final_chunk: false });
  assert.equal(ui.get("pending-replies").children[0].children[1].textContent, "heard prefix");
  ui.emit({ kind: "output_interrupted", task_id: "primary", interrupted_generation: 1, generation: 2 });
  ui.emit({ kind: "transcript", task_id: "primary", generation: 1, user: false, text: "late text", final_chunk: false });
  ui.emit({ kind: "transcript", task_id: "primary", generation: 1, user: false, text: "late final", final_chunk: true });
  assert.equal(ui.get("pending-replies").children.length, 1);
  assert.equal(ui.get("pending-replies").children[0].children[1].textContent, "heard prefix");
  ui.emit({ kind: "transcript", task_id: "primary", generation: 3, user: false, text: "new answer", final_chunk: true });
  assert.equal(ui.get("pending-replies").children.length, 2);
  assert.equal(ui.get("pending-replies").children[1].children[1].textContent, "new answer");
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
const keyToggle = control => control.parentNode.parentNode.children[1];
const editKey = (root, value) => {
  const control = labelControl(root, "API Key");
  if (control.readOnly) keyToggle(control).onclick();
  edit(control, value);
};

test("provider presets initialize independent editable drafts and preserve existing model selections", async () => {
  const reference = { provider: "existing", model: "general" };
  let saved = { workspace: "/workspace", models: {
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
  editKey(cards()[1], "NEW_KEY");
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
  editKey(cards()[2], "SECOND_KEY");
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
  let saved = { workspace: "/workspace", models: { providers: [], default: null, overrides: {} }, speech: null };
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
  editKey(card, "PROVIDER_KEY");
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
  choose(labelControl(ui.get("model-selections"), "消息路由与标签"), JSON.stringify([providerId, "fast"]));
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
  editKey(replacement, "PROVIDER_KEY");
  await ui.get("config-save").onclick();
  assert.notEqual(saved.models.providers[0].id, providerId, "new providers must not inherit the identity of deleted providers");
});

test("speech forms independently configure local STT and cloud TTS with built-in VAD", async () => {
  let saved = { workspace: "/workspace", speech: null };
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
    return null;
  }, ({ title }) => title === "ONNX 模型绝对路径" ? "/models/stt.onnx" : "/models/tokens.txt");
  await ui.get("settings").onclick();
  choose(labelControl(ui.get("speech-settings").children[0], "服务来源"), "sensevoice");
  const paths = ui.get("speech-settings").children[0].children.find((e) => e.className === "config-grid").children;
  for (const path of paths) {
    assert.equal(path.children[0].children[0].readOnly, true);
    await namedButton(path, "选择文件…").onclick();
  }
  choose(labelControl(ui.get("speech-settings").children[1], "服务来源"), "aliyun");
  const tts = ui.get("speech-settings").children[1];
  edit(labelControl(tts, "完整接入地址"), "wss://provider.example/tts");
  edit(labelControl(tts, "模型 ID"), "tts-model");
  editKey(tts, "TTS_KEY");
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
    workspace: "/old workspace", speech: null,
    acp: null,
    limits: { max_runs: 3 },
  };
  let selected = "/Users/测试/工作 空间";
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
    return null;
  }, () => { if (selected instanceof Error) throw selected; return selected; });
  await ui.get("settings").onclick();
  await ui.get("acp-connect").onclick();
  const paths = { children: [ui.get("runtime-paths"), ui.get("acp-manual")] };
  edit(labelControl(paths, "Agent 名称"), "my-agent");
  edit(labelControl(paths, "启动参数（JSON 字符串数组）"), '["--stdio"]');
  assert.equal(labelControl(paths, "工作区文件夹").readOnly, true);
  assert.equal(labelControl(paths, "ACP 可执行文件").readOnly, true);
  assert.ok(!("workspace" in JSON.parse(ui.get("config").value)));
  assert.ok(!("acp" in JSON.parse(ui.get("config").value)));
  await namedButton(paths, "选择文件夹…").onclick();
  assert.equal(labelControl(paths, "工作区文件夹").value, selected);
  assert.equal(saved.workspace, "/old workspace", "selection must not apply the configuration");
  const folderCall = ui.calls.find((c) => c.command === "select_local_path");
  assert.equal(folderCall.args.directory, true);
  assert.equal(folderCall.args.current, "/old workspace");
  selected = null;
  await namedButton(paths, "选择文件夹…").onclick();
  assert.equal(labelControl(paths, "工作区文件夹").value, "/Users/测试/工作 空间");
  selected = new Error("无法打开系统选择器");
  await namedButton(paths, "选择文件…").onclick();
  assert.equal(labelControl(paths, "ACP 可执行文件").value, "");
  assert.match(ui.get("error").textContent, /无法打开系统选择器/);
  selected = "/Applications/Agent Tools/agent";
  await namedButton(paths, "选择文件…").onclick();
  assert.equal(ui.calls.filter((c) => c.command === "select_local_path").at(-1).args.directory, false);
  await ui.get("config-save").onclick();
  assert.equal(saved.workspace, "/Users/测试/工作 空间");
  assert.equal(saved.acp.command, selected);
  assert.match(saved.acp.agent_id, /^manual:[a-f0-9]{32}:my-agent$/);
  assert.deepEqual(saved.acp.args, ["--stdio"]);
  assert.deepEqual(saved.limits, { max_runs: 3 });
  assert.equal(labelControl(paths, "工作区文件夹").value, saved.workspace);
  assert.equal(ui.get("acp-manual").hidden, true);
  assert.equal(ui.get("acp-manual").children.length, 0);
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
  let saved = { workspace: "/workspace", speech: null };
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
    return null;
  });
  await ui.get("settings").onclick();
  ui.get("provider-add").onclick();
  choose(labelControl(ui.get("speech-settings").children[0], "服务来源"), "aliyun");
  await ui.get("config-save").onclick();
  assert.equal(ui.calls.filter((c) => c.operation === "configuration_save").length, 0);
  assert.equal(ui.get("error").hidden, true);
  const provider = ui.get("model-providers").children[0];
  assert.match(fieldFeedback(provider, "Base URL（包含 API 版本前缀）").textContent, /请填写/);
  assert.match(fieldFeedback(provider, "API Key").textContent, /请填写API Key/);
  const stt = ui.get("speech-settings").children[0];
  assert.match(fieldFeedback(stt, "完整接入地址").textContent, /请填写/);
  edit(labelControl(provider, "Base URL（包含 API 版本前缀）"), "https://provider.example/v1");
  editKey(provider, "direct-private-key");
  assert.equal(fieldFeedback(provider, "API Key").hidden, true);
  choose(labelControl(stt, "服务来源"), "");
  await ui.get("config-save").onclick();
  assert.equal(saved.models.providers[0].api_key, "direct-private-key");
  assert.equal(saved.models.default, null);
  assert.equal(saved.speech.stt, null);
  assert.equal(Object.hasOwn(saved, "http"), false);
  assert.ok(!JSON.stringify(saved).includes("_env"));
  assert.equal(ui.get("config-feedback").textContent, "已保存并应用。");
});

test("API keys are masked in editable fields and the active preview without altering saved values", async () => {
  let saved = { workspace: "/workspace", models: { providers: [{
    id: "main", name: "Main", base_url: "https://gateway.example/v1", api_key: "abc-private-xyz",
    protocol: "openai_compatible", models: [],
  }] }, speech: {
    stt: { provider: "aliyun", endpoint: "wss://speech.example", model: "text", api_key: "短钥" },
    tts: { provider: "aliyun", endpoint: "wss://speech.example", model: "audio", voice: "voice", api_key: "tts-hidden-end" },
  } };
  const ui = await page((op, args) => {
    if (op === "configuration" || op === "configuration_active") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
    return null;
  });
  await ui.get("settings").onclick();
  const provider = ui.get("model-providers").children[0];
  const [stt, tts] = ui.get("speech-settings").children;
  const control = labelControl(provider, "API Key"), eye = keyToggle(control);
  assert.equal(control.value, "abc********xyz");
  assert.equal(labelControl(stt, "API Key").value, "********");
  assert.equal(labelControl(tts, "API Key").value, "tts********end");
  assert.equal(control.readOnly, true);
  assert.equal(eye.getAttribute("aria-label"), "显示 API Key");
  eye.onclick();
  assert.equal(control.readOnly, false);
  assert.equal(control.value, "abc-private-xyz");
  assert.equal(eye.getAttribute("aria-label"), "隐藏 API Key");
  edit(control, "new-real-value");
  eye.onclick();
  assert.equal(control.value, "new********lue");
  await ui.get("config-save").onclick();
  assert.equal(saved.models.providers[0].api_key, "new-real-value");
  assert.equal(saved.speech.stt.api_key, "短钥");
  assert.equal(saved.speech.tts.api_key, "tts-hidden-end");
  await ui.get("config-active").onclick();
  const active = JSON.parse(ui.get("active-config").textContent);
  assert.equal(active.models.providers[0].api_key, "new********lue");
  assert.equal(active.speech.stt.api_key, "********");
  assert.equal(active.speech.tts.api_key, "tts********end");
});

test("backend field failures stay beside their provider and keep unsaved text", async () => {
  const saved = { workspace: "/workspace", models: { providers: [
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
  const ui = await page((op) => op === "configuration" ? { workspace: "/workspace" } : null);
  await ui.get("settings").onclick();
  ui.get("config").value = "{";
  await ui.get("config-save").onclick();
  assert.equal(ui.get("config-json-feedback").hidden, false);
  assert.equal(ui.get("config-details").open, true);
  assert.equal(ui.get("error").hidden, true);
  assert.equal(ui.calls.filter((c) => c.operation === "configuration_save").length, 0);
});

test("manual agents preserve local configurations and accept identical names, programs and arguments", async () => {
  const local = { agent_id: "opencode", command: "/tools/opencode", args: ["acp"] };
  let saved = { workspace: "/workspace", acp: local };
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
  }, () => local.command);
  await ui.get("settings").onclick();
  assert.equal(ui.get("acp-detect"), undefined);
  assert.ok(!ui.calls.some(c => c.operation === "acp_detect"));
  const list = ui.get("acp-agents"), form = ui.get("acp-manual");
  assert.equal(list.children.length, 1);
  assert.ok(findElement(list, e => e.textContent === "手动添加 · /tools/opencode"));
  for (let i = 0; i < 2; i++) {
    ui.get("acp-connect").onclick();
    edit(labelControl(form, "Agent 名称"), local.agent_id);
    await namedButton(form, "选择文件…").onclick();
    edit(labelControl(form, "启动参数（JSON 字符串数组）"), "invalid");
    await ui.get("config-save").onclick();
    assert.equal(form.hidden, false);
    assert.equal(list.children.length, i + 1);
    edit(labelControl(form, "启动参数（JSON 字符串数组）"), JSON.stringify(local.args));
    await ui.get("config-save").onclick();
    assert.equal(form.hidden, true);
  }
  assert.deepEqual(saved.acp, local);
  const [a, b] = saved.acp_fallbacks;
  assert.equal(new Set([local.agent_id, a.agent_id, b.agent_id]).size, 3);
  assert.deepEqual({...a, agent_id: local.agent_id}, local);
  assert.deepEqual({...b, agent_id: local.agent_id}, local);
  assert.deepEqual(list.children.map(c => c.getAttribute("aria-label")), ["opencode", "opencode", "opencode"]);
  namedButton(list.children[2], "设为默认").onclick();
  namedButton(list.children[2], "删除").onclick();
  await ui.get("config-save").onclick();
  assert.deepEqual(saved.acp, b);
  assert.deepEqual(saved.acp_fallbacks, [local]);
  namedButton(list.children[0], "删除").onclick();
  await ui.get("config-save").onclick();
  assert.deepEqual(saved.acp, local);
  assert.equal(saved.acp_fallbacks, undefined);
});

test("Agent details are fetched on demand for the selected invocation and cleared on collapse", async () => {
  const row = { id: "run-one", agent_id: "worker", tags: ["发布"], sessionId: "remote-a", state: "completed" };
  let loads = 0;
  const ui = await page((op, args) => {
    if (op === "runs") return { items: [row], total: 1 };
    if (op === "agent_history") {
      assert.equal(args.run_id, "run-one");
      return [
        { sessionUpdate: "agent_message_chunk", messageId: "message-one", content: { type: "text", text: "from agent " } },
        { sessionUpdate: "agent_message_chunk", messageId: "message-one", content: { type: "text", text: String(++loads) } },
        { sessionUpdate: "tool_call_update", status: "completed" },
      ];
    }
  });
  await ui.tab("runs");
  await ui.refresh();
  const [header, metadata, button, details, raw] = ui.get("records").children[0].children;
  assert.match(header.textContent, /#发布/);
  assert.equal(metadata.children[0].textContent, "已完成");
  assert.match(raw.children[1].textContent, /remote-a/);
  assert.equal(loads, 0);
  await button.onclick();
  assert.equal(details.children[0].children[1].textContent, "from agent 1");
  assert.equal(details.children[1].children[0].textContent, "Agent 事件详情");
  row.updated_at_ms = 1796500000000;
  await ui.refresh();
  assert.equal(ui.get("records").children[0].children[3], details);
  assert.equal(details.hidden, false);
  await button.onclick();
  assert.equal(details.hidden, true);
  assert.equal(details.children.length, 0);
  await button.onclick();
  assert.equal(details.children[0].children[1].textContent, "from agent 2");
});

test("stored replies preserve literal text, code, and expandable structured parts", async () => {
  const items = [{
    role: "Assistant", state: "Complete", content: { kind: "assistant", parts: [
      { Text: "示例\n\n```html\n" }, { Text: "<em>文字</em>\n```\n\n结束" },
      { ToolCall: { name: "lookup", arguments: { id: 0 } } }, { ReasoningSummary: "核对结果" },
    ] },
  }, {
    role: "Assistant", state: "Interrupted", content: { text: "未闭合示例\n```js\nconst answer = 42;" },
  }];
  const ui = await page(op => op === "messages" ? { items, total: items.length } : null);
  await ui.refresh();
  const [reply, interrupted] = ui.get("records").children;
  const [intro, code, ending, tool, summary] = reply.children[1].children;
  assert.equal(intro.textContent, "示例");
  assert.equal(code.children[0].textContent, "<em>文字</em>");
  assert.equal(ending.textContent, "结束");
  assert.equal(tool.children[0].textContent, "调用工具 · lookup");
  assert.match(tool.children[1].textContent, /"id": 0/);
  assert.equal(summary.children[1].textContent, "核对结果");
  assert.equal(interrupted.children[1].textContent, items[1].content.text);
});

test("tool records keep the last successful read and preserve expanded diagnostics on refresh", async () => {
  let unavailable = false;
  const tool = { id: "call-1", title: "查找文件", name: "search", state: "Running", input: false, output: null };
  const ui = await page(op => {
    if (op !== "tool-calls") return null;
    if (unavailable) throw new Error("temporarily unavailable");
    return { items: [tool], total: 1 };
  });
  await ui.tab("tool-calls");
  const [article] = ui.get("records").children;
  const [heading, metadata, input] = article.children;
  assert.equal(heading.textContent, "查找文件");
  assert.equal(metadata.children[0].textContent, "执行中");
  assert.equal(input.children[1].textContent, "false");
  input.open = true;
  unavailable = true;
  await ui.refresh();
  assert.match(ui.get("workspace-feedback").textContent, /无法读取工具调用/);
  assert.equal(ui.get("records").children[0], article);
  unavailable = false; tool.state = "Completed"; tool.output = 0;
  await ui.refresh();
  assert.equal(ui.get("workspace-feedback").textContent, "");
  assert.equal(article.children[2].open, true);
  assert.equal(article.children[3].children[1].textContent, "0");
});

test("Router changes coalesce, stream fragments do not refresh, and output appears once after resync", async () => {
  const items = [];
  const ui = await page(op => {
    if (op === "messages") return { items, total: items.length };
    if (op === "health") return {playback_generation: 4};
  });
  assert.equal(ui.timers.length, 0);
  ui.emit({kind:"transcript", task_id:"stream", generation:4, text:"a", final_chunk:false});
  ui.emit({kind:"task_progress",task_id:"agent"});
  assert.equal(ui.timers.length, 0);
  items.push({id:"direct",role:"System",state:"Complete",content:{kind:"system",text:"public result"}});
  ui.emit({kind:"journal_changed"});
  ui.emit({kind:"transcript",message_id:"direct",text:"public result",user:false,final_chunk:true});
  assert.equal(ui.timers.length,1);
  await ui.flush();
  assert.equal(ui.get("records").children[0].children[1].textContent,"public result");
  assert.equal(ui.get("pending-replies").children.length,1);
  ui.emit({kind:"resync"});
  await ui.flush();
  assert.equal(ui.get("pending-replies").children.length,0);
  assert.equal(ui.get("records").children.length,1);
  assert.equal(ui.timers.length,0);
});

test("permission requires an explicit advertised choice and uses both identifiers", async () => {
  const pending = [{run_id:"original-run",id:"question",kind:{kind:"permission",title:"<b>read request</b>",summary:"read data",
    options:[{id:"allow-id",kind:"allow_once",name:"Read"},{id:"deny-id",kind:"reject_once",name:"Deny"}]}}];
  const ui=await page((op) => {
    if (op==="pending_questions") return pending;
    if (op==="answer_question") pending.length=0;
  });
  const panel=ui.get("agent-questions");
  assert.equal(panel.hidden,false);
  const form=panel.children[0];
  assert.equal(form.children[1].textContent,"<b>read request</b>");
  form.onsubmit(event());
  assert.ok(!ui.calls.some(c=>c.operation==="answer_question"));
  const buttons=form.children.at(-1).children;
  assert.match(buttons[1].textContent,/本次拒绝/);
  await buttons[1].onclick();
  const requests=ui.calls.filter(c=>c.operation==="answer_question");
  assert.equal(requests.length,1);
  assert.deepEqual(JSON.parse(JSON.stringify(requests[0].args)),{run_id:"original-run",question_id:"question",answer:{action:"submit",content:"deny-id"}});
  assert.equal(panel.hidden,true);
});

test("an escalated form keeps its draft across updates, submits typed values and clears on expiry", async () => {
  const pending=[];
  const ui=await page(op=>op==="pending_questions"?pending:null);
  const panel=ui.get("agent-questions");
  assert.equal(panel.hidden,true);
  pending.push({run_id:"run",id:"form",kind:{kind:"elicitation",message:"Which build?",schema:{
    required:["project"],properties:{project:{type:"string"},number:{type:"integer"},release:{type:"boolean"}}}}});
  ui.emit({kind:"questions_changed"});
  await ui.flush();
  const form=panel.children[0];
  const [, ,project,number,release]=form.children;
  project.children[0].value="draft";
  number.children[0].value="7";
  release.children[0].value="1";
  ui.emit({kind:"resync"});
  await ui.flush();
  assert.equal(panel.children[0],form);
  await form.onsubmit(event());
  const request=ui.calls.find(c=>c.operation==="answer_question");
  assert.deepEqual(JSON.parse(JSON.stringify(request.args)),{run_id:"run",question_id:"form",answer:{action:"submit",content:{project:"draft",number:7,release:false}}});
  pending.length=0;
  ui.emit({kind:"questions_changed"});
  await ui.flush();
  assert.equal(panel.hidden,true);
});

test("Registry selection, default and version updates remain drafts until saved", async () => {
  const local = { agent_id: "codex", command: "/bin/codex-acp", args: [] };
  let saved = { workspace: "/workspace", acp: local };
  let version = "2.9.0", fail = false;
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "acp_registry") return [
      {id:"codex-acp", name:"Codex", version, description:"OpenAI agent", source:"npx"},
      {id:"other", name:"Other", version:"1.0.0", description:"Windows", source:null},
    ];
    if (op === "acp_registry_connect") {
      assert.deepEqual(Object.keys(args).sort(), ["id", "version"]);
      assert.equal(args.version, version);
      if (fail) throw new Error("download failed");
      return {agent_id:"registry:codex-acp", command:`/data/acp-agents/codex-acp/${version}/launch`, args:["/app/bin"]};
    }
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
  });
  await ui.get("settings").onclick();
  assert.equal(ui.get("acp-directory").hidden, true);
  assert.ok(!ui.calls.some(c => c.operation === "acp_registry"));
  await ui.get("acp-browse").onclick();
  const list = ui.get("acp-directory-list");
  assert.equal(namedButton(list, "暂不支持").disabled, true);
  edit(ui.get("acp-search"), "OPENAI");
  assert.equal(list.children.length, 1);
  await namedButton(list, "接入").onclick();
  assert.equal(namedButton(list, "已接入").disabled, true);
  assert.equal(saved.acp.agent_id, "codex");
  assert.equal(ui.get("acp-agents").children[1].getAttribute("aria-label"), "Codex");
  assert.ok(findElement(ui.get("acp-agents"), e => e.textContent === "官方目录 · 2.9.0"));
  assert.ok(findElement(list, e => e.textContent === "2.9.0 · npm · 备用"));
  namedButton(ui.get("acp-agents"), "设为默认").onclick();
  assert.ok(findElement(list, e => e.textContent === "2.9.0 · npm · 默认"));
  await ui.get("config-save").onclick();
  assert.equal(saved.acp.agent_id, "registry:codex-acp");
  assert.deepEqual(saved.acp_fallbacks, [local]);
  saved.acp.auth_method = "existing";
  await ui.get("settings").onclick();
  await ui.get("acp-browse").onclick();
  assert.equal(namedButton(list, "已接入").disabled, true);
  version = "2.10.0";
  await ui.get("acp-refresh").onclick();
  fail = true;
  await namedButton(list, "更新").onclick();
  assert.match(ui.get("acp-directory-status").textContent, /download failed/);
  assert.ok(namedButton(list, "更新"));
  fail = false;
  await namedButton(list, "更新").onclick();
  assert.match(saved.acp.command, /2\.9\.0/);
  await ui.get("config-save").onclick();
  assert.match(saved.acp.command, /2\.10\.0/);
  assert.equal(saved.acp.auth_method, "existing");
  assert.deepEqual(saved.acp_fallbacks, [local]);
  await ui.get("acp-browse").onclick();
  version = "2.8.0";
  await ui.get("acp-refresh").onclick();
  assert.equal(namedButton(list, "已接入").disabled, true);
  namedButton(ui.get("acp-agents"), "删除").onclick();
  assert.equal(namedButton(list, "接入").disabled, false);
  await ui.get("config-save").onclick();
  assert.deepEqual(saved.acp, local);
});

test("only the Registry release maps to its directory row even when manual IDs and commands overlap", async () => {
  const legacy = { agent_id: "registry:demo", command: "/manual", args: [] };
  let version = "1.0.0";
  const launch = () => `/data/acp-agents/demo/${version}/launch`;
  let saved = { workspace: "/workspace", acp: legacy };
  const ui = await page((op, args) => {
    if (op === "configuration") return saved;
    if (op === "configuration_save") saved = JSON.parse(JSON.stringify(args.configuration));
    if (op === "acp_registry") return [{ id: "demo", name: "Demo", version, description: "", source: "binary" }];
    if (op === "acp_registry_connect") return { agent_id: "registry:demo", command: launch(), args: [] };
  }, launch);
  await ui.get("settings").onclick();
  ui.get("acp-connect").onclick();
  edit(labelControl(ui.get("acp-manual"), "Agent 名称"), legacy.agent_id);
  await namedButton(ui.get("acp-manual"), "选择文件…").onclick();
  await ui.get("config-save").onclick();
  const manual = saved.acp_fallbacks[0];
  const list = ui.get("acp-directory-list");
  await ui.get("acp-browse").onclick();
  await namedButton(list, "接入").onclick();
  await ui.get("config-save").onclick();
  const installed = saved.acp_fallbacks[1];
  assert.equal(installed.command, manual.command);
  assert.equal(new Set([legacy, manual, installed].map(a => a.agent_id)).size, 3);
  await ui.get("acp-browse").onclick();
  assert.equal(namedButton(list, "已接入").disabled, true);
  version = "1.0.1";
  await ui.get("acp-refresh").onclick();
  await namedButton(list, "更新").onclick();
  await ui.get("config-save").onclick();
  assert.deepEqual(saved.acp, legacy);
  assert.deepEqual(saved.acp_fallbacks, [manual, { ...installed, command: launch() }]);
  await ui.get("acp-browse").onclick();
  const cards = ui.get("acp-agents");
  namedButton(cards.children[1], "删除").onclick();
  assert.equal(namedButton(list, "已接入").disabled, true);
  namedButton(cards.children[1], "删除").onclick();
  assert.equal(namedButton(list, "接入").disabled, false);
});

test("removing a Registry profile during an update does not restore it when the download completes", async () => {
  let finish;
  const ui = await page(op => {
    if (op === "configuration") return {
      workspace: "/workspace", acp: { agent_id: "registry:demo", command: "/data/acp-agents/demo/1.0.0/launch" },
    };
    if (op === "acp_registry") return [{ id: "demo", name: "Demo", version: "1.0.1", description: "", source: "binary" }];
    if (op === "acp_registry_connect") return new Promise(resolve => { finish = resolve; });
  });
  await ui.get("settings").onclick();
  await ui.get("acp-browse").onclick();
  const list = ui.get("acp-directory-list"), cards = ui.get("acp-agents");
  const pending = namedButton(list, "更新").onclick();
  namedButton(cards, "删除").onclick();
  await ui.get("config-save").onclick();
  assert.ok(!ui.calls.some(c => c.operation === "configuration_save"));
  finish({ agent_id: "registry:demo", command: "/data/acp-agents/demo/1.0.1/launch", args: [] });
  await pending;
  assert.equal(cards.children.length, 0);
  assert.equal(namedButton(list, "接入").disabled, false);
});

test("Registry network failure allows retry and preserves the existing manual draft", async () => {
  let offline = true;
  const ui = await page(op => {
    if (op === "configuration") return {workspace:"/workspace"};
    if (op === "acp_registry") {
      if (offline) throw new Error("offline");
      return [{id:"test", name:"Test", version:"1.0.0", description:"Demo", source:"binary"}];
    }
  });
  await ui.get("settings").onclick();
  ui.get("acp-connect").onclick();
  edit(labelControl(ui.get("acp-manual"), "Agent 名称"), "existing");
  await ui.get("acp-browse").onclick();
  assert.match(ui.get("acp-directory-status").textContent, /offline/);
  offline = false;
  await ui.get("acp-refresh").onclick();
  assert.equal(ui.get("acp-directory-list").children.length, 1);
  assert.equal(labelControl(ui.get("acp-manual"), "Agent 名称").value, "existing");
});

test("Agent calls show literal errors and replies even for end_turn without requesting remote history", async () => {
  const error = "session/new (-32000): <sign in required>";
  const reply = "Warning: model metadata not found\n\nmodel is not supported";
  const items = [
    {id:"a", agent_id:"codex", state:"interrupted", error},
    {id:"b", agent_id:"codex", sessionId:"old", state:"completed", stop_reason:"end_turn", agent_reply:reply},
  ];
  const ui = await page(op => op === "runs" ? {items,total:2} : null);
  await ui.tab("runs");
  const [first,second] = ui.get("records").children;
  const has = (root, text) => Boolean(findElement(root, e => e.textContent === text));
  assert.ok(has(first, error));
  assert.ok(has(second, "轮次结束"));
  assert.ok(has(second, "停止原因 · end_turn"));
  assert.ok(has(second, reply));
  assert.ok(!has(second, "调用错误"));
  assert.ok(!ui.calls.some(c => c.operation === "agent_history"));
});
