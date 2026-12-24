import { textElement } from "../infrastructure/dom.js";

const fencePattern = /^(`{3,}|~{3,})([^\r\n]*)(\r?\n|$)/gm;
const headingPattern = /^(#{1,6})[ \t]+(.+?)\s*$/;
const listItemPattern = /^(\s*)([-+*]|\d+[.)])[ \t]+(.*)$/;

function safeUrl(value) {
  const url = value.trim();
  if (!/^(https?:\/\/|mailto:)/i.test(url)) return;
  if (/[\u0000-\u001F\u007F\s]/.test(url)) return;
  let parsed;
  try { parsed = new URL(url); }
  catch { return; }
  const protocol = parsed.protocol.toLowerCase();
  if (protocol === "http:" || protocol === "https:") return parsed.href;
  if (protocol === "mailto:" && parsed.pathname.includes("@")) return parsed.href;
}

function splitFences(text) {
  const parts = [];
  let offset = 0, opening;
  for (const marker of text.matchAll(fencePattern)) {
    if (!opening) { opening = marker; continue; }
    if (marker[1][0] !== opening[1][0] || marker[1].length < opening[1].length || marker[2].trim()) continue;
    const prose = text.slice(offset, opening.index);
    if (prose) parts.push({ type: "text", text: prose });
    const code = text.slice(opening.index + opening[0].length, marker.index).replace(/\r?\n$/, "");
    parts.push({ type: "code", text: code });
    offset = marker.index + marker[0].length;
    opening = undefined;
  }
  if (opening) {
    const prose = text.slice(offset, opening.index);
    if (prose) parts.push({ type: "text", text: prose });
    // Keep an unclosed fence, and every marker inside it, out of inline parsing.
    parts.push({ type: "literal", text: text.slice(opening.index), leading: prose.match(/\s*$/)?.[0] ?? "" });
    return parts;
  }
  const tail = text.slice(offset);
  if (tail) parts.push({ type: "text", text: tail });
  return parts;
}

function tableCells(line) {
  if (!line?.includes("|")) return;
  const row = line.trim();
  const cells = [];
  let start = 0;
  for (let index = 0; index < row.length; index += 1) {
    if (row[index] === "\\") { index += 1; continue; }
    const code = readCode(row, index);
    if (code) { index = code.next - 1; continue; }
    if (row[index] !== "|") continue;
    if (index > 0) cells.push(row.slice(start, index));
    start = index + 1;
  }
  if (!start) return;
  if (start < row.length) cells.push(row.slice(start));
  return cells.map(cell => cell.trim().replaceAll("\\|", "|"));
}

function readTable(lines, index) {
  const delimiters = tableCells(lines[index + 1]);
  if (!delimiters?.length || !delimiters.every(cell => /^:?-+:?$/.test(cell))) return;
  const header = tableCells(lines[index]);
  if (header?.length !== delimiters.length) return;
  const alignments = delimiters.map(cell => {
    if (!cell.endsWith(":")) return "left";
    return cell.startsWith(":") ? "center" : "right";
  });
  const rows = [];
  for (let cursor = index + 2; cursor < lines.length; cursor += 1) {
    const line = lines[cursor];
    if (line.startsWith(">") || headingPattern.test(line) || listItemPattern.test(line)) break;
    const cells = tableCells(line);
    if (!cells) break;
    rows.push(cells);
  }
  return { type: "table", header, alignments, rows };
}

function parseBlocks(text) {
  const lines = text.split(/\r?\n/);
  const blocks = [];
  let paragraph = [];
  const flush = () => {
    if (!paragraph.length) return;
    const value = paragraph.join("\n").trim();
    paragraph = [];
    if (value) blocks.push({ type: "paragraph", text: value });
  };
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index];
    if (!line.trim()) { flush(); continue; }
    const heading = headingPattern.exec(line);
    if (heading) {
      flush();
      blocks.push({ type: "heading", level: heading[1].length, text: heading[2].trim() });
      continue;
    }
    if (/^ {0,3}([-*_])\1{2,}[ \t]*$/.test(line)) { flush(); blocks.push({ type: "rule" }); continue; }
    const item = listItemPattern.exec(line);
    if (item) {
      flush();
      const ordered = /\d/.test(item[2]);
      const items = [item[3]];
      const start = ordered ? Number.parseInt(item[2], 10) : undefined;
      while (index + 1 < lines.length) {
        const next = listItemPattern.exec(lines[index + 1]);
        if (!next || /\d/.test(next[2]) !== ordered) break;
        index += 1;
        items.push(next[3]);
      }
      blocks.push({ type: "list", ordered, start, items });
      continue;
    }
    if (line.startsWith(">")) {
      flush();
      const quote = [line.replace(/^>\s?/, "")];
      while (index + 1 < lines.length && lines[index + 1].startsWith(">")) {
        index += 1;
        quote.push(lines[index].replace(/^>\s?/, ""));
      }
      blocks.push({ type: "quote", text: quote.join("\n").trim() });
      continue;
    }
    const table = readTable(lines, index);
    if (table) {
      flush();
      blocks.push(table);
      index += 1 + table.rows.length;
      continue;
    }
    paragraph.push(line);
  }
  flush();
  return blocks;
}

function readCode(text, index) {
  if (text[index] !== "`") return;
  let size = 0;
  while (text[index + size] === "`") size += 1;
  const token = "`".repeat(size);
  const end = text.indexOf(token, index + size);
  if (end < 0) return;
  let content = text.slice(index + size, end);
  if (size > 1 && content.startsWith(" ") && content.endsWith(" ") && content.trim()) content = content.slice(1, -1);
  return { text: content, next: end + size };
}

