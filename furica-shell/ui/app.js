import { call, listen } from "./infrastructure/orchestrator.js";
import { $ } from "./infrastructure/dom.js";
import { resetRecords, requestOlderRecords, updateLatestControl, refreshRecords } from "./application/history.js";
import { appendReply, finishReply, clearReplies } from "./application/live-replies.js";
import { refreshQuestions } from "./application/questions.js";
import { initTasks, refreshTasks, taskControls, requestMoreTasks } from "./application/tasks.js";
import { initConfiguration, refreshReplyModel, replyModelControls } from "./application/configuration.js";

let resource = "messages", health = {}, busy = false, sending = false;
let refreshTimer, refreshPromise, refreshAgain = false;
let pauseHeld = false, paused = false, pausePointer = null;
let pauseRequest = Promise.resolve();
let pauseRevision = 0;

let outputGeneration = 0;
const fail = (error) => { $("error").textContent = error?.message ?? String(error); $("error").hidden = false; };
const clearError = () => { $("error").hidden = true; };
const pages = {
  messages: ["对话", "正在读取对话…", "无法读取对话。"],
  tasks: ["执行任务", "正在读取任务…", "无法读取任务。"],
  runs: ["Agent 调用", "正在读取 Agent 调用…", "无法读取 Agent 调用。"],
  "tool-calls": ["工具调用", "正在读取工具调用…", "无法读取工具调用。"],
};
const sendShortcut = /Mac|iPhone|iPad/.test(window.navigator?.platform ?? "") ? "⌘ + Enter 发送" : "Ctrl + Enter 发送";

function workspaceFeedback(text) {
  const feedback = $("workspace-feedback");
  if (feedback.textContent !== text) feedback.textContent = text;
}

function controls() {
  const voice = Boolean(health.voice_channel_id);
  if (!voice) { pauseHeld = false; paused = false; pausePointer = null; }
  $("send").disabled = busy || sending || voice || !health.ready || !health.text_available;
  $("send-label").textContent = sending ? "发送中…" : "发送";
  $("send").hidden = voice;
  $("input").disabled = busy || !health.ready;
  // Interrupt is a Orchestrator-wide use case and remains available while input is
  // being routed. Orchestrator decides which reply/speech tasks can be interrupted.
  $("interrupt").disabled = busy || !health.ready;
  document.body.dataset.voice = String(voice);
  $("text-entry").hidden = voice;
  $("voice-panel").hidden = !voice;
  $("voice-edge").hidden = !voice;
  $("voice").setAttribute("aria-label", voice ? "切回键盘输入" : "切换为语音输入");
  $("voice").setAttribute("aria-pressed", String(voice));
  $("voice").title = voice ? "关闭语音并切回键盘" : health.voice_available ? "切换为语音输入" : "请先在设置中启用文本模型与语音识别";
  $("voice").disabled = busy || (!voice && (!health.ready || !health.voice_available));
  $("voice-heading").textContent = paused ? "收音已暂停" : "正在聆听";
  $("voice-status").textContent = voice ? paused ? "松开后继续收音" : "停顿后自动识别" : "";
  $("voice-pause").disabled = !voice || (busy && !pauseHeld);
  $("voice-pause").setAttribute("aria-pressed", String(paused));
  $("voice-panel").dataset.paused = String(paused);
  $("composer-hint").textContent = voice || !health.ready ? "" : health.text_available ? sendShortcut : "请在设置中选择默认文本模型";
  replyModelControls(busy, health.ready);
  taskControls(busy, health.ready);
  for (const id of ["config-save", "config-reload", "config-active"]) $(id).disabled = busy;
}

async function action(fn) {
  if (busy) return;
  busy = true; clearError(); controls();
  try { await fn(); } catch (error) { fail(error); }
  finally { busy = false; try { await refresh(); } catch (error) { fail(error); } controls(); }
}

