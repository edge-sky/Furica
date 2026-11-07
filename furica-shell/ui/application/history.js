import { call } from "../infrastructure/orchestrator.js";
import { $ } from "../infrastructure/dom.js";

let selected = null, sessionOffset = 0, recordOffset = 0;
let sessionTotal = 0, recordTotal = 0, sessionVersion = 0, recordVersion = 0;
let sessionsSnapshot = "", recordsSnapshot = "";
const pageSize = 50;

export function historyTitle() {
  return selected ? `${selected.name}${selected.state === "Archived" ? "（已归档）" : ""}` : "对话";
}

function emptyRecords(title, description) {
  const empty = document.createElement("div"), heading = document.createElement("strong"), note = document.createElement("p");
  empty.className = "empty-conversation";
  heading.textContent = title; note.textContent = description;
  empty.append(heading, note); $("records").replaceChildren(empty);
}
export function resetRecords() { recordOffset = 0; ++recordVersion; }
export function selectHistory(session) { selected = session; resetRecords(); }
export function turnHistoryPage(type, delta) {
  if (type === "sessions") { sessionOffset = Math.max(0, sessionOffset + delta * pageSize); ++sessionVersion; }
  else { recordOffset = Math.max(0, recordOffset + delta * pageSize); ++recordVersion; }
}
export function historyControls(busy) {
  $("sessions-prev").disabled = busy || sessionOffset === 0;
  $("sessions-next").disabled = busy || sessionOffset + pageSize >= sessionTotal;
  $("records-prev").disabled = busy || recordOffset === 0;
  $("records-next").disabled = busy || recordOffset + pageSize >= recordTotal;
}

export async function refreshSessions(onSelect) {
  const version = ++sessionVersion;
  const page = await call("sessions", { offset: sessionOffset, limit: pageSize });
  if (version !== sessionVersion) return;
  sessionTotal = page.total;
  const current = page.items.find((session) => session.id === selected?.id);
  if (current) selected = current;
  const snapshot = JSON.stringify([page, selected?.id]);
  if (snapshot === sessionsSnapshot) return;
  sessionsSnapshot = snapshot;
  $("sessions-page").textContent = `${Math.min(sessionOffset + 1, page.total)}–${Math.min(sessionOffset + pageSize, page.total)} / ${page.total}`;
  $("sessions").replaceChildren();
  for (const session of page.items) {
    const button = document.createElement("button");
    button.textContent = session.name + (session.state === "Archived" ? "（已归档）" : "");
    button.setAttribute("aria-current", String(selected?.id === session.id));
    button.onclick = () => onSelect(session);
    $("sessions").append(button);
  }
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
  const version = ++recordVersion, session = selected?.id, offset = recordOffset;
  if (!session) {
    emptyRecords("从这里，继续对话", "发送一条消息开始，或打开话题历史，回看之前的对话。");
    $("records-pager").hidden = true;
    recordTotal = 0; recordsSnapshot = ""; $("records-page").textContent = "0–0 / 0";
    return;
  }
  const page = await call(resource, { session_id: session, offset, limit: pageSize });
  if (version !== recordVersion || session !== selected?.id || offset !== recordOffset) return;
  recordTotal = page.total;
  $("records-pager").hidden = page.total <= pageSize;
  const snapshot = JSON.stringify([session, resource, page]);
  if (snapshot === recordsSnapshot) return;
  recordsSnapshot = snapshot;
  $("records-page").textContent = `${Math.min(offset + 1, page.total)}–${Math.min(offset + pageSize, page.total)} / ${page.total}`;
  const scroll = $("records").scrollTop;
  const atEnd = $("records").scrollHeight - scroll - $("records").clientHeight < 40;
  $("records").replaceChildren();
  if (!page.items.length) emptyRecords("还没有记录", resource === "messages" ? "这个话题还没有对话消息。" : "这个话题下暂无此类记录。");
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