function readLink(text, index) {
  if (text[index] !== "[") return;
  let labelEnd = -1;
  for (let cursor = index + 1; cursor < text.length; cursor += 1) {
    if (text[cursor] === "\\") { cursor += 1; continue; }
    if (text[cursor] === "[") return;
    if (text[cursor] === "]") { labelEnd = cursor; break; }
  }
  if (labelEnd < 0 || text[labelEnd + 1] !== "(") return;
  let depth = 1, urlEnd = -1;
  for (let cursor = labelEnd + 2; cursor < text.length; cursor += 1) {
    if (text[cursor] === "(") depth += 1;
    else if (text[cursor] === ")") depth -= 1;
    if (depth === 0) { urlEnd = cursor; break; }
  }
  if (urlEnd < 0) return;
  const label = text.slice(index + 1, labelEnd);
  const url = text.slice(labelEnd + 2, urlEnd).trim();
  if (!label || !url || /\s/.test(url)) return;
  return { label, url, raw: text.slice(index, urlEnd + 1), next: urlEnd + 1 };
}

function readWrapped(text, index, token) {
  if (!text.startsWith(token, index)) return;
  const end = text.indexOf(token, index + token.length);
  if (end < 0) return;
  const content = text.slice(index + token.length, end);
  if (!content || /\s/.test(content[0]) || /\s/.test(content[content.length - 1]) || content.includes("\n\n")) return;
  return { content, next: end + token.length };
}

function readEmphasis(text, index) {
  const marker = text[index];
  if (marker !== "*" && marker !== "_") return;
  let available = 0;
  while (text[index + available] === marker) available += 1;
  const word = (char) => /[\p{L}\p{N}_]/u.test(char ?? "");
  for (let size = Math.min(available, 3); size >= 1; size -= 1) {
    const token = marker.repeat(size);
    const start = index + size;
    const end = text.indexOf(token, start);
    if (end < 0) continue;
    const content = text.slice(start, end);
    if (!content || /\s/.test(content[0]) || /\s/.test(content[content.length - 1]) || content.includes("\n\n")) continue;
    if (marker === "_" && (word(text[index - 1]) || word(text[end + size]))) continue;
    return { count: size, content, next: end + size };
  }
}

