// Minimal DOM builder. Text goes through textContent only (never innerHTML).

type Child = Node | string | null | undefined | false;
type Attrs = Record<string, string | number | boolean | EventListener | undefined>;

export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs: Attrs = {},
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    // ARIA states are enumerated strings: "false" is meaningful, absence is not.
    if (k.startsWith("aria-") && typeof v === "boolean") {
      el.setAttribute(k, String(v));
      continue;
    }
    if (v === undefined || v === false) continue;
    if (k.startsWith("on") && typeof v === "function") {
      el.addEventListener(k.slice(2).toLowerCase(), v as EventListener);
    } else if (k === "class") {
      el.className = String(v);
    } else {
      el.setAttribute(k, v === true ? "" : String(v));
    }
  }
  if (el instanceof HTMLButtonElement) mouseOnly(el);
  for (const c of children) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c);
  }
  return el;
}

/**
 * Buttons are mouse-only: never reachable with Tab and never focused by a click, so
 * Space/Enter (Space is the pan key in the viewer) can never press a button by accident.
 */
function mouseOnly(el: HTMLButtonElement): void {
  el.tabIndex = -1;
  // a click would otherwise focus the button, and the next Space would press it again
  el.addEventListener("mousedown", (e) => e.preventDefault());
  const swallow = (e: KeyboardEvent) => {
    if (e.key === " " || e.key === "Enter" || e.code === "Space") e.preventDefault();
  };
  el.addEventListener("keydown", swallow);
  el.addEventListener("keyup", swallow);
}

export function clear(el: Element): void {
  el.replaceChildren();
}
