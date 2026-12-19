export const $ = (id) => document.getElementById(id);

export function textElement(tag, text, className) {
  const element = document.createElement(tag);
  if (text !== undefined) element.textContent = text;
  if (className) element.className = className;
  return element;
}

export function messageBubble(role, text = "") {
  const message = document.createElement("article");
  message.className = "message";
  message.dataset.role = role;
  const sender = document.createElement("small");
  sender.className = "message-meta";
  const body = document.createElement("div");
  body.className = "message-body";
  body.textContent = text;
  message.append(sender, body);
  return message;
}
