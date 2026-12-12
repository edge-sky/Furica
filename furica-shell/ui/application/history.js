import { call } from "../infrastructure/orchestrator.js";
import { $ } from "../infrastructure/dom.js";
import { renderRecord } from "./history-records.js";
import { firstVisibleIndex, updateScrollList } from "../infrastructure/scroll-list.js";
import { finishedReplies, removeReplies } from "./live-replies.js";

const pageSize = 50;
let first = null, end = 0, version = 0, wantOlder = false;

function emptyRecords(title, description) {
  const empty = document.createElement("div"), heading = document.createElement("strong"), note = document.createElement("p");
  empty.className = "empty-conversation";
  heading.textContent = title; note.textContent = description;
  empty.append(heading, note); $("records").replaceChildren(empty);
}
export function resetRecords() {
  ++version;
  first = null; end = 0; wantOlder = false;
  $("records").replaceChildren();
  $("latest-record").hidden = true;
}

export function updateLatestControl() {
  const list = $("record-scroll");
  $("latest-record").hidden = list.scrollHeight - list.clientHeight - list.scrollTop <= 80;
}

export function requestOlderRecords() {
  if (!first || wantOlder || $("record-scroll").scrollTop > 80) return false;
  wantOlder = true;
  return true;
}

export async function refreshRecords(resource) {
  const current = version, list = $("records");
  const viewport = $("record-scroll"), settled = resource === "messages" ? finishedReplies() : [];
  const extend = wantOlder;
  const read = (offset, limit) => call(resource, { offset, limit });
  // Global history is in insertion order. Read the recent end first and
  // keep absolute offsets for older rows, independent of arriving messages.
  let offset = Math.max(first ?? 0, end - pageSize);
  let page = await read(offset, pageSize);
  if (version !== current) return;
  const restart = first === null || page.total < end;
  if (restart) {
    const tail = Math.max(0, page.total - pageSize);
    if (tail !== offset) {
      offset = tail;
      page = await read(offset, pageSize);
      if (version !== current) return;
    }
  }

  const start = restart ? offset : first;
  const ranges = [{ offset, items: page.items }];
  let next = offset + page.items.length;
  const total = page.total;
  while (next < total) {
    page = await read(next, Math.min(pageSize, total - next));
    if (version !== current) return;
    if (!page.items.length) break;
    ranges.push({ offset: next, items: page.items });
    next += page.items.length;
  }

  // Older runs and tool records can change while the user reads them.
  const visible = start + firstVisibleIndex(list, viewport);
  if (!restart && visible < offset) {
    const visiblePage = await read(visible, Math.min(pageSize, offset - visible));
    if (version !== current) return;
    ranges.push({ offset: visible, items: visiblePage.items });
  }
  let older = [];
  if (!restart && extend && start > 0) {
    const count = Math.min(pageSize, start);
    older = (await read(start - count, count)).items;
    if (version !== current) return;
  }

  updateScrollList(list, () => {
    if (restart || end === 0 && next > 0) list.replaceChildren();
    if (!next && !list.children.length) {
      const empty = {
        messages: ["与 Furica 开始对话", "在下方输入或说出你想做的事。"],
        runs: ["还没有 Agent 调用", "Furica 委托 Agent 执行任务后，调用记录会显示在这里。"],
        "tool-calls": ["还没有工具调用", "Furica 或 Agent 调用工具后，记录会显示在这里。"],
      };
      emptyRecords(...empty[resource]);
    }
    for (const range of ranges) {
      range.items.forEach((record, i) => {
        const old = list.children[range.offset + i - start];
        const snapshot = JSON.stringify(record);
        if (old?.recordSnapshot === snapshot) return;
        const node = renderRecord(resource, record, old);
        node.recordSnapshot = snapshot;
        if (!old) list.append(node);
        else if (old !== node) old.replaceWith(node);
      });
    }
    if (older.length) {
      list.prepend(...older.map(record => {
        const node = renderRecord(resource, record);
        node.recordSnapshot = JSON.stringify(record);
        return node;
      }));
    }
    removeReplies(settled);
  }, true, viewport);
  first = start - older.length; end = next;
  if (extend) wantOlder = false;
  if (restart) viewport.scrollTop = viewport.scrollHeight;
  updateLatestControl();
}
