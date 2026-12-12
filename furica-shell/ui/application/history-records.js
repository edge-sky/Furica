import { manualName } from "../domain/configuration/acp-agents.js";
import { call } from "../infrastructure/orchestrator.js";
import { diagnostic, messageBubble, textElement } from "../infrastructure/dom.js";
import { takeRecordedReply } from "./live-replies.js";

const statusLabels = new Map(Object.entries({
  pending: "等待执行", prepared: "准备就绪", queued: "排队中", running: "执行中",
  in_progress: "执行中", completed: "已完成", failed: "失败", cancelled: "已取消", interrupted: "已打断",
}));
const senders = new Map([["user", "你"], ["assistant", "Furica"], ["system", "系统"], ["tool", "工具"]]);
const messageStates = new Map([["Streaming", "生成中"], ["Interrupted", "已打断"]]);
const dateFormat = new Intl.DateTimeFormat("zh-CN", { dateStyle: "medium", timeStyle: "short" });

function status(state) {
  if (!state) return "状态未知";
  return statusLabels.get(state.toLowerCase()) ?? state;
}

function timestamp(value) {
  if (!Number.isFinite(value) || value <= 0) return;
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return;
  const time = textElement("time", dateFormat.format(date));
  time.dateTime = date.toISOString();
  return time;
}