function showResource(value) {
  resource = value; resetRecords();
  $("conversation").dataset.resource = value;
  $("history-view").hidden = value === "tasks";
  $("tasks-view").hidden = value !== "tasks";
  for (const button of $("tabs").children) {
    const selected = button.dataset.resource === value;
    button.setAttribute("aria-current", selected ? "page" : "false");
  }
  $("title").textContent = pages[value][0];
  workspaceFeedback(pages[value][1]);
  if ($("menu-toggle").getAttribute("aria-expanded") === "true") $("menu-toggle").focus();
  setMenuOpen(false);
}

function showSettings(open) {
  $("configuration").hidden = !open;
  $("conversation").hidden = open;
  $("workspace").dataset.view = open ? "settings" : "conversation";
  $("settings").setAttribute("aria-pressed", String(open));
}

async function refreshWorkspace() {
  if ($("conversation").hidden) return;
  const current = resource;
  try {
    if (current === "tasks") await refreshTasks();
    else await refreshRecords(current);
    if (resource === current) workspaceFeedback("");
  } catch {
    if (resource === current) workspaceFeedback(`${pages[current][2]}点击右上角刷新重试。`);
  }
}

async function refresh() {
  if (refreshPromise) { refreshAgain = true; return refreshPromise; }
  refreshPromise = (async () => {
    do {
      refreshAgain = false;
      const revision = pauseRevision;
      health = await call("health");
      outputGeneration = Math.max(outputGeneration, health.playback_generation || 0);
      if (revision === pauseRevision) paused = Boolean(health.voice_input_paused);
      const status = health.updating ? "正在应用设置…" : health.storage === "failed" ? "记录存储异常" : health.ready ? "已就绪" : "服务未就绪";
      if ($("health").textContent !== status) $("health").textContent = status;
      $("health").dataset.ready = String(Boolean(health.ready && !health.updating));
      controls();
      await Promise.all([refreshReplyModel().catch(fail), refreshWorkspace()]);
      controls();
    } while (refreshAgain);
  })();
  try { await refreshPromise; } finally { refreshPromise = null; }
}
function scheduleRefresh() {
  if (refreshTimer) return;
  refreshTimer = setTimeout(() => { refreshTimer = null; refresh().catch(fail); }, 120);
}

