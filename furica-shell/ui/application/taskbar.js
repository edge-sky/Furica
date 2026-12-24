import { $ } from "../infrastructure/dom.js";

const ENTRIES = [
  { id: "attention-entry", triggerId: "attention-trigger" },
  { id: "tasks-entry", triggerId: "tasks-trigger" },
];

let openId = null;
let hoveredId = null;
let suppressFocusOpen = false;
let touchFocusEntry = null;
let lastPointerType = "";
let hooks = {};

export function containsNode(root, target) {
  for (let node = target; node; node = node.parentNode) {
    if (node === root) return true;
  }
  return false;
}

function listen(element, type, handler) {
  if (typeof element.addEventListener === "function") {
    element.addEventListener(type, handler);
  } else {
    element[`on${type}`] = handler;
  }
}

function setOpen(nextId, { blurClosed = false } = {}) {
  const previous = openId;
  openId = nextId;
  for (const spec of ENTRIES) {
    const active = spec.id === openId;
    $(spec.id).dataset.open = String(active);
    $(spec.triggerId).setAttribute("aria-expanded", String(active));
  }
  if (previous && previous !== openId) {
    if (blurClosed) {
      const active = document.activeElement;
      if (active && containsNode($(previous), active)) active.blur?.();
    }
    hooks.onClose?.(previous);
  }
}

export function closeTaskbar() {
  hoveredId = null;
  touchFocusEntry = null;
  setOpen(null, { blurClosed: true });
}

export function isTaskbarEntryOpen(entryId) {
  return openId === entryId;
}

function handleEscape(event) {
  if (event.key !== "Escape" || !openId) return;
  event.preventDefault();
  const currentId = openId;
  const spec = ENTRIES.find((item) => item.id === currentId);
  const hadFocus = Boolean(spec && containsNode($(spec.id), document.activeElement));
  hoveredId = null;
  touchFocusEntry = null;
  setOpen(null);
  if (hadFocus && spec) {
    suppressFocusOpen = true;
    try {
      $(spec.triggerId).focus();
    } finally {
      suppressFocusOpen = false;
    }
  }
}

export function initTaskbar(options = {}) {
  hooks = options;
  for (const spec of ENTRIES) {
    const entry = $(spec.id);
    const trigger = $(spec.triggerId);
    entry.onpointerenter = (event) => {
      if (event?.pointerType === "touch") return;
      hoveredId = spec.id;
      setOpen(spec.id, { blurClosed: true });
    };
    entry.onpointerleave = (event) => {
      if (event?.pointerType === "touch") return;
      if (hoveredId === spec.id) hoveredId = null;
      if (openId === spec.id) setOpen(null, { blurClosed: true });
    };
    listen(entry, "focusin", () => {
      if (suppressFocusOpen) return;
      // On touch tap, pointerdown fires before focusin and click; let onclick own the toggle.
      if (touchFocusEntry === spec.id) return;
      setOpen(spec.id);
    });
    listen(entry, "focusout", (event) => {
      if (openId !== spec.id) return;
      const next = event?.relatedTarget ?? null;
      if (containsNode(entry, next)) return;
      if (hoveredId === spec.id) return;
      if (!next && hooks.isBusy?.(spec.id)) return;
      setOpen(null);
    });
    trigger.onpointerdown = (event) => {
      lastPointerType = event?.pointerType ?? "";
      if (lastPointerType === "touch") touchFocusEntry = spec.id;
    };
    trigger.onpointercancel = () => {
      if (touchFocusEntry === spec.id) touchFocusEntry = null;
      lastPointerType = "";
    };
    trigger.onclick = (event) => {
      const pointerType = lastPointerType;
      const wasTouch = pointerType === "touch" || touchFocusEntry === spec.id;
      lastPointerType = "";
      if (touchFocusEntry === spec.id) touchFocusEntry = null;
      const isKeyboard = !pointerType && event?.detail === 0;
      if (wasTouch || isKeyboard) {
        setOpen(openId === spec.id ? null : spec.id, { blurClosed: wasTouch });
      } else {
        setOpen(spec.id, { blurClosed: true });
      }
    };
  }
  $("taskbar").onkeydown = handleEscape;
  document.addEventListener("keydown", handleEscape);
  document.addEventListener("pointermove", (event) => {
    if (!hoveredId || event?.pointerType === "touch") return;
    if (!containsNode($(hoveredId), event?.target)) {
      const left = hoveredId;
      hoveredId = null;
      if (openId === left) setOpen(null, { blurClosed: true });
    }
  });
  document.addEventListener("pointerdown", (event) => {
    if (!containsNode($("taskbar"), event?.target)) {
      touchFocusEntry = null;
      if (openId) {
        hoveredId = null;
        setOpen(null, { blurClosed: true });
      }
    }
  });
  setOpen(null);
}
