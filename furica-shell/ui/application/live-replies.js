import { $, messageBubble } from "../infrastructure/dom.js";
import { renderMessageText } from "./message-text.js";

const pending = new Map(), recorded = new Set();

export function appendReply(event) {
  if (!event.task_id) return;
  const key = event.stream_id ?? `${event.task_id}:${event.generation ?? 0}`;
  if (recorded.has(key)) return;
  const viewport = $("record-scroll");
  const atEnd = viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop <= 40;
  let reply = pending.get(key);
  if (!reply) {
    reply = { task: event.task_id, source: "", node: messageBubble("assistant", "") };
    pending.set(key, reply);
    $("pending-replies").append(reply.node);
  }
  const chunk = typeof event.text === "string" ? event.text : "";
  // Markdown is rendered from this source. The DOM text is not appended back.
  reply.source = event.snapshot || event.final_chunk ? chunk : reply.source + chunk;
  const generating = !event.final_chunk;
  const sender = reply.node.children[0];
  if (generating) sender.dataset.state = "生成中";
  else delete sender.dataset.state;
  renderMessageText(reply.node.children[1], reply.source);
  if (atEnd && !viewport.sendingRow) viewport.scrollTop = viewport.scrollHeight;
}

export function takeRecordedReply(record) {
  if (record.role !== "Assistant" || !record.source_message_id) return;
  const key = record.source_message_id;
  // A history read can beat the last event to the WebView.
  recorded.add(key);
  const reply = pending.get(key);
  if (reply) {
    pending.delete(key);
    reply.node.remove();
    return reply.node;
  }
}

export function finishReply(task) {
  for (const reply of pending.values()) if (reply.task === task) reply.finished = true;
}

export function hasGeneratingReply() {
  for (const reply of pending.values()) {
    if (!reply.finished && reply.node.children[0]?.dataset?.state === "生成中") return true;
  }
  return false;
}

// Only retire terminal previews after a successful history read started after
// the terminal event. This also handles a skipped event or a closed view.
export function finishedReplies() {
  return Array.from(pending.entries()).filter(([, reply]) => reply.finished);
}

export function removeReplies(entries) {
  for (const [key, reply] of entries) {
    if (pending.get(key) !== reply) continue;
    reply.node.remove();
    pending.delete(key);
  }
}

export function clearReplies() {
  for (const reply of pending.values()) reply.node.remove();
  pending.clear(); recorded.clear();
}
