import { call, listen } from "./infrastructure/orchestrator.js";
import { $ } from "./infrastructure/dom.js";
import { resetRecords, requestOlderRecords, updateLatestControl, refreshRecords, previewInput } from "./application/history.js";
import { appendReply, finishReply, clearReplies, hasGeneratingReply } from "./application/live-replies.js";
import { refreshQuestions } from "./application/questions.js";
import { initTaskbar, closeTaskbar } from "./application/taskbar.js";
import { initAttention, refreshAttention, hasPendingAttentionIgnore, clearTransientAttentionFeedback } from "./application/attention.js";
import { initBackgroundTasks, refreshBackgroundTasks, clearBackgroundTasksFeedback } from "./application/background-tasks.js";
import { initConfiguration } from "./application/configuration.js";

let health = {}, busy = false, sending = false;
let refreshTimer, refreshPromise, refreshAgain = false;
let pauseHeld = false, paused = false, pausePointer = null;
let pauseRequest = Promise.resolve();
let pauseRevision = 0;

let outputGeneration = 0;
const fail = (error) => { $("error").textContent = error?.message ?? String(error); $("error").hidden = false; };
const clearError = () => { $("error").hidden = true; };
const sendShortcut = "Enter 发送";
const inputShortcut = "Enter 发送，Shift、⌘ 或 Ctrl + Enter 换行";
let composing = false;

function workspaceFeedback(text) {
  const feedback = $("workspace-feedback");
  if (feedback.textContent !== text) feedback.textContent = text;
}

function controls() {
  const voice = Boolean(health.voice_channel_id);
  if (!voice) { pauseHeld = false; paused = false; pausePointer = null; }
  $("send").disabled = busy || sending || !health.ready || !health.text_available;
  $("send-label").textContent = sending ? "发送中…" : "发送";
  $("input").disabled = busy || !health.ready;
  // Global interrupt stays one action. Show it only while a send, a live reply, the primary task, or playback can still be stopped.
  const stoppable = sending || Boolean(health.primary_task_id) || Boolean(health.playback_active) || hasGeneratingReply();
  $("interrupt").hidden = !stoppable;
  $("interrupt").disabled = busy || !health.ready;
  if (voice && document.body.dataset.voice !== "true") {
    // Capture the origin before the switch shrinks and the composer expands.
    const rect = $("voice").getBoundingClientRect();
    $("voice-bloom").style.left = `${rect.left + rect.width / 2}px`;
    $("voice-bloom").style.top = `${rect.top + rect.height / 2}px`;
  }
  document.body.dataset.voice = String(voice);
  $("voice-panel").hidden = !voice;
  const voiceLabel = voice ? "关闭语音输入" : "开启语音输入";
  $("voice").setAttribute("aria-label", voiceLabel);
  $("voice").setAttribute("aria-pressed", String(voice));
  $("voice").title = voice || health.voice_available ? voiceLabel : "请先在设置中启用文本模型与语音识别";
  $("voice").disabled = busy || (!voice && (!health.ready || !health.voice_available));
  $("voice-heading").textContent = paused ? "收音已暂停" : "正在聆听";
  $("voice-status").textContent = voice ? paused ? "松开后继续收音" : "停顿后自动识别" : "";
  $("voice-pause").disabled = !voice || (busy && !pauseHeld);
  $("voice-pause").setAttribute("aria-pressed", String(paused));
  $("voice-panel").dataset.paused = String(paused);
  $("composer-hint").textContent = health.ready && !health.text_available ? "请在设置中选择默认文本模型" : "";
  $("input").title = inputShortcut;
  $("input").setAttribute("aria-keyshortcuts", "Enter");
  $("send").title = sending ? "发送中…" : sendShortcut;
  for (const id of ["config-save", "config-reload", "config-active"]) $(id).disabled = busy;
}

async function action(fn) {
  if (busy) return;
  busy = true; clearError(); controls();
  try { await fn(); } catch (error) { fail(error); }
  finally { busy = false; try { await refresh(); } catch (error) { fail(error); } controls(); }
}

function showSettings(open) {
  const returning = open === false && $("conversation").hidden;
  if (open) closeTaskbar();
  $("configuration").hidden = !open;
  $("conversation").hidden = open;
  $("workspace").dataset.view = open ? "settings" : "conversation";
  $("settings").setAttribute("aria-pressed", String(open));
  // History reads are skipped while the conversation is hidden. Refresh only
  // after it is visible so the draft and the current scroll anchor remain.
  if (returning) Promise.all([refresh(), refreshAttention(fail), refreshBackgroundTasks(fail)]).catch(fail);
}

