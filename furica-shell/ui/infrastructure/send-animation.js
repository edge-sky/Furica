import { $ } from "./dom.js";

// Reserve the final row while its bubble travels outside the scroll viewport.
export function animateSend(viewport, row, origin) {
  if (!window.requestAnimationFrame || window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
    viewport.scrollTop = viewport.scrollHeight;
    return;
  }

  const body = row.children[1];
  const bubble = body.getBoundingClientRect(), slot = row.getBoundingClientRect();
  const bottomGap = slot.bottom - bubble.bottom;
  const padding = parseFloat(getComputedStyle(viewport).paddingBottom);
  const start = viewport.scrollTop, started = performance.now();
  // The first message moves the centered composer to the foot of the page.
  const shift = origin.bottom - $("input").getBoundingClientRect().bottom;
  const slide = shift < -1 && $("composer").animate(
    [{ transform: `translateY(${shift}px)` }, { transform: "none" }],
    { duration: 360, easing: "cubic-bezier(.22,.7,.25,1)" },
  );
  row.style.height = `${slot.height}px`;
  body.style.width = `${bubble.width}px`;
  row.dataset.rising = "true";
  viewport.sendingRow = row;

  function frame(now) {
    const t = Math.min(1, Math.max(0, (now - started) / 440));
    // Use the same ease-out quart for both axes and the conversation scroll.
    const progress = 1 - (1 - t) ** 4;
    const target = row.getBoundingClientRect(), bounds = viewport.getBoundingClientRect();
    // A second send takes over scrolling. Both bubbles still track their own rows.
    if (viewport.sendingRow === row && target.height) {
      const end = Math.max(0, viewport.scrollHeight - viewport.clientHeight);
      viewport.scrollTop = start + (end - start) * progress;
    }
    if (t === 1 || !target.height) {
      if (slide && !target.height) slide.cancel();
      if (viewport.sendingRow === row) delete viewport.sendingRow;
      delete row.dataset.rising;
      row.style.height = body.style.width = body.style.transform = body.style.clipPath = "";
      return;
    }

    const x = (origin.left - 14) * (1 - progress) + (target.right - bubble.width) * progress;
    const landing = Math.min(target.bottom, bounds.bottom - padding) - bottomGap;
    const lift = 6 * Math.sin(Math.PI * t) ** 2;
    const bottom = (origin.bottom + 6) * (1 - progress) + landing * progress - lift;
    const scale = 0.94 + 0.06 * progress;
    body.style.transform = `translate3d(${x}px, ${bottom - bubble.height}px, 0) scale(${scale})`;
    // Reveal wrapped lines above the draft without painting over the header.
    const visible = (origin.height + 14) * (1 - progress) + Math.min(bubble.height, bounds.height) * progress;
    const crop = bubble.height - Math.min(visible, (bottom - bounds.top) / scale);
    body.style.clipPath = crop > 0 ? `inset(${crop}px 0 0 round 20px)` : "";
    window.requestAnimationFrame(frame);
  }
  frame(started);
}