function messageDetails(content) {
  switch (content.kind) {
    case "tool_result": return diagnostic("工具结果", { tool_call_id: content.tool_call_id });
    case "model_tool_result": return diagnostic("工具返回内容", content.result ?? content);
    case "execution_context":
      if (content.blocks?.interrupted_speech) return diagnostic("语音播放已打断", content.blocks);
      if (content.blocks?.subtask_completed) return diagnostic("后台任务执行结果", content.blocks);
      return diagnostic("执行上下文", content.blocks ?? content);
    case "execution_update": return diagnostic("执行进展", content.blocks ?? content);
    default: return diagnostic("消息详情", content);
  }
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

function renderMessageContent(body, content, role, state) {
  if (typeof content.text === "string") {
    if (role === "assistant" && state !== "Streaming") appendProse(body, content.text);
    else body.textContent = content.text;
    return;
  }
  if (!Array.isArray(content.parts)) {
    body.append(messageDetails(content));
    return;
  }
  const textOf = part => typeof part?.text === "string" ? part.text : part?.Text;
  const isText = part => typeof textOf(part) === "string";
  const text = content.parts.filter(isText).map(textOf).join(content.kind === "assistant" ? "" : "\n");
  if (text) {
    if (role === "assistant" && state !== "Streaming") appendProse(body, text);
    else body.textContent = text;
  }
  for (const part of content.parts.filter(part => !isText(part))) {
    if (part?.ToolCall) body.append(diagnostic(`调用工具 · ${part.ToolCall.name || "未命名工具"}`, part.ToolCall));
    else if (typeof part?.ReasoningSummary === "string") body.append(diagnostic("推理摘要", part.ReasoningSummary));
    else body.append(diagnostic("消息详情", part));
  }
  if (!text && !body.children.length) body.textContent = "无文本内容";
}

function renderMessage(record, old) {
  const role = typeof record.role === "string" ? record.role.toLowerCase() : "";
  const label = [senders.get(role) ?? record.role ?? "消息", messageStates.get(record.state),
    ...(record.tags ?? []).map(tag => `#${tag}`)].filter(Boolean).join(" · ");
  const live = takeRecordedReply(record);
  const bubble = old?.dataset.role === role ? old : live ?? messageBubble(role, label, "");
  const sender = bubble.children[0];
  sender.textContent = label;
  const time = timestamp(record.created_at_ms);
  if (time) sender.append(time);
  const body = bubble.children[1];
  const expanded = expandedDetails(body);
  body.replaceChildren();
  renderMessageContent(body, record.content ?? {}, role, record.state);
  restoreDetails(body, expanded);
  return bubble;
}

function expandedDetails(parent) {
  return new Set(Array.from(parent.children).filter(node => node.open).map(node => node.children[0].textContent));
}

function restoreDetails(parent, expanded) {
  for (const node of parent.children) {
    if (node.className === "diagnostic" && expanded.has(node.children[0].textContent)) node.open = true;
  }
}

function agentUpdates(updates) {
  const entries = [];
  for (const update of updates) {
    const type = update?.sessionUpdate;
    const text = update?.content?.text;
    if (typeof text === "string" && ["agent_message_chunk", "user_message_chunk", "agent_thought_chunk", undefined].includes(type)) {
      const previous = entries.at(-1);
      if (type && previous?.type === type && previous.messageId === update.messageId) previous.text += text;
      else entries.push({ type, text, messageId: update.messageId });
    } else entries.push({ raw: update });
  }
  return entries.map(entry => {
    if ("raw" in entry) return diagnostic("Agent 事件详情", entry.raw);
    if (entry.type === "agent_thought_chunk") return diagnostic("Agent 推理摘要", entry.text);
    const line = textElement("div", undefined, "agent-message");
    if (entry.type) line.append(textElement("strong", entry.type === "user_message_chunk" ? "发给 Agent" : "Agent 回复"));
    line.append(textElement("p", entry.text, "detail-text"));
    return line;
  });
}

function agentHistory(record) {
  const button = textElement("button", "查看 Agent 详情");
  button.type = "button";
  button.setAttribute("aria-expanded", "false");
  const details = textElement("div", undefined, "agent-history");
  details.hidden = true;
  button.onclick = async () => {
    const opening = details.hidden;
    details.hidden = !opening;
    button.setAttribute("aria-expanded", String(opening));
    if (!opening) {
      details.replaceChildren();
      button.textContent = "查看 Agent 详情";
      return;
    }
    button.disabled = true;
    button.textContent = "正在读取…";
    try {
      const updates = await call("agent_history", { run_id: record.id });
      if (updates.length) details.replaceChildren(...agentUpdates(updates));
      else details.textContent = "Agent 未返回历史记录。";
    } catch (error) {
      details.textContent = `无法读取 Agent 历史。${error?.message ?? String(error)}`;
    } finally {
      button.textContent = "收起详情";
      button.disabled = false;
    }
  };
  return [button, details];
}

export function renderRecord(resource, record, old) {
  if (resource === "messages") return renderMessage(record, old);

  const article = old ?? textElement("article", undefined, "record");
  const run = resource === "runs";
  const title = run ? manualName(record.agent_id) || "未命名 Agent" : record.title || record.name || "未命名工具";
  const tags = run ? record.tags ?? [] : [];
  const heading = textElement("strong", [title, ...tags.map(tag => `#${tag}`)].join(" · "), "record-name");
  const metadata = textElement("p", undefined, "record-meta");
  const ended = run && record.state === "completed" && record.stop_reason === "end_turn";
  metadata.append(textElement("span", ended ? "轮次结束" : status(record.state), `record-status state-${record.state?.toLowerCase()}`));
  if (run && record.stop_reason) metadata.append(textElement("span", `停止原因 · ${record.stop_reason}`));
  const time = timestamp(record.updated_at_ms || record.created_at_ms);
  if (time) metadata.append(time);
  if (!run && record.title && record.name && record.title !== record.name) metadata.append(textElement("span", record.name));
  const expanded = expandedDetails(article);
  const fields = [];
  if (!run) {
    if (record.input != null) fields.push(diagnostic("输入参数", record.input));
    if (record.output != null) fields.push(diagnostic("工具输出", record.output));
  }
  fields.push(diagnostic("原始记录", record));
  const canReadHistory = run && record.sessionId && ["completed", "failed", "cancelled", "interrupted"].includes(record.state);
  const binding = canReadHistory ? JSON.stringify([record.id, record.sessionId]) : null;
  let history = [];
  if (binding) history = article.agentHistoryKey === binding ? article.agentHistory : agentHistory(record);
  article.agentHistoryKey = binding;
  article.agentHistory = history;
  const result = [];
  if (run && record.error) {
    result.push(textElement("strong", "调用错误", "run-error"),
      textElement("p", record.error, "detail-text run-error"));
  }
  if (run && record.agent_reply && record.agent_reply !== record.error) {
    result.push(textElement("strong", "Agent 返回原文", "run-reply-label"),
      textElement("p", record.agent_reply, "detail-text run-reply"));
  }
  article.replaceChildren(heading, metadata, ...result, ...history, ...fields);
  restoreDetails(article, expanded);
  return article;
}