async function refreshWorkspace() {
  if ($("conversation").hidden) return;
  try {
    await refreshRecords();
    workspaceFeedback("");
  } catch {
    workspaceFeedback("无法读取对话。点击右上角刷新重试。");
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
      const ready = Boolean(health.ready && !health.updating);
      $("health").dataset.ready = String(ready);
      $("health").dataset.calm = String(ready && health.storage !== "failed");
      controls();
      await refreshWorkspace();
      controls();
    } while (refreshAgain);
  })();
  try { await refreshPromise; } finally { refreshPromise = null; }
}
function scheduleRefresh() {
  if (refreshTimer) return;
  refreshTimer = setTimeout(() => { refreshTimer = null; refresh().catch(fail); }, 120);
}

function fitInput() {
  const input = $("input");
  input.style.height = "auto";
  // CSS caps the visible height, including when only the window height changes.
  if (input.value) input.style.height = `${input.scrollHeight}px`;
}
function insertNewline(input) {
  const start = input.selectionStart ?? input.value.length;
  const end = input.selectionEnd ?? start;
  const next = start + 1;
  input.value = `${input.value.slice(0, start)}\n${input.value.slice(end)}`;
  input.selectionStart = next;
  input.selectionEnd = next;
  fitInput();
  if (next === input.value.length) input.scrollTop = input.scrollHeight;
}
if (typeof ResizeObserver !== "undefined") {
  let width;
  new ResizeObserver(([entry]) => {
    if (!entry.contentRect.width || width === entry.contentRect.width) return;
    width = entry.contentRect.width;
    // Reflowing a wrapped draft can change the observed height.
    if ($("input").value) requestAnimationFrame(fitInput);
  }).observe($("text-entry"));
}
$("input").oninput = fitInput;
$("input").oncompositionstart = () => { composing = true; };
$("input").oncompositionend = () => { setTimeout(() => { composing = false; }, 0); };
$("composer").onsubmit = async (event) => {
  event.preventDefault();
  const input = $("input"), text = input.value;
  if ($("send").disabled || !text.trim()) return;
  const origin = input.getBoundingClientRect();
  input.value = "";
  fitInput();
  sending = true; clearError(); controls();
  const discard = previewInput(text, origin);
  try {
    await call("input", { text });
  } catch (error) {
    if (discard() && !input.value) { input.value = text; fitInput(); }
    fail(error);
  } finally { sending = false; scheduleRefresh(); controls(); }
};
$("input").onkeydown = (event) => {
  if (event.key !== "Enter") return;
  // Confirming an IME candidate uses Enter and must not send or insert a newline.
  if (event.isComposing || composing || event.keyCode === 229 || event.which === 229) return;
  if (event.shiftKey || event.metaKey || event.ctrlKey) { event.preventDefault(); insertNewline($("input")); return; }
  if (event.altKey) return;
  event.preventDefault();
  return $("composer").requestSubmit();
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
$("refresh").onclick = () => action(() => Promise.all([refreshQuestions(fail), refreshAttention(fail), refreshBackgroundTasks(fail)]));
$("home").onclick = (event) => { event.preventDefault(); showSettings(false); return action(() => {}); };
$("latest-record").onclick = () => {
  const list = $("record-scroll");
  list.scrollTop = list.scrollHeight;
  list.focus({ preventScroll: true });
  updateLatestControl();
};
$("record-scroll").onscroll = () => {
  updateLatestControl();
  if (requestOlderRecords()) return refresh().catch(fail);
};
initTaskbar({
  isBusy: (entryId) => entryId === "attention-entry" && hasPendingAttentionIgnore(),
  onClose: (entryId) => {
    if (entryId === "attention-entry") clearTransientAttentionFeedback();
    if (entryId === "tasks-entry") clearBackgroundTasksFeedback();
  },
});
initAttention(fail);
initBackgroundTasks();
initConfiguration(action, showSettings);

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
    if (["attention_changed", "resync", "configuration_changed"].includes(payload.kind)) refreshAttention(fail).catch(fail);
    if (["background_tasks_changed", "resync", "configuration_changed"].includes(payload.kind)) refreshBackgroundTasks(fail).catch(fail);
    if (["resync", "storage", "configuration_changed", "voice_closed", "journal_changed", "output_interrupted"].includes(payload.kind)
        || (payload.kind === "task_state" && payload.state !== "Running")
        || (payload.kind === "transcript" && payload.message_id)) scheduleRefresh();
    controls();
  });
  resetRecords(); controls();
  await Promise.all([refresh(), refreshQuestions(fail).catch(fail), refreshAttention(fail).catch(fail), refreshBackgroundTasks(fail).catch(fail)]);
})().catch(fail);
