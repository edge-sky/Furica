import { messageBubble, textElement } from "../infrastructure/dom.js";
import { takeRecordedReply } from "./live-replies.js";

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

function appendProse(body, text) {
  // Recognize complete fenced code blocks. All content is inserted as literal DOM text.
  const fence = /^(`{3,}|~{3,})([^\r\n]*)(\r?\n|$)/gm;
  let offset = 0, opening;
  for (const marker of text.matchAll(fence)) {
    if (!opening) {
      opening = marker;
      continue;
    }
    if (marker[1][0] !== opening[1][0] || marker[1].length < opening[1].length || marker[2].trim()) continue;
    const prose = text.slice(offset, opening.index).trim();
    if (prose) body.append(textElement("p", prose, "detail-text"));
    const block = textElement("pre", undefined, "message-code");
    block.setAttribute("tabindex", "0");
    block.setAttribute("aria-label", "代码块");
    const code = text.slice(opening.index + opening[0].length, marker.index);
    block.append(textElement("code", code.replace(/\r?\n$/, "")));
    body.append(block);
    offset = marker.index + marker[0].length;
    opening = undefined;
  }
  const tail = offset ? text.slice(offset).replace(/^(?:\r?\n)+/, "") : text;
  if (!body.children.length) body.textContent = tail;
  else if (tail) body.append(textElement("p", tail, "detail-text"));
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
  const body = bubble.children[1];
  body.replaceChildren();
  if (role === "assistant" && record.state !== "Streaming") appendProse(body, text);
  else body.textContent = text;
  return bubble;
}
