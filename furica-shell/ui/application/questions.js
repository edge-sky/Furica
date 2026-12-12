import { call } from "../infrastructure/orchestrator.js";
import { $, textElement } from "../infrastructure/dom.js";

let revision = 0;
const cards = new Map();
const permissionLabels = {
  allow_once: "仅本次允许", allow_always: "始终允许",
  reject_once: "本次拒绝", reject_always: "始终拒绝",
};

function field(name, spec, required) {
  const label = textElement("label", spec.title || name);
  const choices = Array.isArray(spec.enum) ? spec.enum : spec.type === "boolean" ? [true, false] : null;
  const control = document.createElement(choices ? "select" : "input");
  control.required = required;
  if (choices) {
    const placeholder = textElement("option", "请选择");
    placeholder.value = "";
    control.append(placeholder);
    choices.forEach((value, index) => {
      const option = textElement("option", typeof value === "boolean" ? (value ? "是" : "否") : String(value));
      option.value = String(index);
      control.append(option);
    });
  } else if (["integer", "number"].includes(spec.type)) {
    control.type = "number";
    control.step = spec.type === "integer" ? "1" : "any";
    if (Number.isFinite(spec.minimum)) control.min = String(spec.minimum);
    if (Number.isFinite(spec.maximum)) control.max = String(spec.maximum);
  } else {
    control.type = "text";
    if (Number.isInteger(spec.maxLength) && spec.maxLength >= 0) control.maxLength = spec.maxLength;
    if (Number.isInteger(spec.minLength) && spec.minLength >= 0) control.minLength = spec.minLength;
  }
  if (spec.description) label.append(textElement("small", spec.description));
  label.append(control);
  return { label, read() {
    if (control.value === "") return [];
    const value = choices ? choices[Number(control.value)] : control.type === "number" ? Number(control.value) : control.value;
    return [[name, value]];
  } };
}

function card(question, fail) {
  const { id, run_id, kind } = question;
  const permission = kind.kind === "permission";
  const form = textElement("form", undefined, "agent-question");
  form.append(textElement("small", (permission ? "Agent 请求权限" : "Agent 需要补充信息") + " · " + run_id.slice(-8)));
  form.append(textElement("strong", permission ? kind.title : kind.message));
  if (permission && kind.summary) form.append(textElement("p", kind.summary));
  const actions = textElement("div", undefined, "toolbar");
  let sending = false;
  const send = async answer => {
    if (sending) return;
    sending = true;
    for (const button of actions.children) button.disabled = true;
    try {
      await call("answer_question", { run_id, question_id: id, answer });
    } catch (error) { fail(error); }
    finally {
      await refreshQuestions(fail).catch(fail);
      sending = false;
      for (const button of actions.children) button.disabled = false;
    }
  };
  function button(label, answer) {
    const button = textElement("button", label);
    button.type = "button";
    button.onclick = () => send(answer);
    actions.append(button);
  }
  if (permission) {
    form.onsubmit = event => event.preventDefault();
    for (const option of kind.options) {
      const label = permissionLabels[option.kind];
      button(label ? label + " · " + option.name : option.name, { action: "submit", content: option.id });
    }
  } else {
    const schema = kind.schema ?? {};
    const fields = Object.entries(schema.properties ?? {}).map(([name, spec]) =>
      field(name, spec, schema.required?.includes(name) ?? false));
    for (const item of fields) form.append(item.label);
    const submit = textElement("button", "提交答复", "primary");
    submit.type = "submit";
    actions.append(submit);
    form.onsubmit = event => {
      event.preventDefault();
      return send({ action: "submit", content: Object.fromEntries(fields.flatMap(item => item.read())) });
    };
    button("拒绝提供", { action: "decline" });
  }
  button("取消请求", { action: "cancel" });
  form.append(actions);
  return form;
}

// Reconcile live questions by both identifiers without discarding an in-progress form.
export async function refreshQuestions(fail) {
  const current = ++revision;
  const questions = await call("pending_questions") ?? [];
  if (current !== revision) return;
  const panel = $("agent-questions");
  const stale = new Set(cards.keys());
  for (const question of questions) {
    const key = question.run_id + "/" + question.id;
    stale.delete(key);
    if (cards.has(key)) continue;
    const node = card(question, fail);
    cards.set(key, node);
    panel.append(node);
  }
  for (const key of stale) {
    cards.get(key).remove();
    cards.delete(key);
  }
  panel.hidden = cards.size === 0;
}
