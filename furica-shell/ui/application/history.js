import { call } from "../infrastructure/orchestrator.js";
import { $ } from "../infrastructure/dom.js";

let recordOffset = 0, recordTotal = 0, recordVersion = 0;
let recordsSnapshot = "";
const pageSize = 50;

function emptyRecords(title, description) {
  const empty = document.createElement("div"), heading = document.createElement("strong"), note = document.createElement("p");
  empty.className = "empty-conversation";
  heading.textContent = title; note.textContent = description;
  empty.append(heading, note); $("records").replaceChildren(empty);
}
export function resetRecords() { recordOffset = 0; ++recordVersion; }
export function turnHistoryPage(delta) { recordOffset = Math.max(0, recordOffset + delta * pageSize); ++recordVersion; }
export function historyControls(busy) {
  $("records-prev").disabled = busy || recordOffset === 0;
  $("records-next").disabled = busy || recordOffset + pageSize >= recordTotal;
}

function contentText(content) {
  if (typeof content.text === "string") return content.text;
  if (Array.isArray(content.parts)) return content.parts.map((part) => {
    if (typeof part.text === "string") return part.text;
    if (typeof part.Text === "string") return part.Text;
    return JSON.stringify(part, null, 2);
  }).join("\n");
  return JSON.stringify(content, null, 2);
}

export async function refreshRecords(resource) {
  const version = ++recordVersion, offset = recordOffset;
  const page = await call(resource, { offset, limit: pageSize });
  if (version !== recordVersion || offset !== recordOffset) return;
  recordTotal = page.total;
  $("records-pager").hidden = page.total <= pageSize;
  const snapshot = JSON.stringify([resource, page]);
  if (snapshot === recordsSnapshot) return;
  recordsSnapshot = snapshot;
  $("records-page").textContent = `${Math.min(offset + 1, page.total)}–${Math.min(offset + pageSize, page.total)} / ${page.total}`;
  const scroll = $("records").scrollTop;
  const atEnd = $("records").scrollHeight - scroll - $("records").clientHeight < 40;
  $("records").replaceChildren();
  if (!page.items.length) emptyRecords("还没有记录", resource === "messages" ? "发送一条消息开始对话。" : "暂无此类记录。");
  for (const record of page.items) {
    const article = document.createElement("article");
    if (resource === "messages") {
      article.className = "message";
      article.dataset.role = record.role.toLowerCase();
      const label = document.createElement("small");
      const role = { user: "你", assistant: "Furica", system: "系统", tool: "工具" }[article.dataset.role] || record.role;
      const state = { Streaming: "生成中", Interrupted: "已打断" }[record.state];
      label.textContent = state ? `${role} · ${state}` : role;
      const content = document.createElement("div"); content.className = "message-body";
      content.textContent = contentText(record.content);
      article.append(label, content);
    } else { article.className = "record"; article.textContent = JSON.stringify(record, null, 2); }
    $("records").append(article);
  }
  $("records").scrollTop = atEnd ? $("records").scrollHeight : scroll;
}
