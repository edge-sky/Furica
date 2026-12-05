import { call } from "../infrastructure/orchestrator.js";
import { $ } from "../infrastructure/dom.js";

let offset = 0, hasNext = false, taskId = null, detail = null, version = 0, snapshot = "";
let act, taskPurpose;
const pageSize = 50;
const states = { Running: "执行中", Completed: "已完成", Cancelled: "已取消", Failed: "失败" };
const purposes = { tag: "消息标签", reply: "回复", clarify: "澄清", speech: "语音合成", recognition: "语音识别", route: "输入归属", summary: "临时总结", description: "描述维护", description_judgment: "描述判断", subtask: "后台子任务", event: "事件判断" };

export function taskControls(busy, ready) {
  $("tasks-prev").disabled = busy || offset === 0;
  $("tasks-next").disabled = busy || !hasNext;
  const running = detail?.state === "Running";
  $("task-cancel").disabled = busy || !ready || !running;
  const steerable = running && taskPurpose !== "tag";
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
  for (const [direction, delta] of [["prev", -1], ["next", 1]]) {
    $(`tasks-${direction}`).onclick = () => act(async () => {
      offset = Math.max(0, offset + delta * pageSize); ++version;
    });
  }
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

export async function refreshTasks() {
  const current = ++version, selected = taskId;
  // Orchestrator returns an array, without a total count. One extra row determines
  // whether another page exists without changing its query contract.
  const page = await call("tasks", { offset, limit: pageSize + 1 });
  const nextDetail = selected ? await call("task", { task_id: selected }) : null;
  if (current !== version || selected !== taskId) return;
  hasNext = page.length > pageSize;
  const items = page.slice(0, pageSize);
  const nextSnapshot = JSON.stringify([items, selected]);
  $("tasks-page").textContent = `${items.length ? offset + 1 : 0}–${items.length ? offset + items.length : 0}`;
  if (snapshot !== nextSnapshot) {
    snapshot = nextSnapshot;
    $("tasks-list").replaceChildren();
    if (!items.length) $("tasks-list").textContent = "暂无执行任务";
    for (const task of items) {
      const button = document.createElement("button");
      button.textContent = `${purposes[task.purpose] || task.purpose} · ${states[task.state] || task.state}\n${task.task_id}`;
      button.setAttribute("aria-current", String(task.task_id === selected));
      button.onclick = () => act(() => openTask(task.task_id, task.purpose));
      $("tasks-list").append(button);
    }
  }
  detail = nextDetail;
  $("task-detail").hidden = !detail;
  if (detail) {
    $("task-title").textContent = `${states[detail.state] || detail.state} · ${detail.task_id}`;
    $("task-result").textContent = detail.error || detail.result?.text || detail.result?.transcript || "暂无文本结果";
  }
}