$("composer").onsubmit = async (event) => {
  event.preventDefault();
  if ($("send").disabled || !$("input").value.trim()) return;
  const text = $("input").value;
  sending = true; clearError(); controls();
  try {
    await call("input", { text });
    if ($("input").value === text) $("input").value = "";
  } catch (error) { fail(error); }
  finally { sending = false; scheduleRefresh(); controls(); }
};
$("input").onkeydown = (event) => {
  if (!event.isComposing && (event.metaKey || event.ctrlKey) && event.key === "Enter") { event.preventDefault(); $("composer").requestSubmit(); }
};
$("interrupt").onclick = () => action(() => call("interrupt"));
$("voice").onclick = () => action(() => call(health.voice_channel_id ? "voice_stop" : "voice_start"));
function pauseInput(hold) {
  if (hold === pauseHeld || (hold && $("voice-pause").disabled)) return pauseRequest;
  pauseHeld = hold;
  pauseRevision += 1;
  const channel = health.voice_channel_id;
  // Serialize press/release so a fast release cannot leave capture muted.
  pauseRequest = pauseRequest.then(async () => {
    if (!channel || channel !== health.voice_channel_id) return;
    await call(hold ? "voice_pause" : "voice_resume", { channel_id: channel });
    if (channel === health.voice_channel_id) paused = hold;
  }).catch(fail).finally(() => { controls(); scheduleRefresh(); });
  return pauseRequest;
}
const releaseInput = () => { pausePointer = null; return pauseInput(false); };
$("voice-pause").onpointerdown = (event) => {
  if (event.button !== 0 || pauseHeld || $("voice-pause").disabled) return;
  event.preventDefault(); $("voice-pause").focus();
  pausePointer = event.pointerId;
  $("voice-pause").setPointerCapture(event.pointerId);
  return pauseInput(true);
};
$("voice-pause").onpointerup = (event) => {
  if (event.pointerId === pausePointer) return releaseInput();
};
$("voice-pause").onpointercancel = releaseInput;
$("voice-pause").onlostpointercapture = releaseInput;
$("voice-pause").onblur = releaseInput;
$("voice-pause").onkeydown = (event) => {
  if (event.key === " " || event.key === "Enter") { event.preventDefault(); if (!event.repeat) return pauseInput(true); }
};
$("voice-pause").onkeyup = (event) => {
  if (event.key === " " || event.key === "Enter") { event.preventDefault(); return releaseInput(); }
};
window.addEventListener("blur", releaseInput);
document.addEventListener("visibilitychange", () => { if (document.hidden) releaseInput(); });
$("refresh").onclick = () => action(() => refreshQuestions(fail));
$("home").onclick = (event) => { event.preventDefault(); showSettings(false); return action(async () => showResource("messages")); };
function setMenuOpen(open) {
  $("menu-toggle").setAttribute("aria-expanded", String(open));
}
$("menu-toggle").onclick = () => setMenuOpen($("menu-toggle").getAttribute("aria-expanded") !== "true");
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && $("menu-toggle").getAttribute("aria-expanded") === "true") {
    setMenuOpen(false);
    $("menu-toggle").focus();
  }
});
document.addEventListener("click", (event) => { if (!$("more-menu").contains(event.target)) setMenuOpen(false); });
for (const button of $("tabs").children) button.onclick = () => action(async () => showResource(button.dataset.resource));
$("latest-record").onclick = () => {
  const list = $("record-scroll");
  list.scrollTop = list.scrollHeight;
  list.focus({ preventScroll: true });
  updateLatestControl();
};
$("record-scroll").onscroll = () => {
  updateLatestControl();
  if (resource !== "tasks" && requestOlderRecords()) return refresh().catch(fail);
};
$("tasks-list").onscroll = () => {
  if (resource === "tasks" && requestMoreTasks()) return refresh().catch(fail);
};
$("steering-input").oninput = controls;
initTasks(action); initConfiguration(action, showSettings);

(async () => {
  await listen("shell-error", fail);
  await listen("orchestrator-event", (payload) => {
    if (payload.kind === "output_interrupted") outputGeneration = Math.max(outputGeneration, payload.generation || 0);
    // Accepted keyboard and voice input already exist in ordinary message history.
    if (payload.kind === "transcript" && !payload.user && (payload.generation === undefined || payload.generation >= outputGeneration)) {
      outputGeneration = Math.max(outputGeneration, payload.generation ?? 0);
      if (payload.message_id) {
        if (payload.task_id) finishReply(payload.task_id);
        $("reply-announcement").textContent = "Furica 已回复。";
      }
      else appendReply(payload);
    }
    if (payload.kind === "task_state" && ["Completed", "Failed", "Cancelled"].includes(payload.state)) finishReply(payload.task_id);
    if (payload.kind === "resync" || (payload.kind === "configuration_changed" && payload.applied)) clearReplies();
    if (payload.kind === "error") fail([payload.message, payload.code].filter(Boolean).join(" · ") || "操作失败，请重试。");
    if (["questions_changed", "resync", "configuration_changed"].includes(payload.kind)) refreshQuestions(fail).catch(fail);
    if (["resync", "storage", "configuration_changed", "voice_closed", "journal_changed", "output_interrupted"].includes(payload.kind)
        || (payload.kind === "task_state" && (resource === "tasks" || payload.state !== "Running"))
        || (payload.kind === "transcript" && payload.message_id)) scheduleRefresh();
  });
  showResource("messages"); controls();
  await Promise.all([refresh(), refreshQuestions(fail).catch(fail)]);
})().catch(fail);
