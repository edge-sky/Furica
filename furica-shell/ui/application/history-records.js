import { messageBubble, textElement } from "../infrastructure/dom.js";
import { takeRecordedReply } from "./live-replies.js";
import { renderMessageText } from "./message-text.js";

const messageStates = new Map([["Streaming", "生成中"], ["Interrupted", "已打断"]]);

function timestamp(value) {
  if (!Number.isFinite(value) || value <= 0) return;
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return;
  const hours = String(date.getHours()).padStart(2, "0");
  const minutes = String(date.getMinutes()).padStart(2, "0");
  const time = textElement("time", `${hours}:${minutes}`);
  time.setAttribute("datetime", date.toISOString());
  return time;
}

function partText(part) {
  if (typeof part?.text === "string") return part.text;
  if (typeof part?.Text === "string") return part.Text;
}

// Readable prose only. Tool calls, reasoning and execution records stay out of the thread.
function readableText(content) {
  if (typeof content?.text === "string") return content.text;
  if (!Array.isArray(content?.parts)) return "";
  const join = content.kind === "assistant" ? "" : "\n";
  return content.parts.map(partText).filter((text) => text !== undefined).join(join);
}

function silent(old) {
  if (old?.className === "message message-silent") return old;
  const node = textElement("article", undefined, "message message-silent");
  node.setAttribute("aria-hidden", "true");
  return node;
}

export function renderRecord(record, old) {
  const role = typeof record.role === "string" ? record.role.toLowerCase() : "";
  const text = readableText(record.content ?? {});
  const live = role === "assistant" ? takeRecordedReply(record) : undefined;
  if (!text) return silent(old);
  const stateLabel = messageStates.get(record.state);
  const bubble = old?.dataset.role === role ? old : live ?? messageBubble(role, "");
  const sender = bubble.children[0];
  sender.className = "message-meta";
  sender.replaceChildren();
  if (stateLabel) sender.dataset.state = stateLabel;
  else delete sender.dataset.state;
  const time = timestamp(record.created_at_ms);
  if (time) sender.append(time);
  renderMessageText(bubble.children[1], text);
  return bubble;
}
