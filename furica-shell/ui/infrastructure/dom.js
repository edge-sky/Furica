export const $ = (id) => document.getElementById(id);

export function textElement(tag, text, className) {
  const element = document.createElement(tag);
  if (text !== undefined) element.textContent = text;
  if (className) element.className = className;
  return element;
}

export function diagnostic(label, value) {
  const details = textElement("details", undefined, "diagnostic");
  const plain = typeof value === "string";
  details.append(textElement("summary", label), plain
    ? textElement("p", value, "detail-text")
    : textElement("pre", JSON.stringify(value, null, 2)));
  return details;
}

export function messageBubble(role, label, text) {
  const message = document.createElement("article");
  message.className = "message";
  message.dataset.role = role;
  const sender = document.createElement("small");
  sender.textContent = label;
  const body = document.createElement("div");
  body.className = "message-body";
  body.textContent = text;
  message.append(sender, body);
  return message;
}
