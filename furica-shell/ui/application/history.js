import { call } from "../infrastructure/orchestrator.js";
import { $ } from "../infrastructure/dom.js";
import { renderRecord } from "./history-records.js";
import { firstVisibleIndex, updateScrollList } from "../infrastructure/scroll-list.js";
import { animateSend } from "../infrastructure/send-animation.js";
import { finishedReplies, removeReplies } from "./live-replies.js";

const pageSize = 50;
const outgoing = new Map();
let first = null, end = 0, version = 0, wantOlder = false;
let quietOverlay = null;

const emptyGreeting = "你好，今天想做点什么？";

export function previewInput(text, origin) {
  const node = renderRecord({ role: "User", content: { text } });
  outgoing.set(node, text);
  $("pending-replies").append(node);
  animateSend($("record-scroll"), node, origin);
  updateLatestControl();
  return () => {
    // The journal can confirm the input before routing finishes.
    if (!outgoing.delete(node)) return false;
    node.remove();
    updateLatestControl();
    return true;
  };
}

function takeInput(record) {
  if (record.source !== "UserText" || record.role !== "User") return;
  for (const [node, text] of outgoing) {
    if (record.content?.text !== text) continue;
    outgoing.delete(node);
    return node;
  }
}

function conversationPlaceholder(title) {
  const empty = document.createElement("div"), heading = document.createElement("p");
  empty.className = "empty-conversation";
  heading.className = "greeting";
  heading.textContent = title;
  empty.append(heading);
  return empty;
}

function emptyRecords(title) {
  $("records").replaceChildren(conversationPlaceholder(title));
}

function rendered(record) {
  const node = renderRecord(record);
  node.recordSnapshot = JSON.stringify(record);
  return node;
}

function isReadableMessage(node) {
  const name = String(node.className ?? "");
  return name.split(/\s+/).includes("message") && !name.split(/\s+/).includes("message-silent");
}

// Silent rows stay in #records so absolute offsets remain aligned. The empty
// copy is a sibling, and it stays out of the way of a live reply.
function syncQuietOverlay(list) {
  const quiet = first === 0 && end > 0 && !$("pending-replies").children.length && ![...list.children].some(isReadableMessage);
  if (!quiet) {
    quietOverlay?.remove();
    quietOverlay = null;
    return;
  }
  if (quietOverlay?.parentNode) return;
  quietOverlay = conversationPlaceholder(emptyGreeting);
  $("history-view").append(quietOverlay);
}

export function resetRecords() {
  ++version;
  first = null; end = 0; wantOlder = false;
  quietOverlay?.remove();
  quietOverlay = null;
  $("records").replaceChildren();
  $("latest-record").hidden = true;
}

export function updateLatestControl() {
  const list = $("record-scroll");
  $("latest-record").hidden = !!list.sendingRow || list.scrollHeight - list.clientHeight - list.scrollTop <= 80;
}

export function requestOlderRecords() {
  const viewport = $("record-scroll");
  if (!first || wantOlder || viewport.sendingRow || viewport.scrollTop > 80) return false;
  wantOlder = true;
  return true;
}

export async function refreshRecords() {
  const current = version, list = $("records");
  const viewport = $("record-scroll"), settled = finishedReplies();
  const extend = wantOlder;
  const read = (offset, limit) => call("messages", { offset, limit });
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

  // Refresh the batch on screen. Message state can change while it is being read.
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
    if (!next && !list.children.length) emptyRecords(emptyGreeting);
    for (const range of ranges) {
      // One child per record, including rows without readable text, so offsets stay aligned.
      range.items.forEach((record, i) => {
        const old = list.children[range.offset + i - start];
        const snapshot = JSON.stringify(record);
        if (old?.recordSnapshot === snapshot) return;
        // Only newly appended rows can take over a preview, even for repeated text.
        const preview = range.offset + i >= end ? takeInput(record) : undefined;
        const node = renderRecord(record, old ?? preview);
        node.recordSnapshot = snapshot;
        if (!old) list.append(node);
        else if (old !== node) old.replaceWith(node);
      });
    }
    if (older.length) list.prepend(...older.map(rendered));
    removeReplies(settled);
  }, !viewport.sendingRow, viewport);
  first = start - older.length; end = next;
  if (extend) wantOlder = false;
  if (restart && !viewport.sendingRow) viewport.scrollTop = viewport.scrollHeight;
  await fillUntilScrollable(list, viewport, current);
  if (version !== current) return;
  syncQuietOverlay(list);
  updateLatestControl();
}

// Zero-height rows can use up a page while leaving nothing to scroll, which
// blocks the older-page request. Walk backward until the viewport can move
// or the journal start is on screen. A hidden or unmeasured viewport keeps
// ordinary paging; each step moves `first` and stops if a page does not advance.
async function fillUntilScrollable(list, viewport, current) {
  if (viewport.clientHeight <= 0) return;
  for (let guard = 0; first > 0 && viewport.scrollHeight - viewport.clientHeight <= 1; guard += 1) {
    if (guard >= 100 || version !== current) return;
    const count = Math.min(pageSize, first);
    const page = await call("messages", { offset: first - count, limit: count });
    if (version !== current) return;
    const items = page?.items ?? [];
    if (items.length !== count) return;
    updateScrollList(list, () => { list.prepend(...items.map(rendered)); }, true, viewport);
    first -= count;
  }
}
