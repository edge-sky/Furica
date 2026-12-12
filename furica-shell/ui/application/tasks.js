import { call } from "../infrastructure/orchestrator.js";
import { $, textElement } from "../infrastructure/dom.js";
import { firstVisibleIndex, updateScrollList } from "../infrastructure/scroll-list.js";

let rows = [], hasMore = false, wantMore = false;
let taskId = null, detail = null, version = 0;
let act, taskPurpose;
const pageSize = 50;
const states = { Running: "执行中", Completed: "已完成", Cancelled: "已取消", Failed: "失败" };
const purposes = { tag: "消息标签", reply: "回复", clarify: "澄清", speech: "语音合成", recognition: "语音识别", route: "消息路由", acp: "Agent 任务", acp_query: "Agent 查询", agent_history: "Agent 记录", summary: "临时总结", description: "描述维护", description_judgment: "描述判断", subtask: "后台子任务", event: "事件判断" };
const taskName = (purpose) => (Object.hasOwn(purposes, purpose) ? purposes[purpose] : purpose) || "任务详情";
const taskState = (state) => (Object.hasOwn(states, state) ? states[state] : state) || "状态未知";

export function taskControls(busy, ready) {
  const running = detail?.state === "Running";
  $("task-cancel").hidden = !running;
  $("task-cancel").disabled = busy || !ready || !running;
  const steerable = running && ["reply", "subtask"].includes(taskPurpose);
  $("steering").hidden = !steerable;
  $("task-steer").disabled = busy || !ready || !steerable || !$("steering-input").value.trim();
  $("steering-input").disabled = busy || !ready || !steerable;
}

function openTask(id, purpose) {
  taskPurpose = purpose;
  ++version; taskId = id; detail = null;
  $("task-detail").hidden = true;
  $("steering-input").value = "";
  $("task-feedback").textContent = "";
  // The next refresh reads the selected task from Orchestrator, including persisted history.
}

export function initTasks(action) {
  act = action;
  $("task-cancel").onclick = () => act(() => call("task_cancel", { task_id: taskId }));
  $("steering").onsubmit = (event) => {
    event.preventDefault();
    if ($("task-steer").disabled) return;
    return act(async () => {
      await call("task_steering", { task_id: taskId, text: $("steering-input").value });
      $("steering-input").value = "";
      $("task-feedback").textContent = "补充指令已提交。";
    });
  };
}

export function requestMoreTasks() {
  const list = $("tasks-list");
  if (!hasMore || wantMore || list.scrollHeight - list.clientHeight - list.scrollTop > 80) return false;
  wantMore = true;
  return true;
}

function renderTasks(items, selected) {
  const list = $("tasks-list");
  $("tasks-empty").hidden = items.length > 0;
  list.hidden = !items.length;
  const buttons = new Map(Array.from(list.children, button => [button.dataset.id, button]));
  updateScrollList(list, () => {
    items.forEach((task, index) => {
      let button = buttons.get(task.task_id);
      if (!button) {
        button = document.createElement("button");
        button.type = "button";
        button.dataset.id = task.task_id;
        const identity = textElement("small", task.task_id.slice(-8));
        identity.title = task.task_id;
        button.append(textElement("strong"), textElement("span"), identity);
        button.onclick = () => act(() => openTask(task.task_id, task.purpose));
      }
      buttons.delete(task.task_id);
      const [name, state] = button.children;
      const title = taskName(task.purpose), label = taskState(task.state);
      if (name.textContent !== title) name.textContent = title;
      if (state.textContent !== label) state.textContent = label;
      state.className = `record-status state-${task.state?.toLowerCase()}`;
      button.setAttribute("aria-current", String(task.task_id === selected));
      if (list.children[index] !== button) list.insertBefore(button, list.children[index] ?? null);
    });
    for (const obsolete of buttons.values()) obsolete.remove();
  });
}

function resultText(task) {
  if (task.error) return task.error;
  const { result } = task;
  if (result?.text || result?.transcript) return result.text || result.transcript;
  if (result?.speech_interrupted) return Number.isFinite(result.played_ms)
    ? `语音播放已打断，已播放 ${result.played_ms / 1000} 秒。` : "语音播放已打断。";
  switch (task.state) {
    case "Running": return "结果会在任务完成后显示。";
    case "Cancelled": return "任务已取消。";
    case "Failed": return "任务失败，未返回错误详情。";
    default: return "此任务没有文本结果。";
  }
}

export async function refreshTasks() {
  const current = ++version, selected = taskId;
  const extend = wantMore;
  const read = (offset, count = pageSize) => call("tasks", { offset, limit: count + 1 });
  const head = await read(0);
  if (current !== version) return;
  let items = head.slice(0, pageSize), more = head.length > pageSize;
  const previousHead = rows.slice(0, pageSize);
  const stableHead = previousHead.length === items.length && items.every((task, i) => task.task_id === previousHead[i].task_id);
  if (more && stableHead && rows.length > pageSize) {
    // Refresh the batch being read. Cached offscreen batches need no polling.
    items = items.concat(rows.slice(pageSize)); more = hasMore;
    const offset = Math.floor(firstVisibleIndex($("tasks-list")) / pageSize) * pageSize;
    if (offset >= pageSize && offset < items.length) {
      const visible = await read(offset);
      if (current !== version) return;
      items.splice(offset, pageSize, ...visible.slice(0, pageSize));
      if (visible.length <= pageSize) { items.length = offset + visible.length; more = false; }
    }
  }
  const inserted = items.findIndex(task => task.task_id === previousHead[0]?.task_id);
  const list = $("tasks-list");
  const keep = rows.length + (list.scrollTop > 0 ? Math.max(0, inserted) : 0);
  const target = Math.max(pageSize, keep) + (extend ? pageSize : 0);
  while (more && items.length < target) {
    const count = Math.min(pageSize, target - items.length);
    const page = await read(items.length, count);
    if (current !== version) return;
    items.push(...page.slice(0, count));
    more = page.length > count;
  }
  const nextDetail = selected ? await call("task", { task_id: selected }) : null;
  if (current !== version) return;
  // Concurrent inserts can shift two adjacent offset reads by a row.
  rows = [...new Map(items.map(task => [task.task_id, task])).values()];
  hasMore = more;
  if (extend) wantMore = false;
  const atTop = list.scrollTop === 0;
  renderTasks(rows, selected);
  if (atTop) list.scrollTop = 0;
  detail = nextDetail;
  $("task-detail").hidden = !detail;
  if (detail) {
    const result = resultText(detail);
    if ($("task-result").textContent !== result) $("task-result").textContent = result;
    $("task-title").textContent = taskName(taskPurpose);
    $("task-state").textContent = taskState(detail.state);
    $("task-identity").textContent = detail.task_id;
  }
}
