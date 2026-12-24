import assert from "node:assert/strict";
import { webcrypto } from "node:crypto";
import test from "node:test";
import { readdir, readFile } from "node:fs/promises";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createContext, SourceTextModule } from "node:vm";

// Minimal DOM fixture for interaction tests; the real HTML supplies the IDs.
class Element {
  constructor(tag = "") { this.tagName = String(tag).toUpperCase(); }
  children = []; attributes = {}; style = {}; value = ""; disabled = false; hidden = false;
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
  getBoundingClientRect() { return { left: 0, top: 0, width: 1, height: 1, right: 1, bottom: 1 }; }
  replaceChildren(...nodes) { this.children = nodes; this.textContent = ""; }
  setAttribute(key, value) { this.attributes[key] = value; }
  getAttribute(key) { return this.attributes[key] ?? null; }
  focus() {}
  setPointerCapture() {}
  requestSubmit() { return this.onsubmit?.({ preventDefault() {} }); }
}

async function page(invoke, selectPath = () => null, prepare, prepareDoc) {
  const root = fileURLToPath(new URL("../ui/", import.meta.url));
  const html = await readFile(resolve(root, "index.html"), "utf8");
  const elements = new Map([...html.matchAll(/\bid="([^"]+)"/g)].map((m) => [m[1], new Element()]));
  for (const tag of html.matchAll(/<[^>]+\bid="([^"]+)"[^>]*>/g)) elements.get(tag[1]).hidden = /\bhidden\b/.test(tag[0]);
  const listeners = new Map(), calls = [], modules = new Map(), timers = [];
  const doc = {
    body: new Element("body"), addEventListener() {},
    getElementById: (id) => { assert.ok(elements.has(id), `Missing HTML element ${id}`); return elements.get(id); },
    createElement: (tag) => new Element(tag), createElementNS: (tag) => new Element(tag),
    createTextNode: (text) => ({ textContent: text }),
  };
  const context = createContext({
    URL, crypto: webcrypto,
    document: doc,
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
  prepare?.(elements);
  prepareDoc?.(elements, doc, context);
  await (await load(resolve(root, "app.js"))).evaluate();
  // Flush the app's asynchronous listener registration and initial refresh.
  for (let i = 0; i < 30; ++i) await Promise.resolve();
  const get = (id) => elements.get(id);
  return {
    get, calls, timers, document: doc,
    async flush() { for (const fn of timers.splice(0)) fn(); for (let i = 0; i < 40; i++) await Promise.resolve(); },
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
  assert.deepEqual(bubbles.map((b) => b.children[0].textContent), ["", "", "", "", ""]);
  assert.deepEqual(bubbles.map((b) => b.children[0].dataset.state ?? ""), ["", "生成中", "已打断", "", ""]);
  assert.ok(bubbles.every((b) => !/你|Furica|系统|工具|#|2026/.test(b.children[0].textContent)));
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
  assert.ok(repeated.every(row => row.dataset.role === "user" && row.children[0].textContent === ""));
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

function bodies(ui) {
  return ui.get("records").children.map((row) => row.children[1]?.textContent ?? "");
}

function messageReads(ui) {
  return JSON.parse(JSON.stringify(ui.calls.filter((call) => call.operation === "messages").map((call) => call.args)));
}

// Readable rows have height; silent tool rows and the empty copy do not fill a 520px viewport by themselves.
function measureHistory(elements, clientHeight = 520, rowHeight = 48) {
  const viewport = elements.get("record-scroll");
  const records = elements.get("records");
  const pending = elements.get("pending-replies");
  viewport.clientHeight = clientHeight;
  const height = (nodes) => nodes.reduce((sum, row) => {
    const name = String(row.className ?? "");
    if (name.includes("message-silent")) return sum;
    if (name.includes("empty-conversation")) return sum + 200;
    return sum + rowHeight;
  }, 0);
  Object.defineProperty(viewport, "scrollHeight", {
    configurable: true,
    get() { return 30 + height(records.children) + height(pending.children); },
  });
}

test("returning from settings shows messages that arrived while it was open", async () => {
  const items = [{ id: "u", role: "User", content: { text: "之前的问题" } }];
  const ui = await page((op) => {
    if (op === "messages") return { items: items.slice(), total: items.length };
    if (op === "configuration") return { workspace: "/workspace", speech: null };
    return null;
  });
  const viewport = ui.get("record-scroll");
  viewport.clientHeight = 200;
  viewport.scrollHeight = 800;
  viewport.scrollTop = 120;
  ui.get("input").value = "未发送的草稿";
  await ui.get("settings").onclick();
  assert.equal(ui.get("conversation").hidden, true);
  items.push({ id: "a", role: "Assistant", content: { text: "设置期间的回复" } });
  ui.emit({ kind: "journal_changed" });
  await ui.flush();
  assert.equal(bodies(ui).includes("设置期间的回复"), false);
  ui.get("config-close").onclick();
  await ui.flush();
  assert.equal(bodies(ui).includes("设置期间的回复"), true);
  assert.equal(ui.get("input").value, "未发送的草稿");
  assert.equal(viewport.scrollTop, 120);

  await ui.get("settings").onclick();
  ui.get("input").value = "第二份草稿";
  viewport.scrollTop = 120;
  items.push({ id: "b", role: "Assistant", content: { text: "主页返回的回复" } });
  ui.emit({ kind: "journal_changed" });
  await ui.flush();
  assert.equal(bodies(ui).includes("主页返回的回复"), false);
  await ui.get("home").onclick(event());
  assert.equal(bodies(ui).includes("主页返回的回复"), true);
  assert.equal(ui.get("input").value, "第二份草稿");
  assert.equal(viewport.scrollTop, 120);
});

test("earlier readable history is loaded when the tail page cannot scroll", async () => {
  const tool = (id) => ({ id, role: "Tool", content: { kind: "tool_result" } });
  const user = (id, text) => ({ id, role: "User", content: { text } });
  const buried = [
    user("u", "更早的问题"),
    { id: "a", role: "Assistant", content: { text: "更早的回复" } },
    ...Array.from({ length: 55 }, (_, index) => tool(`t${index}`)),
  ];
  const buriedUi = await page((op, args) => op === "messages"
    ? { items: buried.slice(args.offset, args.offset + args.limit), total: buried.length } : null, undefined, measureHistory);
  assert.deepEqual(messageReads(buriedUi), [
    { offset: 0, limit: 50 },
    { offset: 7, limit: 50 },
    { offset: 0, limit: 7 },
  ]);
  assert.equal(buriedUi.get("records").children.length, buried.length);
  assert.equal(bodies(buriedUi).includes("更早的问题"), true);
  assert.equal(bodies(buriedUi).includes("更早的回复"), true);
  assert.equal(buriedUi.get("history-view").children.some((node) => node.className === "empty-conversation"), false);

  const rows = [
    ...Array.from({ length: 40 }, (_, index) => user(`early-${index}`, `early-${index}`)),
    ...Array.from({ length: 20 }, (_, index) => user(`mid-${index}`, `mid-${index}`)),
    ...Array.from({ length: 49 }, (_, index) => tool(`tool-${index}`)),
    user("tail", "尾部可见"),
  ];
  const shortUi = await page((op, args) => op === "messages"
    ? { items: rows.slice(args.offset, args.offset + args.limit), total: rows.length } : null, undefined, measureHistory);
  const viewport = shortUi.get("record-scroll");
  assert.deepEqual(messageReads(shortUi), [
    { offset: 0, limit: 50 },
    { offset: 60, limit: 50 },
    { offset: 10, limit: 50 },
  ]);
  assert.equal(shortUi.get("records").children.length, 100);
  assert.equal(bodies(shortUi).includes("early-0"), false);
  assert.equal(bodies(shortUi).includes("early-10"), true);
  assert.equal(bodies(shortUi).includes("尾部可见"), true);
  assert.equal(viewport.scrollHeight - viewport.clientHeight > 1, true);
  assert.equal(viewport.scrollTop, viewport.scrollHeight);
  viewport.scrollTop = 120;
  await shortUi.refresh();
  assert.equal(viewport.scrollTop, 120);
  assert.equal(bodies(shortUi).includes("early-0"), false);
  assert.deepEqual(messageReads(shortUi).slice(-2), [
    { offset: 60, limit: 50 },
    { offset: 10, limit: 50 },
  ]);

  const silent = Array.from({ length: 60 }, (_, index) => tool(`silent-${index}`));
  const silentUi = await page((op, args) => op === "messages"
    ? { items: silent.slice(args.offset, args.offset + args.limit), total: silent.length } : null, undefined, measureHistory);
  assert.deepEqual(messageReads(silentUi), [
    { offset: 0, limit: 50 },
    { offset: 10, limit: 50 },
    { offset: 0, limit: 10 },
  ]);
  assert.equal(silentUi.get("records").children.length, silent.length);
  assert.equal(silentUi.get("records").children.every((node) => String(node.className).includes("message-silent")), true);
  const overlay = silentUi.get("history-view").children.find((node) => node.className === "empty-conversation");
  assert.equal(overlay?.children[0].textContent, "你好，今天想做点什么？");
  assert.equal(silentUi.get("records").children.some((node) => node.className === "empty-conversation"), false);
  const before = messageReads(silentUi).length;
  await silentUi.refresh();
  assert.equal(messageReads(silentUi).length - before, 2);
  silentUi.emit({ kind: "transcript", task_id: "live", stream_id: "live:0", user: false, text: "仍在生成", final_chunk: false });
  await silentUi.refresh();
  assert.equal(silentUi.get("pending-replies").children.length, 1);
  assert.equal(silentUi.get("pending-replies").children[0].children[1].textContent, "仍在生成");
  assert.equal(silentUi.get("history-view").children.some((node) => node.className === "empty-conversation"), false);
  silent.push({ id: "live-row", role: "Assistant", source_message_id: "live:0", content: { text: "仍在生成" } });
  await silentUi.refresh();
  assert.equal(silentUi.get("pending-replies").children.length, 0);
  assert.equal(bodies(silentUi).filter((text) => text === "仍在生成").length, 1);
});

test("interrupt stays hidden until a reply, the primary task, or playback can be stopped", async () => {
  const idle = await page(() => null);
  assert.equal(idle.get("interrupt").hidden, true);
  idle.emit({ kind: "transcript", task_id: "live", user: false, text: "生成", final_chunk: false });
  assert.equal(idle.get("interrupt").hidden, false);
  assert.equal(idle.get("interrupt").disabled, false);
  idle.emit({ kind: "transcript", task_id: "live", user: false, text: "完成", final_chunk: true });
  assert.equal(idle.get("interrupt").hidden, true);
  const active = await page((op) => op === "health" ? { primary_task_id: "main" } : null);
  assert.equal(active.get("interrupt").hidden, false);
  const playback = await page((op) => op === "health" ? { playback_active: true } : null);
  assert.equal(playback.get("interrupt").hidden, false);
});

test("pending input keeps interrupt and queries usable and preserves edited draft", async () => {
  let finishInput;
  const ui = await page((op) => op === "input" ? new Promise((resolve) => { finishInput = resolve; }) : null);
  ui.get("input").value = "first request";
  const pending = ui.get("composer").onsubmit(event());
  assert.equal(ui.get("send").disabled, true);
  assert.equal(ui.get("interrupt").hidden, false);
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

test("Enter and submit show one bubble per send and only new typed rows adopt them", async () => {
  const typed = { role: "User", source: "UserText", content: { text: "你好" } };
  const items = [{ ...typed, id: "old" }];
  const ui = await page((op) => op === "messages" ? { items, total: items.length } : null);
  const input = ui.get("input"), pending = ui.get("pending-replies"), list = ui.get("records");
  const viewport = ui.get("record-scroll");
  viewport.scrollHeight = 900;
  viewport.scrollTop = 100;
  input.value = "你好";
  await input.onkeydown({ ...event(), key: "Enter" });
  assert.equal(input.value, "");
  assert.equal(viewport.scrollTop, 900);
  assert.equal(pending.children[0].children[1].textContent, "你好");
  input.value = "你好";
  await ui.get("composer").onsubmit(event());
  const [first, second] = pending.children;
  assert.equal(pending.children.length, 2);
  ui.emit({ kind: "resync" });
  items[0].state = "Complete";
  items.push({ ...typed, id: "voice", source: { UserVoice: {} } }, { ...typed, id: "one" });
  await ui.flush();
  assert.equal(list.children[2], first);
  assert.equal(pending.children.length, 1);
  items.push({ ...typed, id: "two" });
  await ui.refresh();
  assert.equal(list.children[3], second);
  assert.equal(pending.children.length, 0);
});

test("rejected sends remove the preview and restore text without replacing a newer draft", async () => {
  for (const draft of ["", "下一条"]) {
    let rejectInput;
    const ui = await page((op) => op === "input" ? new Promise((_, reject) => { rejectInput = reject; }) : null);
    const input = ui.get("input");
    input.value = "第一行\n第二行";
    const sending = ui.get("composer").onsubmit(event());
    assert.equal(input.value, "");
    assert.equal(ui.get("pending-replies").children.length, 1);
    input.value = draft;
    rejectInput(new Error("发送失败"));
    await sending;
    assert.equal(input.value, draft || "第一行\n第二行");
    assert.equal(ui.get("pending-replies").children.length, 0);
    assert.equal(ui.get("error").textContent, "发送失败");
  }
});

test("the bubble rises with the scroll and finishes in the stored row even before input resolves", async () => {
  let frame, finish;
  const items = [];
  const ui = await page((op) => {
    if (op === "input") return new Promise((resolve) => { finish = resolve; });
    if (op === "messages") return { items, total: items.length };
  }, undefined, undefined, (elements, doc, context) => {
    context.window.requestAnimationFrame = (callback) => { frame = callback; };
    context.window.matchMedia = () => ({ matches: false });
    context.performance = { now: () => 0 };
    context.getComputedStyle = () => ({ paddingBottom: "18px" });
    elements.get("input").getBoundingClientRect = () => ({ left: 32, bottom: 650, height: 36 });
  });
  const viewport = ui.get("record-scroll");
  viewport.scrollHeight = 1200;
  viewport.clientHeight = 600;
  viewport.scrollTop = 200;
  viewport.getBoundingClientRect = () => ({ top: 0, bottom: 600, height: 600 });
  ui.get("input").value = "上浮";
  const sending = ui.get("composer").onsubmit(event());
  const bubble = ui.get("pending-replies").children[0];
  const body = bubble.children[1];
  bubble.getBoundingClientRect = () => ({ right: 700, bottom: 594, height: 76 });
  const position = () => body.style.transform.match(/translate3d\(([\d.]+)px, ([\d.]+)px/).slice(1).map(Number);
  const [x, y] = position();
  frame(110);
  const [x1, y1] = position(), scroll1 = viewport.scrollTop;
  frame(220);
  const [x2, y2] = position(), scroll2 = viewport.scrollTop;
  // Equal time intervals cover progressively less distance on both axes and in the list.
  assert.ok(x1 - x > x2 - x1 && x2 > x1);
  assert.ok(y - y1 > y1 - y2 && y2 < y1);
  assert.ok(scroll1 - 200 > scroll2 - scroll1 && scroll2 > scroll1 && scroll2 < 600);
  assert.ok(Math.abs((x1 - x) / (x2 - x) - (scroll1 - 200) / (scroll2 - 200)) < 0.001);
  items.push({ id: "saved", source: "UserText", role: "User", content: { text: "上浮" } });
  await ui.refresh();
  assert.equal(ui.get("records").children[0], bubble);
  assert.equal(bubble.dataset.rising, "true");
  frame(500);
  assert.equal(viewport.scrollTop, 600);
  assert.equal(body.style.transform, "");
  assert.equal(bubble.dataset.rising, undefined);
  finish();
  await sending;
});

test("concurrent task previews stay separate and code-only errors stay readable", async () => {
  const ui = await page(() => null);
  ui.emit({ kind: "transcript", task_id: "task-one", user: false, text: "one", final_chunk: false });
  ui.emit({ kind: "transcript", task_id: "task-two", user: false, text: "two", final_chunk: false });
  ui.emit({ kind: "transcript", task_id: "task-one", user: false, text: "one finished", final_chunk: true });
  assert.equal(ui.get("pending-replies").children.length, 2);
  const [first, second] = ui.get("pending-replies").children;
  assert.equal(first.dataset.role, "assistant");
  assert.equal(first.children[0].textContent, "");
  assert.equal(first.children[0].dataset.state, undefined);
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
  assert.equal(bubble.children[1].children.length, 0);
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
  assert.equal(label.textContent, "");
  assert.equal(label.dataset.state, "生成中");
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

function nodesByTag(root, tag) {
  const found = [];
  const visit = (node) => {
    if (node?.tagName === tag) found.push(node);
    for (const child of node?.children ?? []) visit(child);
  };
  visit(root);
  return found;
}

test("history and streaming messages render markdown and hover time without the sender line", async () => {
  const created = new Date(2026, 11, 13, 20, 36).getTime();
  const source = "**当前状态：已接受，还没开始执行，没有任何产物。**\n\n- 已接受\n- 使用 `cargo test`\n\n<script>alert(1)</script>\n\n[安全](https://example.com/docs)\n\n[危险](javascript:alert(1))\n\n[数据](data:text/html,hi)\n\n# 标题\n\n> 引用";
  const items = [{
    role: "Assistant", state: "Complete", tags: ["bike_buddies", "character-switch"], created_at_ms: created,
    content: { text: source },
  }, {
    role: "User", created_at_ms: created, content: { text: "请看 `main.rs` 与 *斜体*、~~删除线~~" },
  }];
  const ui = await page(op => op === "messages" ? { items, total: items.length } : null);
  await ui.refresh();
  const [assistant, user] = ui.get("records").children;
  const meta = assistant.children[0];
  assert.equal(meta.className, "message-meta");
  assert.equal(meta.textContent, "");
  assert.equal(meta.children.length, 1);
  assert.equal(meta.children[0].tagName, "TIME");
  assert.equal(meta.children[0].textContent, "20:36");
  assert.equal(meta.children[0].getAttribute("datetime"), new Date(created).toISOString());
  assert.equal(/Furica|bike_buddies|character-switch|已接受|2026|12月/.test(meta.textContent + meta.children[0].textContent), false);
  assert.equal(user.children[0].children[0].textContent, "20:36");
  assert.equal(items[0].content.text, source);
  const body = assistant.children[1];
  assert.equal(nodesByTag(body, "STRONG")[0].textContent, "当前状态：已接受，还没开始执行，没有任何产物。");
  const itemsInList = nodesByTag(body, "LI");
  assert.equal(itemsInList.length, 2);
  assert.equal(itemsInList[0].textContent, "已接受");
  assert.equal(itemsInList[1].children.find((node) => node.tagName === "CODE").textContent, "cargo test");
  assert.equal(nodesByTag(body, "SCRIPT").length, 0);
  assert.equal(nodesByTag(body, "IMG").length, 0);
  assert.match(body.children.map((node) => node.textContent).join("\n"), /<script>alert\(1\)<\/script>/);
  const link = nodesByTag(body, "A")[0];
  assert.equal(link.getAttribute("href"), "https://example.com/docs");
  assert.equal(link.getAttribute("rel"), "noopener noreferrer");
  assert.equal(link.textContent, "安全");
  let prevented = false;
  link.onclick({ preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(nodesByTag(body, "A").length, 1);
  const shown = body.children.map((node) => node.textContent).join("\n");
  assert.match(shown, /\[危险\]\(javascript:alert\(1\)\)/);
  assert.match(shown, /\[数据\]\(data:text\/html,hi\)/);
  assert.equal(nodesByTag(body, "P").find((node) => node.className === "message-heading").textContent, "标题");
  assert.equal(nodesByTag(body, "BLOCKQUOTE")[0].textContent, "引用");
  assert.equal(nodesByTag(user.children[1], "CODE")[0].textContent, "main.rs");
  assert.equal(nodesByTag(user.children[1], "EM")[0].textContent, "斜体");
  assert.equal(nodesByTag(user.children[1], "S")[0].textContent, "删除线");
  const css = await readFile(new URL("../ui/style.css", import.meta.url), "utf8");
  assert.match(css, /\.message-meta \{[^}]*position:\s*absolute/);
  assert.match(css, /\.message-meta \{[^}]*opacity:\s*0/);
  assert.match(css, /\.message:hover > \.message-meta \{[^}]*opacity:\s*1/);
  assert.doesNotMatch(css, /\.message:focus-within > \.message-meta/);
  const gapAt = css.search(/\.message-body > :is\(p, ul, ol, blockquote, pre, hr, \.message-table\) \+ :is\(p, ul, ol, blockquote, pre, hr, \.message-table\) \{\s*margin-top:\s*0\.65em;\s*\}/);
  assert.ok(gapAt > css.indexOf(".message-body :is(p, ul, ol, blockquote) { margin: 0; }"));
  assert.ok(gapAt > css.indexOf(".message-code {"));
  assert.equal(css.includes(".message-body > * + *"), false);

  const stream = { kind: "transcript", task_id: "md", stream_id: "md:0", user: false, final_chunk: false };
  ui.emit({ ...stream, text: "**当前" });
  const live = ui.get("pending-replies").children[0];
  assert.equal(live.children[1].textContent, "**当前");
  assert.equal(live.children[0].dataset.state, "生成中");
  ui.emit({ ...stream, text: "状态**" });
  assert.equal(nodesByTag(live.children[1], "STRONG")[0].textContent, "当前状态");
  assert.equal(live.children[1].textContent.includes("**"), false);
  ui.emit({ ...stream, text: "替换后的 `代码`", snapshot: true });
  assert.equal(nodesByTag(live.children[1], "STRONG").length, 0);
  assert.equal(nodesByTag(live.children[1], "CODE")[0].textContent, "代码");
  items.push({ id: "md-row", role: "Assistant", state: "Complete", source_message_id: "md:0", created_at_ms: created, content: { text: "**完成**\n\n- 一项" } });
  await ui.refresh();
  assert.equal(ui.get("records").children.at(-1), live);
  assert.equal(nodesByTag(live.children[1], "STRONG")[0].textContent, "完成");
  assert.equal(nodesByTag(live.children[1], "LI")[0].textContent, "一项");
  assert.equal(live.children[0].children[0].textContent, "20:36");
  assert.equal(live.children[0].dataset.state, undefined);
  ui.emit({ ...stream, text: "迟到的片段" });
  assert.equal(nodesByTag(live.children[1], "STRONG")[0].textContent, "完成");
  assert.equal(ui.get("pending-replies").children.length, 0);
});

test("history tables render aligned columns and safe inline content between paragraphs", async () => {
  const text = [
    "结果如下", "| 名称 | 状态 | 数量 |", "| :--- | :---: | ---: |",
    "| **甲** | [详情](https://example.com) | 12 |",
    "| 乙\\|丙 | `a|b` | 3 |",
    "| <img src=x> | [危险](javascript:alert(1)) | |", "以上为全部结果。",
  ].join("\r\n");
  const items = [{ role: "Assistant", content: { text } }];
  const ui = await page(op => op === "messages" ? { items, total: 1 } : null);
  await ui.refresh();
  const body = ui.get("records").children[0].children[1];
  assert.deepEqual(body.children.map(node => node.tagName), ["P", "DIV", "P"]);
  const wrapper = body.children[1];
  assert.equal(wrapper.className, "message-table");
  assert.equal(wrapper.getAttribute("tabindex"), "0");
  const css = await readFile(new URL("../ui/style.css", import.meta.url), "utf8");
  assert.match(css, /\.message-table \{[^}]*overflow-x:\s*auto/);
  assert.match(css, /\.message-table \{[^}]*white-space:\s*nowrap/);
  const [table] = wrapper.children;
  assert.equal(table.tagName, "TABLE");
  assert.deepEqual(table.children.map(node => node.tagName), ["THEAD", "TBODY"]);
  const headers = nodesByTag(table, "TH");
  assert.deepEqual(headers.map(cell => cell.textContent), ["名称", "状态", "数量"]);
  assert.deepEqual(headers.map(cell => cell.dataset.align), ["left", "center", "right"]);
  const rows = table.children[1].children;
  assert.equal(rows.length, 3);
  assert.deepEqual(rows[0].children.map(cell => cell.dataset.align), ["left", "center", "right"]);
  assert.equal(nodesByTag(table, "STRONG")[0].textContent, "甲");
  assert.equal(nodesByTag(table, "CODE")[0].textContent, "a|b");
  assert.deepEqual(nodesByTag(table, "A").map(link => link.textContent), ["详情"]);
  assert.equal(rows[1].children[0].textContent, "乙|丙");
  assert.equal(nodesByTag(table, "IMG").length, 0);
  assert.deepEqual(rows[2].children.map(cell => cell.textContent), ["<img src=x>", "[危险](javascript:alert(1))", ""]);
  assert.equal(items[0].content.text, text);
});

test("streaming tables without outer pipes appear once the delimiter matches the header", async () => {
  const ui = await page(() => null);
  const stream = { kind: "transcript", task_id: "table", user: false, final_chunk: false };
  const start = "项目 | 进度 | 备注\n--- | --- |";
  ui.emit({ ...stream, text: start });
  const body = ui.get("pending-replies").children[0].children[1];
  assert.equal(body.textContent, start);
  ui.emit({ ...stream, text: " ---\n构建 | 完" });
  assert.deepEqual(nodesByTag(body, "TD").map(cell => cell.textContent), ["构建", "完", ""]);
  ui.emit({ ...stream, text: "成 | 正常 | 多余\n\n单独 | 一行" });
  assert.deepEqual(nodesByTag(body, "TD").map(cell => cell.textContent), ["构建", "完成", "正常"]);
  assert.equal(body.children.at(-1).textContent, "单独 | 一行");
});

test("invalid delimiters, ordinary pipes and fenced examples stay outside tables", async () => {
  const example = "| 名称 | 值 |\n| --- | --- |\n| A | 1 |";
  const texts = ["a | b\n--- | word", "a | b\n| --- |", "a | b\n---", "```md\n" + example + "\n```"];
  const items = texts.map(text => ({ role: "User", content: { text } }));
  const ui = await page(op => op === "messages" ? { items, total: items.length } : null);
  await ui.refresh();
  const records = ui.get("records");
  assert.equal(nodesByTag(records, "TABLE").length, 0);
  assert.equal(nodesByTag(records, "HR").length, 1);
  assert.equal(nodesByTag(records, "CODE")[0].textContent, example);
});

test("an unclosed fence keeps its literal text until the closing fence", async () => {
  const example = "示例\n```js\nconst x = `hello`;\n**bold**";
  const items = [{ role: "Assistant", state: "Interrupted", content: { text: example } }];
  const ui = await page(op => op === "messages" ? { items, total: items.length } : null);
  await ui.refresh();
  const interrupted = ui.get("records").children[0];
  assert.equal(interrupted.children[0].dataset.state, "已打断");
  assert.equal(interrupted.children[1].textContent, example);
  assert.equal(nodesByTag(interrupted.children[1], "CODE").length, 0);
  assert.equal(nodesByTag(interrupted.children[1], "STRONG").length, 0);
  assert.equal(nodesByTag(interrupted.children[1], "PRE").length, 0);

  const stream = { kind: "transcript", task_id: "fence", stream_id: "fence:0", user: false, final_chunk: false };
  ui.emit({ ...stream, text: "示例\n" });
  const live = ui.get("pending-replies").children[0];
  const body = live.children[1];
  assert.equal(body.textContent, "示例\n");
  ui.emit({ ...stream, text: "```js\n" });
  assert.equal(body.textContent, "示例\n```js\n");
  assert.equal(nodesByTag(body, "CODE").length, 0);
  ui.emit({ ...stream, text: "const x = `hello`;\n" });
  assert.equal(body.textContent, "示例\n```js\nconst x = `hello`;\n");
  assert.equal(nodesByTag(body, "CODE").length, 0);
  ui.emit({ ...stream, text: "**bold**" });
  assert.equal(body.textContent, example);
  assert.equal(nodesByTag(body, "CODE").length, 0);
  assert.equal(nodesByTag(body, "STRONG").length, 0);
  assert.equal(live.children[0].dataset.state, "生成中");
  ui.emit({ ...stream, text: "\n```" });
  const pre = nodesByTag(body, "PRE")[0];
  assert.equal(pre.className, "message-code");
  assert.equal(pre.children.length, 1);
  assert.equal(pre.children[0].tagName, "CODE");
  assert.equal(pre.children[0].textContent, "const x = `hello`;\n**bold**");
  assert.equal(nodesByTag(pre, "STRONG").length, 0);
  assert.equal(body.children[0].textContent, "示例");
  assert.equal(live.children[0].dataset.state, "生成中");

  ui.emit({ ...stream, snapshot: true, text: "**已接受**\n```js\nconst x = `hello`;\n**bold**" });
  assert.equal(nodesByTag(body, "STRONG").length, 1);
  assert.equal(nodesByTag(body, "STRONG")[0].textContent, "已接受");
  assert.equal(nodesByTag(body, "PRE").length, 0);
  assert.equal(nodesByTag(body, "CODE").length, 0);
  const tail = body.children.find((node) => !node.tagName);
  assert.equal(tail.textContent, "\n```js\nconst x = `hello`;\n**bold**");
  ui.emit({ ...stream, text: "\n```" });
  const closed = nodesByTag(body, "PRE")[0];
  assert.equal(closed.className, "message-code");
  assert.equal(closed.children[0].textContent, "const x = `hello`;\n**bold**");
  assert.equal(nodesByTag(closed, "STRONG").length, 0);
  assert.equal(nodesByTag(body, "STRONG").length, 1);
  assert.equal(nodesByTag(body, "STRONG")[0].textContent, "已接受");
});

test("the composer refits wrapped drafts and returns to a single row after sending", async () => {
  const ui = await page(() => null);
  const input = ui.get("input");
  input.value = "第一行\n第二行";
  input.scrollHeight = 60;
  input.oninput();
  assert.equal(input.style.height, "60px");
  input.value = "第一行";
  input.scrollHeight = 36;
  input.oninput();
  assert.equal(input.style.height, "36px");
  input.selectionStart = input.selectionEnd = input.value.length;
  input.scrollHeight = 60;
  await input.onkeydown({ ...event(), key: "Enter", shiftKey: true });
  assert.equal(input.style.height, "60px");
  await ui.get("composer").onsubmit(event());
  assert.equal(input.style.height, "auto");
});

test("Enter sends, modified Enter breaks the line, and IME confirmation does not send", async () => {
  const ui = await page(() => null);
  const input = ui.get("input");
  assert.equal(input.title, "Enter 发送，Shift、⌘ 或 Ctrl + Enter 换行");
  assert.equal(input.getAttribute("aria-keyshortcuts"), "Enter");
  assert.equal(ui.get("send").title, "Enter 发送");
  const key = (fields) => ({ prevented: false, preventDefault() { this.prevented = true; }, ...fields });
  input.value = "abCD";
  input.selectionStart = 1;
  input.selectionEnd = 3;
  input.onkeydown(key({ key: "Enter", metaKey: true }));
  assert.equal(input.value, "a\nD");
  assert.equal(input.selectionStart, 2);
  assert.equal(input.selectionEnd, 2);
  input.selectionStart = 3;
  input.selectionEnd = 3;
  input.onkeydown(key({ key: "Enter", ctrlKey: true }));
  assert.equal(input.value, "a\nD\n");
  input.value = "第一行";
  input.selectionStart = input.value.length;
  input.selectionEnd = input.value.length;
  input.onkeydown(key({ key: "Enter", shiftKey: true }));
  assert.equal(input.value, "第一行\n");
  assert.equal(ui.calls.some((call) => call.operation === "input"), false);
  const alt = key({ key: "Enter", altKey: true });
  input.onkeydown(alt);
  assert.equal(alt.prevented, false);
  input.value = "   ";
  const blank = key({ key: "Enter" });
  await input.onkeydown(blank);
  assert.equal(blank.prevented, true);
  assert.equal(input.value, "   ");
  assert.equal(ui.calls.some((call) => call.operation === "input"), false);
  input.value = "你好";
  input.oncompositionstart();
  const confirm = key({ key: "Enter", isComposing: false, keyCode: 13 });
  await input.onkeydown(confirm);
  assert.equal(confirm.prevented, false);
  assert.equal(input.value, "你好");
  await input.onkeydown(key({ key: "Enter", isComposing: true }));
  await input.onkeydown(key({ key: "Enter", keyCode: 229 }));
  assert.equal(ui.calls.some((call) => call.operation === "input"), false);
  input.oncompositionend();
  await input.onkeydown(key({ key: "Enter" }));
  assert.equal(ui.calls.some((call) => call.operation === "input"), false);
  await ui.flush();
  const send = key({ key: "Enter" });
  await input.onkeydown(send);
  assert.equal(send.prevented, true);
  assert.deepEqual(JSON.parse(JSON.stringify(ui.calls.find((call) => call.operation === "input").args)), { text: "你好" });
  assert.equal(input.value, "");
  assert.equal(ui.get("send").title, "Enter 发送");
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

test("voice presentation follows confirmed channel, preserves draft, and recovers after channel loss", async () => {
  let channel = null, rejectStart = true;
  const ui = await page((op) => {
    if (op === "health") return { voice_available: true, voice_channel_id: channel };
    if (op === "voice_start") { if (rejectStart) throw new Error("permission denied"); channel = "channel"; }
    if (op === "voice_stop") channel = null;
    return null;
  });
  const voice = ui.get("voice");
  voice.getBoundingClientRect = () => ({ left: 600, top: 300, width: 88, height: 88 });
  ui.get("input").value = "unfinished draft";
  await voice.onclick();
  assert.equal(voice.getAttribute("aria-pressed"), "false");
  assert.equal(ui.get("voice-panel").hidden, true);
  assert.equal(ui.get("voice-bloom").style.left, undefined);
  rejectStart = false;
  await voice.onclick();
  assert.equal(voice.getAttribute("aria-pressed"), "true");
  assert.equal(ui.get("voice-bloom").style.left, "644px");
  assert.equal(ui.get("voice-bloom").style.top, "344px");
  assert.equal(ui.get("voice-panel").hidden, false);
  assert.equal(ui.get("text-entry").hidden, false);
  assert.equal(ui.get("input").value, "unfinished draft");
  await voice.onclick();
  assert.equal(voice.getAttribute("aria-pressed"), "false");
  assert.equal(ui.get("input").value, "unfinished draft");
  await voice.onclick();
  channel = null;
  ui.emit({ kind: "voice_closed" });
  await ui.flush();
  assert.equal(voice.getAttribute("aria-pressed"), "false");
  assert.equal(ui.get("voice-panel").hidden, true);
  assert.equal(ui.get("input").value, "unfinished draft");
});

test("typing and sending during voice input leave capture running", async () => {
  const ui = await page((op) => op === "health" ? { voice_channel_id: "channel", voice_available: true } : null);
  assert.equal(ui.get("input").disabled, false);
  assert.equal(ui.get("send").hidden, false);
  assert.equal(ui.get("send").disabled, false);
  ui.get("input").value = "边说边写";
  await ui.get("input").onkeydown({ ...event(), key: "Enter" });
  await ui.flush();
  assert.deepEqual(ui.calls.filter(c => c.operation === "input").map(c => c.args.text), ["边说边写"]);
  assert.equal(ui.get("input").value, "");
  assert.equal(ui.get("voice").getAttribute("aria-pressed"), "true");
  assert.equal(ui.get("voice-pause").disabled, false);
  assert.ok(!ui.calls.some(c => c.operation.startsWith("voice_")));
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

test("stored replies preserve literal text and code without tool or execution diagnostics", async () => {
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
  const [intro, code, ending] = reply.children[1].children;
  assert.equal(reply.children[1].children.length, 3);
  assert.equal(intro.textContent, "示例");
  assert.equal(code.children[0].textContent, "<em>文字</em>");
  assert.equal(ending.textContent, "结束");
  assert.equal(interrupted.children[1].textContent, items[1].content.text);
  const shown = reply.children[1].children.map((node) => node.textContent).join("\n");
  assert.equal(shown.includes("lookup"), false);
  assert.equal(shown.includes("核对结果"), false);
});

test("internal rows keep page indexes and do not show tool or execution text", async () => {
  const items = [
    { id: 0, role: "User", content: { text: "0" } },
    { id: "tool", role: "Tool", content: { kind: "tool_result", tool_call_id: "hidden-call" } },
    { id: "context", role: "System", content: { kind: "execution_context", blocks: { interrupted_speech: true, detail: "trace" } } },
    { id: 1, role: "Assistant", state: "Complete", content: { text: "1" } },
  ];
  const ui = await page(op => op === "messages" ? { items, total: items.length } : null);
  await ui.refresh();
  const rows = ui.get("records").children;
  assert.equal(rows.length, 4);
  assert.equal(rows[0].children[1].textContent, "0");
  assert.equal(rows[1].className, "message message-silent");
  assert.equal(rows[1].textContent, "");
  assert.equal(rows[1].children.length, 0);
  assert.equal(rows[2].className, "message message-silent");
  assert.equal(rows[3].children[1].textContent, "1");
  const visible = [rows[0], rows[3]].map((row) => row.children[1].textContent).join("");
  assert.equal(visible.includes("hidden-call") || visible.includes("trace"), false);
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

test("the conversation is the only non-settings surface and does not query removed pages", async () => {
  const root = fileURLToPath(new URL("../ui/", import.meta.url));
  const html = await readFile(resolve(root, "index.html"), "utf8");
  const css = await readFile(resolve(root, "style.css"), "utf8");
  async function files(dir) {
    const found = [];
    for (const entry of await readdir(dir, { withFileTypes: true })) {
      const path = resolve(dir, entry.name);
      if (entry.isDirectory()) found.push(...await files(path));
      else found.push(path);
    }
    return found;
  }
  const sources = (await files(root)).filter((path) => /\.(js|css|html)$/.test(path));
  const ids = new Set([...html.matchAll(/\bid="([^"]+)"/g)].map((match) => match[1]));
  for (const path of sources) {
    if (!path.endsWith(".js")) continue;
    for (const id of readFileSync(path, "utf8").matchAll(/\.id = "([^"]+)"/g)) ids.add(id[1]);
  }
  for (const id of css.matchAll(/#([a-zA-Z][\w-]*)/g)) {
    if (/^[0-9a-fA-F]{3,8}$/.test(id[1])) continue;
    assert.ok(ids.has(id[1]), `#${id[1]} is not defined in HTML or scripts`);
  }
  for (const token of ["more-menu", "data-resource", "tasks-view", "task-detail", "reply-model", "id=\"steering\"", "tool-calls", "menu-toggle", "id=\"tabs\""]) {
    assert.equal(html.includes(token), false, token);
    assert.equal(css.includes(token), false, token);
  }
  assert.equal(sources.some((path) => path.endsWith("/application/tasks.js")), false);
  const source = sources.map((path) => readFileSync(path, "utf8")).join("\n");
  for (const token of ["agent_history", "task_cancel", "task_steering", "task_forget", "\"runs\"", "\"tool-calls\"", "\"tasks\"", "refreshReplyModel", "reply-model"]) {
    assert.equal(source.includes(token), false, token);
  }
  const ui = await page((op) => op === "configuration" || op === "configuration_active" ? { workspace: "/workspace", speech: null } : null);
  const removed = new Set(["tasks", "task", "runs", "tool-calls", "agent_history", "task_cancel", "task_steering", "task_forget", "configuration_active"]);
  assert.equal(ui.calls.some((call) => removed.has(call.operation)), false);
  ui.emit({ kind: "task_state", task_id: "t", state: "Running" });
  ui.emit({ kind: "journal_changed" });
  ui.emit({ kind: "task_state", task_id: "t", state: "Completed" });
  await ui.flush();
  assert.equal(ui.calls.some((call) => removed.has(call.operation)), false);
  assert.ok(ui.calls.some((call) => call.operation === "messages"));
  assert.ok(ui.calls.some((call) => call.operation === "pending_questions"));
  await ui.get("settings").onclick();
  assert.equal(ui.get("configuration").hidden, false);
  assert.equal(ui.get("conversation").hidden, true);
  assert.equal(ui.get("workspace").dataset.view, "settings");
  ui.get("config-close").onclick();
  assert.equal(ui.get("conversation").hidden, false);
  assert.equal(ui.get("configuration").hidden, true);
  assert.equal(ui.get("workspace").dataset.view, "conversation");
  await ui.get("config-active").onclick();
  assert.ok(ui.calls.some((call) => call.operation === "configuration_active"));
});

test("attention entry stays visible when empty, renders safe popover rows, and collapses on Escape", async () => {
  const html = await readFile(new URL("../ui/index.html", import.meta.url), "utf8");
  assert.match(html, /<h2 id="attention-heading">Furica 可能关注的事<\/h2>/);
  const emptyUi = await page((op) => op === "attention_items" ? [] : null);
  assert.equal(emptyUi.get("taskbar").hidden, false);
  assert.equal(emptyUi.get("attention-entry").hidden, false);
  assert.equal(emptyUi.get("attention-entry").dataset.open, "false");
  assert.equal(emptyUi.get("attention-trigger").getAttribute("aria-expanded"), "false");
  assert.equal(emptyUi.get("attention-list").children.length, 1);
  assert.equal(emptyUi.get("attention-list").children[0].textContent, "暂无关注事项");
  emptyUi.get("attention-entry").onpointerenter({ pointerType: "mouse" });
  assert.equal(emptyUi.get("attention-entry").dataset.open, "true");
  assert.equal(emptyUi.get("attention-trigger").getAttribute("aria-expanded"), "true");

  const items = [
    { id: "att-1", title: "<b>确定发布范围</b>", progress: "<script>alert(1)</script> 等待确认 Windows 版" },
    { id: "att-2", title: "确认 macOS 安装包能否发布", progress: "" },
  ];
  const ui = await page((op) => op === "attention_items" ? items : null, undefined, undefined, (elements, doc) => {
    doc.activeElement = elements.get("attention-trigger");
    elements.get("attention-trigger").parentNode = elements.get("attention-entry");
  });
  assert.equal(ui.get("attention-entry").dataset.open, "false");
  assert.equal(ui.get("attention-trigger").getAttribute("aria-expanded"), "false");

  ui.get("attention-entry").onpointerenter({ pointerType: "mouse" });
  assert.equal(ui.get("attention-entry").dataset.open, "true");
  assert.equal(ui.get("attention-trigger").getAttribute("aria-expanded"), "true");

  const rows = ui.get("attention-list").children;
  assert.equal(rows.length, 2);
  assert.equal(rows[0].children[0].children[0].textContent, "<b>确定发布范围</b>");
  assert.equal(rows[0].children[0].children[1].textContent, "<script>alert(1)</script> 等待确认 Windows 版");
  assert.equal(nodesByTag(ui.get("attention-list"), "SCRIPT").length, 0);
  assert.equal(nodesByTag(ui.get("attention-list"), "B").length, 0);
  assert.equal(rows[0].children[1].type, "button");
  assert.equal(rows[0].children[1].textContent, "忽略");
  assert.equal(rows[0].children[1].getAttribute("aria-label"), "忽略：<b>确定发布范围</b>");
  assert.equal(rows[1].children[0].children.length, 1);
  assert.equal(rows[1].children[0].children[0].textContent, "确认 macOS 安装包能否发布");

  let focusedTrigger = false;
  ui.get("attention-trigger").focus = () => {
    focusedTrigger = true;
    ui.get("attention-entry").onfocusin();
  };
  let prevented = false;
  ui.get("taskbar").onkeydown({ key: "Escape", preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(focusedTrigger, true);
  assert.equal(ui.get("attention-entry").dataset.open, "false");
  assert.equal(ui.get("attention-trigger").getAttribute("aria-expanded"), "false");
});

test("attention list updates on events, refresh and returning from settings, ignoring stale responses", async () => {
  let current = [];
  const pendingReads = [];
  let holdReads = false;
  const ui = await page((op) => {
    if (op === "configuration") return { workspace: "/workspace", speech: null };
    if (op === "attention_items") {
      if (holdReads) {
        return new Promise((resolve, reject) => pendingReads.push({ resolve, reject }));
      }
      return current.slice();
    }
    return null;
  });
  assert.equal(ui.get("attention-entry").hidden, false);
  assert.equal(ui.get("attention-list").children[0].textContent, "暂无关注事项");

  // attention_changed refreshes only attention without scheduling a full history refresh.
  current = [{ id: "att-1", title: "核对日志", progress: "等待采样" }];
  ui.emit({ kind: "attention_changed" });
  assert.equal(ui.timers.length, 0);
  await ui.flush();
  assert.equal(ui.get("attention-list").children.length, 1);
  assert.equal(ui.get("attention-list").children[0].children[0].children[0].textContent, "核对日志");

  // Manual refresh picks up updated items.
  current = [
    { id: "att-1", title: "核对日志", progress: "已完成一半" },
    { id: "att-2", title: "确认签名证书", progress: "等待检查" },
  ];
  await ui.refresh();
  assert.equal(ui.get("attention-list").children.length, 2);

  // Out-of-order concurrent responses: newer result wins; late older response and late failure are ignored.
  holdReads = true;
  ui.emit({ kind: "attention_changed" });
  ui.emit({ kind: "resync" });
  ui.emit({ kind: "attention_changed" });
  assert.equal(pendingReads.length, 3);
  const [first, second, third] = pendingReads.splice(0);
  third.resolve([{ id: "att-3", title: "最新事项", progress: "进行中" }]);
  await ui.flush();
  assert.equal(ui.get("attention-list").children.length, 1);
  assert.equal(ui.get("attention-list").children[0].children[0].children[0].textContent, "最新事项");
  first.resolve([{ id: "stale", title: "过期事项", progress: "不应覆盖" }]);
  second.reject(new Error("stale failure"));
  await ui.flush();
  assert.equal(ui.get("attention-list").children.length, 1);
  assert.equal(ui.get("attention-list").children[0].children[0].children[0].textContent, "最新事项");
  assert.equal(ui.get("error").hidden, true);
  assert.equal(ui.get("attention-feedback").hidden, true);

  // Returning from settings refreshes attention items while preserving draft.
  holdReads = false;
  ui.get("input").value = "保留草稿";
  ui.get("attention-entry").onpointerenter({ pointerType: "mouse" });
  assert.equal(ui.get("attention-entry").dataset.open, "true");
  await ui.get("settings").onclick();
  assert.equal(ui.get("conversation").hidden, true);
  assert.equal(ui.get("attention-entry").dataset.open, "false");
  current = [{ id: "att-4", title: "设置后更新", progress: "待确认" }];
  ui.get("config-close").onclick();
  await ui.flush();
  assert.equal(ui.get("conversation").hidden, false);
  assert.equal(ui.get("attention-list").children[0].children[0].children[0].textContent, "设置后更新");
  assert.equal(ui.get("input").value, "保留草稿");
});

test("ignoring an attention item prevents re-entry, retries after failure, and never submits chat or voice", async () => {
  let items = [
    { id: "att-1", title: "确定发布范围", progress: "等你确认是否包含 Windows 版" },
    { id: "att-2", title: "确认 macOS 安装包能否发布", progress: "等待签名检查" },
  ];
  let ignoreAttempt = 0;
  let settleIgnore;
  let holdRead = false;
  let resolveStaleRead;
  const ui = await page((op, args) => {
    if (op === "health") return { voice_available: true, voice_channel_id: "voice-1" };
    if (op === "attention_items") {
      if (holdRead) return new Promise((resolve) => { resolveStaleRead = resolve; });
      return items.slice();
    }
    if (op === "ignore_attention") {
      ignoreAttempt += 1;
      return new Promise((resolve, reject) => { settleIgnore = { resolve, reject, args }; });
    }
    return null;
  });
  ui.get("input").value = "正在输入的消息";
  ui.get("attention-entry").onpointerenter({ pointerType: "mouse" });
  assert.equal(ui.get("attention-entry").dataset.open, "true");

  const ignoreButton = (index) => ui.get("attention-list").children[index].children[1];

  // First click starts ignore; row remains until confirmed and duplicate clicks are ignored.
  const firstAttempt = ignoreButton(0).onclick();
  assert.equal(ignoreAttempt, 1);
  assert.equal(ui.get("attention-list").children.length, 2);
  assert.equal(ignoreButton(0).disabled, true);
  assert.equal(ignoreButton(0).getAttribute("aria-busy"), "true");
  assert.equal(ignoreButton(0).textContent, "忽略中…");
  await ignoreButton(0).onclick();
  assert.equal(ignoreAttempt, 1);

  // An in-flight refresh keeps the pending item disabled and still prevents re-entry.
  ui.emit({ kind: "attention_changed" });
  await ui.flush();
  assert.equal(ignoreButton(0).disabled, true);
  await ignoreButton(0).onclick();
  assert.equal(ignoreAttempt, 1);

  // Failure retains the row, reports inline in the list (not global #error), and allows retry.
  settleIgnore.reject(new Error("storage_unavailable: disk busy"));
  await firstAttempt;
  assert.equal(ui.get("attention-list").children.length, 2);
  assert.equal(ignoreButton(0).disabled, false);
  assert.equal(ignoreButton(0).getAttribute("aria-busy"), "false");
  assert.equal(ignoreButton(0).textContent, "忽略");
  assert.equal(ui.get("attention-feedback").hidden, false);
  assert.match(ui.get("attention-feedback").textContent, /确定发布范围/);
  assert.match(ui.get("attention-feedback").textContent, /disk busy/);
  assert.equal(ui.get("error").hidden, true);

  // Start a slow attention_items read before retrying ignore to ensure stale read cannot resurrect it.
  holdRead = true;
  ui.emit({ kind: "attention_changed" });
  const retry = ignoreButton(0).onclick();
  assert.equal(ignoreAttempt, 2);
  assert.deepEqual(JSON.parse(JSON.stringify(settleIgnore.args)), { id: "att-1" });
  items = items.slice(1);
  settleIgnore.resolve(null);
  await retry;
  assert.equal(ui.get("attention-list").children.length, 1);
  assert.equal(ui.get("attention-feedback").hidden, true);
  assert.match(ui.get("attention-announcement").textContent, /确定发布范围/);

  // Late resolution of the pre-ignore read must not bring att-1 back.
  resolveStaleRead([
    { id: "att-1", title: "确定发布范围", progress: "旧快照" },
    { id: "att-2", title: "确认 macOS 安装包能否发布", progress: "等待签名检查" },
  ]);
  await ui.flush();
  assert.equal(ui.get("attention-list").children.length, 1);
  assert.equal(ui.get("attention-list").children[0].dataset.id, "att-2");

  // Ignoring the last remaining item keeps the icon visible and renders the empty state.
  holdRead = false;
  const lastIgnore = ignoreButton(0).onclick();
  items = [];
  settleIgnore.resolve(null);
  await lastIgnore;
  assert.equal(ui.get("attention-entry").hidden, false);
  assert.equal(ui.get("attention-list").children.length, 1);
  assert.equal(ui.get("attention-list").children[0].textContent, "暂无关注事项");

  // No chat submission, voice changes, or draft loss occurred.
  assert.equal(ui.get("input").value, "正在输入的消息");
  assert.equal(ui.get("voice").getAttribute("aria-pressed"), "true");
  assert.equal(ui.calls.some((call) => ["input", "interrupt", "voice_start", "voice_stop", "voice_pause", "voice_resume"].includes(call.operation)), false);
});

test("attention ignore handles HTMLCollection children and restores focus without stealing user focus", async () => {
  // Simulate real DOM HTMLCollection (indexed + length, no Array.prototype.at) and focus loss on detach/disable.
  function htmlCollection(list) {
    return new Proxy(list, {
      get(target, prop) {
        if (prop === "length") return target.length;
        if (prop === Symbol.iterator) return () => target[Symbol.iterator]();
        if (typeof prop === "string" && /^\d+$/.test(prop)) return target[Number(prop)];
        return undefined;
      },
    });
  }
  function attachRealDomSemantics(elements, doc) {
    doc.activeElement = doc.body;
    const isConnected = (node) => {
      for (let cur = node; cur; cur = cur.parentNode) if (cur === doc.body) return true;
      return false;
    };
    const enhance = (el) => {
      const backing = Array.isArray(el.children) ? el.children : [];
      const collection = htmlCollection(backing);
      Object.defineProperty(el, "children", { configurable: true, get: () => collection });
      el.insertBefore = function (node, before) {
        node.remove?.();
        node.parentNode = this;
        backing.splice(before ? backing.indexOf(before) : backing.length, 0, node);
      };
      el.remove = function () {
        if (this.parentNode) {
          const idx = Array.prototype.indexOf.call(this.parentNode.children, this);
          if (idx >= 0) backingRemove(this.parentNode, idx);
        }
        this.parentNode = null;
        if (doc.activeElement && !isConnected(doc.activeElement)) doc.activeElement = doc.body;
      };
      el._backing = backing;
      el.replaceChildren = function (...nodes) {
        for (const child of backing.splice(0)) child.parentNode = null;
        this.textContent = "";
        this.append(...nodes);
        if (doc.activeElement && !isConnected(doc.activeElement)) doc.activeElement = doc.body;
      };
      let disabled = el.disabled;
      Object.defineProperty(el, "disabled", {
        configurable: true,
        get: () => disabled,
        set(value) {
          disabled = Boolean(value);
          if (disabled && doc.activeElement === el) doc.activeElement = doc.body;
        },
      });
      el.focus = function () {
        if (!this.disabled && !this.hidden) doc.activeElement = this;
      };
      return el;
    };
    const backingRemove = (parent, idx) => parent._backing?.splice(idx, 1);
    for (const el of elements.values()) {
      enhance(el);
      el.parentNode = doc.body;
    }
    elements.get("attention-entry").parentNode = elements.get("taskbar");
    elements.get("attention-trigger").parentNode = elements.get("attention-entry");
    elements.get("attention-panel").parentNode = elements.get("attention-entry");
    elements.get("attention-list").parentNode = elements.get("attention-panel");
    const origCreate = doc.createElement;
    doc.createElement = (tag) => enhance(origCreate(tag));
  }

  let items = [
    { id: "a", title: "事项 A", progress: "进展 A" },
    { id: "b", title: "事项 B", progress: "进展 B" },
  ];
  let pendingIgnore;
  const ui = await page((op, args) => {
    if (op === "attention_items") return items.slice();
    if (op === "ignore_attention") {
      return new Promise((resolve, reject) => { pendingIgnore = { resolve, reject, args }; });
    }
    return null;
  }, undefined, undefined, attachRealDomSemantics);

  ui.get("attention-entry").onfocusin();
  const rowButton = (index) => {
    const row = ui.get("attention-list").children[index];
    return row.children[row.children.length - 1];
  };
  assert.equal(ui.get("attention-list").children.at, undefined, "fixture must enforce HTMLCollection without .at()");

  // 1. Focused failure retains row and restores focus to retry button without throwing on HTMLCollection.
  rowButton(0).focus();
  assert.equal(ui.document.activeElement, rowButton(0));
  const failedAttempt = rowButton(0).onclick();
  // Simulated browser focusout with relatedTarget=null when disabled must not close while ignore is busy.
  ui.get("attention-entry").onfocusout({ relatedTarget: null });
  assert.equal(ui.get("attention-entry").dataset.open, "true");
  assert.equal(ui.document.activeElement, ui.document.body);
  pendingIgnore.reject(new Error("storage_unavailable: busy"));
  await failedAttempt;
  assert.equal(ui.get("attention-list").children.length, 2);
  assert.match(ui.get("attention-feedback").textContent, /busy/);
  assert.equal(ui.document.activeElement, rowButton(0));

  // 2. Focused success removes item A without misreporting error and moves focus to adjacent item B button.
  const retry = rowButton(0).onclick();
  items = items.slice(1);
  pendingIgnore.resolve(null);
  await retry;
  assert.equal(ui.get("attention-feedback").hidden, true);
  assert.equal(ui.get("attention-list").children.length, 1);
  assert.equal(ui.get("attention-list").children[0].dataset.id, "b");
  assert.equal(ui.document.activeElement, rowButton(0));

  // 3. Focused last item shows empty state and moves focus to #attention-trigger.
  const finishLast = rowButton(0).onclick();
  items = [];
  pendingIgnore.resolve(null);
  await finishLast;
  assert.equal(ui.get("attention-entry").hidden, false);
  assert.equal(ui.get("attention-list").children[0].textContent, "暂无关注事项");
  assert.equal(ui.document.activeElement, ui.get("attention-trigger"));

  // 4. Moving focus elsewhere while ignore is in flight must NOT be stolen on success or failure.
  items = [
    { id: "c", title: "事项 C", progress: "进展 C" },
    { id: "d", title: "事项 D", progress: "进展 D" },
  ];
  ui.emit({ kind: "attention_changed" });
  await ui.flush();
  ui.get("attention-entry").onfocusin();

  rowButton(0).focus();
  const ignoreC = rowButton(0).onclick();
  ui.get("refresh").focus();
  assert.equal(ui.document.activeElement, ui.get("refresh"));
  items = items.slice(1);
  pendingIgnore.resolve(null);
  await ignoreC;
  assert.equal(ui.get("attention-list").children.length, 1);
  assert.equal(ui.document.activeElement, ui.get("refresh"));

  rowButton(0).focus();
  const failD = rowButton(0).onclick();
  ui.get("input").focus();
  assert.equal(ui.document.activeElement, ui.get("input"));
  pendingIgnore.reject(new Error("temporary"));
  await failD;
  assert.equal(ui.get("attention-list").children.length, 1);
  assert.equal(ui.document.activeElement, ui.get("input"));
});

test("background tasks icon toggles spinner, syncs on events and settings return, and ignores stale reads", async () => {
  let tasks = [];
  const pendingReads = [];
  let holdReads = false;
  let failRead = false;
  const ui = await page((op) => {
    if (op === "configuration") return { workspace: "/workspace", speech: null };
    if (op === "background_tasks") {
      if (holdReads) return new Promise((resolve, reject) => pendingReads.push({ resolve, reject }));
      if (failRead) throw new Error("backend busy");
      return tasks.slice();
    }
    return null;
  });

  // Idle state: static list icon visible, blue spinner hidden, empty state text in popover.
  const html = await readFile(new URL("../ui/index.html", import.meta.url), "utf8");
  assert.match(html, /<h2 id="tasks-heading">后台任务<\/h2>/);
  assert.equal(ui.get("tasks-idle").hidden, false);
  assert.equal(ui.get("tasks-spinner").hidden, true);
  assert.equal(ui.get("tasks-trigger").dataset.running, "false");
  assert.equal(ui.get("tasks-list").children.length, 1);
  assert.equal(ui.get("tasks-list").children[0].textContent, "暂无运行中的任务");

  // Running tasks: blue spinner replaces static list, safe text titles rendered (including identical titles).
  tasks = [
    { title: "<b>整理今天的会议纪要</b>" },
    { title: "检查语音输入的测试日志" },
    { title: "检查语音输入的测试日志" },
    { title: "   " },
  ];
  ui.emit({ kind: "background_tasks_changed" });
  assert.equal(ui.timers.length, 0);
  await ui.flush();
  assert.equal(ui.get("tasks-spinner").hidden, false);
  assert.equal(ui.get("tasks-idle").hidden, true);
  assert.equal(ui.get("tasks-trigger").dataset.running, "true");
  assert.deepEqual(ui.get("tasks-list").children.map((node) => node.textContent), [
    "<b>整理今天的会议纪要</b>",
    "检查语音输入的测试日志",
    "检查语音输入的测试日志",
  ]);
  assert.equal(nodesByTag(ui.get("tasks-list"), "B").length, 0);
  assert.equal(nodesByTag(ui.get("tasks-list"), "BUTTON").length, 0);

  // Out-of-order concurrent reads: latest wins, stale success and stale error are ignored.
  holdReads = true;
  ui.emit({ kind: "background_tasks_changed" });
  ui.emit({ kind: "resync" });
  ui.emit({ kind: "background_tasks_changed" });
  assert.equal(pendingReads.length, 3);
  const [first, second, third] = pendingReads.splice(0);
  third.resolve([{ title: "最新后台任务" }]);
  await ui.flush();
  assert.deepEqual(ui.get("tasks-list").children.map((node) => node.textContent), ["最新后台任务"]);
  first.resolve([{ title: "过期任务" }]);
  second.reject(new Error("stale failure"));
  await ui.flush();
  assert.deepEqual(ui.get("tasks-list").children.map((node) => node.textContent), ["最新后台任务"]);
  assert.equal(ui.get("error").hidden, true);
  assert.equal(ui.get("tasks-feedback").hidden, true);

  // Error while popover is open shows inline feedback rather than global error banner, and clears on close.
  holdReads = false;
  failRead = true;
  ui.get("tasks-entry").onpointerenter({ pointerType: "mouse" });
  ui.emit({ kind: "background_tasks_changed" });
  await ui.flush();
  assert.equal(ui.get("tasks-feedback").hidden, false);
  assert.match(ui.get("tasks-feedback").textContent, /backend busy/);
  assert.equal(ui.get("error").hidden, true);
  ui.get("tasks-entry").onpointerleave({ pointerType: "mouse" });
  assert.equal(ui.get("tasks-feedback").hidden, true);

  // Returning from settings refreshes background tasks and restores idle icon when empty.
  failRead = false;
  tasks = [];
  await ui.get("settings").onclick();
  ui.get("config-close").onclick();
  await ui.flush();
  assert.equal(ui.get("tasks-spinner").hidden, true);
  assert.equal(ui.get("tasks-idle").hidden, false);
  assert.equal(ui.get("tasks-list").children[0].textContent, "暂无运行中的任务");
});

test("taskbar popovers are mutually exclusive across hover, focus, touch, Escape and outside pointerdown", async () => {
  const docListeners = new Map();
  const ui = await page(() => [], undefined, undefined, (elements, doc) => {
    doc.addEventListener = (type, fn) => {
      const list = docListeners.get(type) ?? [];
      list.push(fn);
      docListeners.set(type, list);
    };
    elements.get("attention-entry").parentNode = elements.get("taskbar");
    elements.get("tasks-entry").parentNode = elements.get("taskbar");
    elements.get("attention-trigger").parentNode = elements.get("attention-entry");
    elements.get("tasks-trigger").parentNode = elements.get("tasks-entry");
  });

  // Hover switches mutually exclusively and collapses on leave.
  ui.get("attention-entry").onpointerenter({ pointerType: "mouse" });
  assert.equal(ui.get("attention-entry").dataset.open, "true");
  assert.equal(ui.get("tasks-entry").dataset.open, "false");
  ui.get("tasks-entry").onpointerenter({ pointerType: "mouse" });
  assert.equal(ui.get("attention-entry").dataset.open, "false");
  assert.equal(ui.get("tasks-entry").dataset.open, "true");
  ui.get("tasks-entry").onpointerleave({ pointerType: "mouse" });
  assert.equal(ui.get("tasks-entry").dataset.open, "false");

  // Touch tap toggles open/closed even when browser fires focusin between pointerdown and click.
  ui.get("tasks-entry").onpointerenter({ pointerType: "touch" });
  assert.equal(ui.get("tasks-entry").dataset.open, "false");
  const touchTap = (entryId, triggerId) => {
    ui.get(triggerId).onpointerdown({ pointerType: "touch" });
    ui.get(entryId).onfocusin();
    ui.get(triggerId).onclick({ detail: 1 });
    return ui.get(triggerId).getAttribute("aria-expanded");
  };
  assert.deepEqual([
    touchTap("attention-entry", "attention-trigger"),
    touchTap("attention-entry", "attention-trigger"),
    touchTap("tasks-entry", "tasks-trigger"),
    touchTap("tasks-entry", "tasks-trigger"),
  ], ["true", "false", "true", "false"]);
  assert.equal(touchTap("attention-entry", "attention-trigger"), "true");
  assert.equal(touchTap("tasks-entry", "tasks-trigger"), "true");
  assert.equal(ui.get("attention-trigger").getAttribute("aria-expanded"), "false");

  // Tapping outside closes the open entry.
  for (const fn of docListeners.get("pointerdown") ?? []) fn({ target: ui.get("input") });
  assert.equal(ui.get("tasks-entry").dataset.open, "false");
  assert.equal(ui.get("attention-entry").dataset.open, "false");

  // Keyboard focus opens and Escape closes globally even when focus is outside.
  ui.get("tasks-entry").onfocusin();
  assert.equal(ui.get("tasks-entry").dataset.open, "true");
  for (const fn of docListeners.get("keydown") ?? []) fn({ key: "Escape", preventDefault() {} });
  assert.equal(ui.get("tasks-entry").dataset.open, "false");
});

test("slow ignore_attention after leaving or switching to tasks never reopens attention or steals focus, and keeps errors visible", async () => {
  let items = [
    { id: "a1", title: "慢速事项一", progress: "处理中" },
    { id: "a2", title: "慢速事项二", progress: "处理中" },
  ];
  let settleIgnore;
  const ui = await page((op, args) => {
    if (op === "attention_items") return items.slice();
    if (op === "ignore_attention") {
      return new Promise((resolve, reject) => { settleIgnore = { resolve, reject, args }; });
    }
    return [];
  }, undefined, undefined, (elements, doc) => {
    doc.activeElement = doc.body;
    elements.get("attention-entry").parentNode = elements.get("taskbar");
    elements.get("tasks-entry").parentNode = elements.get("taskbar");
    elements.get("attention-trigger").parentNode = elements.get("attention-entry");
    elements.get("tasks-trigger").parentNode = elements.get("tasks-entry");
    elements.get("attention-panel").parentNode = elements.get("attention-entry");
    elements.get("attention-list").parentNode = elements.get("attention-panel");
    for (const el of elements.values()) {
      el.focus = function () {
        doc.activeElement = this;
        if (this === elements.get("attention-trigger")) elements.get("attention-entry").onfocusin();
      };
      el.blur = function () {
        if (doc.activeElement === this) doc.activeElement = doc.body;
      };
    }
    const list = elements.get("attention-list");
    const isConnected = (node) => {
      for (let cur = node; cur; cur = cur.parentNode) if (cur === elements.get("taskbar")) return true;
      return false;
    };
    list.replaceChildren = function (...nodes) {
      for (const old of this.children) old.parentNode = null;
      this.children = [];
      this.textContent = "";
      this.append(...nodes);
      if (doc.activeElement && doc.activeElement !== doc.body && !isConnected(doc.activeElement)) {
        doc.activeElement = doc.body;
      }
    };
    const origCreate = doc.createElement;
    doc.createElement = (tag) => {
      const el = origCreate(tag);
      el.focus = function () { doc.activeElement = this; };
      el.blur = function () { if (doc.activeElement === this) doc.activeElement = doc.body; };
      return el;
    };
  });

  const ignoreButton = (index) => ui.get("attention-list").children[index].children[1];

  // 1. Slow ignore succeeds after pointer leaves attention: stays closed and does not focus trigger.
  ui.get("attention-entry").onpointerenter({ pointerType: "mouse" });
  ignoreButton(0).focus();
  const slowSuccessLeave = ignoreButton(0).onclick();
  ui.get("attention-entry").onpointerleave({ pointerType: "mouse" });
  assert.equal(ui.get("attention-entry").dataset.open, "false");
  assert.equal(ui.document.activeElement, ui.document.body);
  items = items.slice(1);
  settleIgnore.resolve(null);
  await slowSuccessLeave;
  assert.equal(ui.get("attention-entry").dataset.open, "false");
  assert.equal(ui.document.activeElement, ui.document.body);

  // 2. Slow ignore fails after switching to tasks popover: keeps tasks open, does not steal focus, error stays visible.
  ui.get("attention-entry").onpointerenter({ pointerType: "mouse" });
  ignoreButton(0).focus();
  const slowFailSwitch = ignoreButton(0).onclick();
  ui.get("tasks-entry").onpointerenter({ pointerType: "mouse" });
  assert.equal(ui.get("attention-entry").dataset.open, "false");
  assert.equal(ui.get("tasks-entry").dataset.open, "true");
  settleIgnore.reject(new Error("storage_unavailable: locked"));
  await slowFailSwitch;
  assert.equal(ui.get("attention-entry").dataset.open, "false");
  assert.equal(ui.get("tasks-entry").dataset.open, "true");
  assert.equal(ui.document.activeElement, ui.document.body);
  assert.equal(ui.get("error").hidden, false);
  assert.match(ui.get("error").textContent, /慢速事项二/);
  assert.match(ui.get("error").textContent, /locked/);
  assert.equal(ui.get("attention-feedback").hidden, false);
  assert.match(ui.get("attention-feedback").textContent, /locked/);

  // 3. Slow ignore of last item succeeds after switching to tasks popover: stays on tasks, never reopens attention.
  ui.get("error").hidden = true;
  ui.get("attention-entry").onpointerenter({ pointerType: "mouse" });
  ignoreButton(0).focus();
  const slowLastSwitch = ignoreButton(0).onclick();
  ui.get("tasks-entry").onpointerenter({ pointerType: "mouse" });
  items = [];
  settleIgnore.resolve(null);
  await slowLastSwitch;
  assert.equal(ui.get("attention-entry").dataset.open, "false");
  assert.equal(ui.get("tasks-entry").dataset.open, "true");
  assert.equal(ui.document.activeElement, ui.document.body);
  assert.equal(ui.get("attention-list").children[0].textContent, "暂无关注事项");
});

test("narrow viewport taskbar clearance sits outside #record-scroll and preserves empty conversation layout", async () => {
  const css = await readFile(new URL("../ui/style.css", import.meta.url), "utf8");
  assert.match(css, /@media \(max-width: 820px\) \{\s*#history-view \{ padding-top: 84px; \}\s*\}/);
  assert.match(css, /#history-view \{ padding-top: 80px; \}/);
  assert.match(css, /#conversation:has\(#records > \.empty-conversation\):not\(:has\(#pending-replies:not\(:empty\)\)\) #history-view \{[^}]*padding-top:\s*0/);
  assert.doesNotMatch(css, /@media \(max-width: (?:820|740)px\)[^}]*#record-scroll \{ padding-top:/);
});
