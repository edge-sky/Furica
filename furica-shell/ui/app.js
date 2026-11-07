import { call, listen } from "./infrastructure/orchestrator.js";
import { $ } from "./infrastructure/dom.js";
import { historyTitle, resetRecords, selectHistory, turnHistoryPage, historyControls, refreshSessions, refreshRecords } from "./application/history.js";
import { initTasks, refreshTasks, taskControls } from "./application/tasks.js";
import { initConfiguration, refreshReplyModel, replyModelControls } from "./application/configuration.js";

let resource = "messages", health = {}, busy = false, sending = false;
let refreshTimer, refreshPromise, refreshAgain = false;
let pauseHeld = false, paused = false, pausePointer = null;
let pauseRequest = Promise.resolve();
let pauseRevision = 0;
const transcripts = new Map();
let outputGeneration = 0;
const fail = (error) => { $("error").textContent = String(error); $("error").hidden = false; };
const clearError = () => { $("error").hidden = true; };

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
  $("voice-status").textContent = voice ? paused ? "松开后继续这段话" : "说完即可，自动识别" : "";
  $("voice-pause").disabled = !voice || (busy && !pauseHeld);
  $("voice-pause").setAttribute("aria-pressed", String(paused));
  $("voice-panel").dataset.paused = String(paused);
  $("composer-hint").textContent = voice ? "持续语音已开启" : "⌘ Enter 发送";
  $("title").textContent = resource === "tasks" ? "执行任务 · 全部话题与内部任务" : historyTitle();
  $("resource-description").textContent = resource === "messages" ? "输入消息，Furica 自动组织上下文" : resource === "tasks" ? "查看进度、补充指令或取消任务" : Array.from($("tabs").children).find((b) => b.dataset.resource === resource)?.textContent || "";
  replyModelControls(busy, health.ready);
  historyControls(busy); taskControls(busy, health.ready);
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
  $("history-view").hidden = value === "tasks";
  $("tasks-view").hidden = value !== "tasks";
  for (const button of $("tabs").children) button.setAttribute("aria-current", button.dataset.resource === value ? "page" : "false");
  $("more-menu").open = false;
}

function showHistory(open) {
  $("history-sidebar").hidden = !open;
  $("history-scrim").hidden = !open;
  $("workspace").dataset.history = String(open);
  $("history-toggle").setAttribute("aria-expanded", String(open));
  $("history-toggle").setAttribute("aria-label", open ? "收起话题历史" : "展开话题历史");
}
function showSettings(open) {
  $("configuration").hidden = !open;
  $("conversation").hidden = open;
  $("workspace").dataset.view = open ? "settings" : "conversation";
  $("settings").setAttribute("aria-pressed", String(open));
  if (open) showHistory(false);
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
      $("health").textContent = health.updating ? "正在应用配置…" : `${health.ready ? "就绪" : "未就绪"} · 存储 ${health.storage || "未知"}`;
      controls();
      await refreshReplyModel();
      await refreshSessions((session) => action(async () => {
        selectHistory(session); showResource("messages");
        showSettings(false); showHistory(false);
      }));
      if (resource === "tasks") await refreshTasks();
      else await refreshRecords(resource);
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
  if ((event.metaKey || event.ctrlKey) && event.key === "Enter") { event.preventDefault(); $("composer").requestSubmit(); }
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
$("refresh").onclick = () => action(async () => {});
$("history-toggle").onclick = () => { showSettings(false); showHistory($("history-sidebar").hidden); };
for (const id of ["history-close", "history-scrim"]) $(id).onclick = () => { showHistory(false); $("history-toggle").focus(); };
$("home").onclick = (event) => { event.preventDefault(); showSettings(false); return action(async () => showResource("messages")); };
document.addEventListener("keydown", (event) => {
  if (event.key !== "Escape") return;
  if (!$("history-sidebar").hidden) { showHistory(false); $("history-toggle").focus(); }
  if ($("more-menu").open) { $("more-menu").open = false; $("more-menu").querySelector("summary").focus(); }
});
document.addEventListener("click", (event) => { if (!$("more-menu").contains(event.target)) $("more-menu").open = false; });
for (const button of $("tabs").children) button.onclick = () => action(async () => showResource(button.dataset.resource));
for (const type of ["sessions", "records"]) for (const [direction, delta] of [["prev", -1], ["next", 1]]) {
  $(`${type}-${direction}`).onclick = () => action(async () => turnHistoryPage(type, delta));
}
$("steering-input").oninput = controls;
initTasks(action); initConfiguration(action, showSettings);

function transcript(payload) {
  if (!payload.user && (payload.generation ?? 0) < outputGeneration) return;
  if (!payload.user) outputGeneration = Math.max(outputGeneration, payload.generation || 0);
  const key = payload.user ? "user" : payload.task_id && `${payload.task_id}:${payload.generation ?? 0}`;
  if (!key) return;
  // These are Orchestrator transcript records, bounded to recent previews; full results
  // remain available through task/history queries after event loss or resync.
  const previous = transcripts.get(key);
  transcripts.set(key, previous && !payload.final_chunk
    ? { ...payload, text: previous.text + payload.text } : payload);
  while (transcripts.size > 20) transcripts.delete(transcripts.keys().next().value);
  $("transcript").replaceChildren();
  for (const record of transcripts.values()) {
    const line = document.createElement("p");
    line.textContent = `${record.user ? "你" : `Furica · ${record.task_id.slice(0, 8)}`}：${record.text}`;
    $("transcript").append(line);
  }
}

(async () => {
  await listen("shell-error", fail);
  await listen("orchestrator-event", (payload) => {
    if (payload.kind === "output_interrupted") outputGeneration = Math.max(outputGeneration, payload.generation || 0);
    if (payload.kind === "transcript") transcript(payload);
    if (payload.kind === "configuration_changed" && payload.applied) { transcripts.clear(); $("transcript").replaceChildren(); }
    if (payload.kind === "error") fail([payload.code, payload.message].filter(Boolean).join(": ") || "操作失败");
    scheduleRefresh();
  });
  showResource("messages"); controls(); await refresh();
  setInterval(scheduleRefresh, 2000);
})().catch(fail);
