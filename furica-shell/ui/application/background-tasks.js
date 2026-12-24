import { call } from "../infrastructure/orchestrator.js";
import { $, textElement } from "../infrastructure/dom.js";
import { isTaskbarEntryOpen } from "./taskbar.js";

const ENTRY_ID = "tasks-entry";

let runningTasks = [];
let revision = 0;
let feedback = "";

function normalize(raw) {
  if (!Array.isArray(raw)) return [];
  const list = [];
  for (const entry of raw) {
    if (!entry || typeof entry !== "object") continue;
    const title = typeof entry.title === "string" ? entry.title.trim() : "";
    if (!title) continue;
    list.push({ title });
  }
  return list;
}

function errorText(error) {
  if (!error) return "操作失败，请重试。";
  if (typeof error === "string") return error;
  return error.message ?? String(error);
}

function setHidden(element, value) {
  const hide = Boolean(value);
  element.hidden = hide;
  if (hide) element.setAttribute("hidden", "");
  else element.removeAttribute?.("hidden");
}

function render() {
  const active = runningTasks.length > 0;
  setHidden($("tasks-spinner"), !active);
  setHidden($("tasks-idle"), active);
  $("tasks-trigger").dataset.running = String(active);

  const feedbackNode = $("tasks-feedback");
  feedbackNode.textContent = feedback;
  feedbackNode.hidden = !feedback;

  const list = $("tasks-list");
  if (!active) {
    list.replaceChildren(textElement("li", "暂无运行中的任务", "taskbar-empty"));
    return;
  }
  list.replaceChildren(...runningTasks.map((task) => textElement("li", task.title, "taskbar-task")));
}

export function clearBackgroundTasksFeedback() {
  if (feedback) {
    feedback = "";
    render();
  }
}

export function initBackgroundTasks() {
  render();
}

export async function refreshBackgroundTasks(onError) {
  const current = ++revision;
  let raw;
  try {
    raw = await call("background_tasks");
  } catch (error) {
    if (current !== revision) return;
    if (isTaskbarEntryOpen(ENTRY_ID)) {
      feedback = `无法更新后台任务：${errorText(error)}`;
      render();
      return;
    }
    onError?.(error);
    return;
  }
  if (current !== revision) return;
  runningTasks = normalize(raw);
  if (feedback) feedback = "";
  render();
}
