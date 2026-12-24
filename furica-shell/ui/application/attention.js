import { call } from "../infrastructure/orchestrator.js";
import { $, textElement } from "../infrastructure/dom.js";
import { containsNode, isTaskbarEntryOpen } from "./taskbar.js";

const ENTRY_ID = "attention-entry";

let items = [];
let revision = 0;
let feedback = "";
let feedbackItemId = null;
let reportError = null;
const ignoring = new Set();

function normalize(raw) {
  if (!Array.isArray(raw)) return [];
  const seen = new Set();
  const list = [];
  for (const entry of raw) {
    if (!entry || typeof entry !== "object") continue;
    const id = typeof entry.id === "string" ? entry.id.trim() : "";
    if (!id || seen.has(id)) continue;
    seen.add(id);
    list.push({
      id,
      title: typeof entry.title === "string" ? entry.title.trim() : "",
      progress: typeof entry.progress === "string" ? entry.progress.trim() : "",
    });
  }
  return list;
}

function errorText(error) {
  if (!error) return "操作失败，请重试。";
  if (typeof error === "string") return error;
  return error.message ?? String(error);
}

function ignoreButton(row) {
  const children = row?.children;
  return children?.length ? children[children.length - 1] : null;
}

function findRow(id) {
  const rows = $("attention-list").children;
  for (let i = 0; i < rows.length; i += 1) {
    if (rows[i]?.dataset?.id === id) return rows[i];
  }
  return null;
}

function focusedRowId(active) {
  if (!active) return null;
  const rows = $("attention-list").children;
  for (let i = 0; i < rows.length; i += 1) {
    if (containsNode(rows[i], active)) return rows[i]?.dataset?.id ?? null;
  }
  return null;
}

function focusUnclaimed(active) {
  return !active || active === document.body || active === document.documentElement;
}

function announce(text) {
  const region = $("attention-announcement");
  if (region.textContent !== text) region.textContent = text;
}

function restoreFocusAfterRemoval(index) {
  if ($("conversation").hidden || !isTaskbarEntryOpen(ENTRY_ID)) return;
  if (!items.length) {
    $("attention-trigger").focus();
    return;
  }
  const rows = $("attention-list").children;
  const target = rows[Math.min(index, rows.length - 1)];
  ignoreButton(target)?.focus?.();
}

function render() {
  const feedbackNode = $("attention-feedback");
  const list = $("attention-list");

  feedbackNode.textContent = feedback;
  feedbackNode.hidden = !feedback;

  if (!items.length) {
    list.replaceChildren(textElement("li", "暂无关注事项", "taskbar-empty"));
    return;
  }

  const rows = items.map((item) => {
    const row = textElement("li", undefined, "attention-item");
    row.dataset.id = item.id;
    const copy = textElement("div", undefined, "attention-copy");
    copy.append(textElement("strong", item.title || "未命名事项", "attention-title"));
    if (item.progress) copy.append(textElement("p", item.progress, "attention-progress"));
    const pending = ignoring.has(item.id);
    const button = textElement("button", pending ? "忽略中…" : "忽略", "attention-ignore");
    button.type = "button";
    button.disabled = pending;
    button.setAttribute("aria-busy", String(pending));
    button.setAttribute("aria-label", item.title ? `忽略：${item.title}` : "忽略此事项");
    button.onclick = () => ignore(item);
    row.append(copy, button);
    return row;
  });
  list.replaceChildren(...rows);
}

async function ignore(item) {
  if (ignoring.has(item.id)) return;
  const initialIndex = items.findIndex((entry) => entry.id === item.id);
  const initialRow = initialIndex >= 0 ? $("attention-list").children[initialIndex] : null;
  const hadFocus = Boolean(initialRow && containsNode(initialRow, document.activeElement));

  ignoring.add(item.id);
  if (feedbackItemId === item.id || !feedbackItemId) {
    feedback = "";
    feedbackItemId = null;
  }
  render();

  const subject = item.title ? `「${item.title}」` : "该事项";
  let ipcError = null;
  try {
    await call("ignore_attention", { id: item.id });
  } catch (error) {
    ipcError = error;
  }

  const active = document.activeElement;
  const currentRow = findRow(item.id);
  const entryOpen = isTaskbarEntryOpen(ENTRY_ID);
  const shouldRestoreFocus = hadFocus
    && entryOpen
    && !$("conversation").hidden
    && (focusUnclaimed(active) || containsNode(currentRow, active));
  const preservedRowId = !shouldRestoreFocus && entryOpen ? focusedRowId(active) : null;

  if (ipcError) {
    ignoring.delete(item.id);
    feedback = `忽略${subject}失败：${errorText(ipcError)}`;
    feedbackItemId = item.id;
    render();
    if (!entryOpen) {
      reportError?.(new Error(feedback));
      return;
    }
    if (shouldRestoreFocus) {
      ignoreButton(findRow(item.id))?.focus?.();
    } else if (preservedRowId && !$("conversation").hidden) {
      ignoreButton(findRow(preservedRowId))?.focus?.();
    }
    return;
  }

  // Invalidate any earlier attention_items read so a slow response cannot resurrect this item.
  ++revision;
  const removedIndex = items.findIndex((entry) => entry.id === item.id);
  ignoring.delete(item.id);
  items = items.filter((entry) => entry.id !== item.id);
  if (feedbackItemId === item.id) {
    feedback = "";
    feedbackItemId = null;
  }
  render();
  announce(items.length
    ? `已忽略${subject}，剩余 ${items.length} 项。`
    : `已忽略${subject}，当前没有正在关注的事项。`);
  if (shouldRestoreFocus) {
    restoreFocusAfterRemoval(removedIndex >= 0 ? removedIndex : Math.max(0, initialIndex));
  } else if (preservedRowId && isTaskbarEntryOpen(ENTRY_ID) && !$("conversation").hidden) {
    ignoreButton(findRow(preservedRowId))?.focus?.();
  }
}

export function hasPendingAttentionIgnore() {
  return ignoring.size > 0;
}

export function clearTransientAttentionFeedback() {
  if (!feedbackItemId && feedback) {
    feedback = "";
    render();
  }
}

export function initAttention(onError) {
  reportError = onError ?? null;
  render();
}

export async function refreshAttention(onError) {
  const current = ++revision;
  let raw;
  try {
    raw = await call("attention_items");
  } catch (error) {
    if (current !== revision) return;
    if (isTaskbarEntryOpen(ENTRY_ID)) {
      feedback = `无法更新关注事项：${errorText(error)}`;
      feedbackItemId = null;
      render();
      return;
    }
    onError?.(error);
    return;
  }
  if (current !== revision) return;
  const active = document.activeElement;
  const hadFocusInList = containsNode($("attention-list"), active);
  const activeRowId = focusedRowId(active);
  items = normalize(raw);
  if (feedbackItemId && !items.some((entry) => entry.id === feedbackItemId)) {
    feedback = "";
    feedbackItemId = null;
  } else if (!feedbackItemId && feedback) {
    feedback = "";
  }
  render();
  if (!items.length && hadFocusInList && isTaskbarEntryOpen(ENTRY_ID) && !$("conversation").hidden) {
    $("attention-trigger").focus();
  } else if (activeRowId && isTaskbarEntryOpen(ENTRY_ID) && !$("conversation").hidden) {
    ignoreButton(findRow(activeRowId))?.focus?.();
  }
}