function parseInline(text) {
  const nodes = [];
  let buffer = "";
  const flush = () => { if (buffer) { nodes.push({ type: "text", text: buffer }); buffer = ""; } };
  for (let index = 0; index < text.length;) {
    const next = text[index + 1];
    if (text[index] === "\\" && next && /[\\`*_{}[\]()#+\-.!~]/.test(next)) {
      buffer += next;
      index += 2;
      continue;
    }
    const code = readCode(text, index);
    if (code) { flush(); nodes.push({ type: "code", text: code.text }); index = code.next; continue; }
    const link = readLink(text, index);
    if (link) {
      flush();
      const href = safeUrl(link.url);
      if (href) nodes.push({ type: "link", href, children: parseInline(link.label) });
      else nodes.push({ type: "text", text: link.raw });
      index = link.next;
      continue;
    }
    const strike = readWrapped(text, index, "~~");
    if (strike) { flush(); nodes.push({ type: "strike", children: parseInline(strike.content) }); index = strike.next; continue; }
    const emphasis = readEmphasis(text, index);
    if (emphasis) {
      flush();
      const children = parseInline(emphasis.content);
      const node = emphasis.count === 1 ? { type: "em", children } : { type: "strong", children };
      if (emphasis.count === 3) nodes.push({ type: "strong", children: [{ type: "em", children }] });
      else nodes.push(node);
      index = emphasis.next;
      continue;
    }
    buffer += text[index];
    index += 1;
  }
  flush();
  const merged = [];
  for (const node of nodes) {
    const last = merged[merged.length - 1];
    if (node.type === "text" && last?.type === "text") last.text += node.text;
    else merged.push(node);
  }
  return merged;
}

function renderInline(node) {
  if (node.type === "text") return document.createTextNode(node.text);
  if (node.type === "code") return textElement("code", node.text, "message-inline-code");
  const tag = node.type === "strong" ? "strong" : node.type === "em" ? "em" : node.type === "strike" ? "s" : "a";
  const element = document.createElement(tag);
  if (node.type === "link") {
    element.setAttribute("href", node.href);
    element.setAttribute("rel", "noopener noreferrer");
    element.onclick = (event) => event?.preventDefault();
  }
  const children = node.children ?? [];
  if (children.length === 1 && children[0].type === "text") element.textContent = children[0].text;
  else appendInlines(element, children);
  return element;
}

function appendInlines(parent, nodes) {
  for (const node of nodes) parent.append(renderInline(node));
}

function renderRich(tag, className, text) {
  const element = textElement(tag, undefined, className);
  const nodes = parseInline(text);
  if (nodes.length === 1 && nodes[0].type === "text") element.textContent = nodes[0].text;
  else appendInlines(element, nodes);
  return element;
}

function renderTable({ header, alignments, rows }) {
  const wrapper = textElement("div", undefined, "message-table");
  wrapper.setAttribute("tabindex", "0");
  wrapper.setAttribute("role", "region");
  wrapper.setAttribute("aria-label", "表格");
  const table = document.createElement("table");
  const head = document.createElement("thead");
  const body = document.createElement("tbody");
  const renderRow = (tag, cells) => {
    const row = document.createElement("tr");
    alignments.forEach((align, index) => {
      const cell = renderRich(tag, "", cells[index] ?? "");
      cell.dataset.align = align;
      if (tag === "th") cell.setAttribute("scope", "col");
      row.append(cell);
    });
    return row;
  };
  head.append(renderRow("th", header));
  for (const cells of rows) body.append(renderRow("td", cells));
  table.append(head, body);
  wrapper.append(table);
  return wrapper;
}

function renderBlock(block) {
  if (block.type === "table") return renderTable(block);
  if (block.type === "code") {
    const pre = textElement("pre", undefined, "message-code");
    pre.setAttribute("tabindex", "0");
    pre.setAttribute("aria-label", "代码块");
    pre.append(textElement("code", block.text));
    return pre;
  }
  if (block.type === "list") {
    const list = document.createElement(block.ordered ? "ol" : "ul");
    list.className = "message-list";
    if (block.ordered && block.start > 1) list.setAttribute("start", String(block.start));
    for (const item of block.items) list.append(renderRich("li", "", item));
    return list;
  }
  if (block.type === "heading") {
    const heading = renderRich("p", "message-heading", block.text);
    heading.dataset.level = String(block.level);
    return heading;
  }
  if (block.type === "quote") return renderRich("blockquote", "message-quote", block.text);
  if (block.type === "rule") {
    const rule = document.createElement("hr");
    rule.className = "message-rule";
    return rule;
  }
  return renderRich("p", "detail-text", block.text);
}

function isPlain(blocks, source) {
  if (blocks.length !== 1 || blocks[0].type !== "paragraph") return false;
  const nodes = parseInline(blocks[0].text);
  return nodes.length === 1 && nodes[0].type === "text" && nodes[0].text === source.trim();
}

function plainParagraphs(blocks) {
  return blocks.every((block) => {
    if (block.type !== "paragraph") return false;
    const nodes = parseInline(block.text);
    return nodes.length === 1 && nodes[0].type === "text" && nodes[0].text === block.text;
  });
}

function blocksFrom(parts) {
  return parts.flatMap((part) => part.type === "code" ? [part] : parseBlocks(part.text));
}

// Render a display tree from the original string. The string itself is not rewritten.
export function renderMessageText(body, text) {
  const source = typeof text === "string" ? text : "";
  body.replaceChildren();
  if (!source) return;
  const parts = splitFences(source);
  const literalAt = parts.findIndex((part) => part.type === "literal");
  if (literalAt >= 0) {
    const head = parts.slice(0, literalAt);
    const literal = parts[literalAt];
    const blocks = blocksFrom(head);
    // Plain prose plus an open fence stays one original string, matching interrupted text.
    if (!head.some((part) => part.type === "code") && plainParagraphs(blocks)) {
      body.textContent = source;
      return;
    }
    const inline = blocks.length === 1 && blocks[0].type === "paragraph";
    if (inline) appendInlines(body, parseInline(blocks[0].text));
    else for (const block of blocks) body.append(renderBlock(block));
    const tail = inline ? `${literal.leading}${literal.text}` : literal.text;
    body.append(document.createTextNode(tail));
    return;
  }
  const blocks = parts.length === 1 && parts[0].type === "text" ? parseBlocks(parts[0].text) : blocksFrom(parts);
  if (!blocks.length || isPlain(blocks, source)) { body.textContent = source; return; }
  if (blocks.length === 1 && blocks[0].type === "paragraph") { appendInlines(body, parseInline(blocks[0].text)); return; }
  for (const block of blocks) body.append(renderBlock(block));
}
