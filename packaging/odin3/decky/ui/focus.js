import {flushSync} from "react-dom";
import {requestWebKeyboard} from "../keyboard.js";
import {dirty, readOnly, toast, updateVisibility, visible} from "./runtime.js";

export const GamepadButton = Object.freeze({
  INVALID: 0, OK: 1, CANCEL: 2, SECONDARY: 3, OPTIONS: 4,
  BUMPER_LEFT: 5, BUMPER_RIGHT: 6, TRIGGER_LEFT: 7, TRIGGER_RIGHT: 8,
  DIR_UP: 9, DIR_DOWN: 10, DIR_LEFT: 11, DIR_RIGHT: 12, SELECT: 13, START: 14,
});
const buttonNames = {
  accept: "OK", back: "CANCEL", x: "SECONDARY", y: "OPTIONS",
  lb: "BUMPER_LEFT", rb: "BUMPER_RIGHT", lt: "TRIGGER_LEFT", rt: "TRIGGER_RIGHT",
  up: "DIR_UP", down: "DIR_DOWN", left: "DIR_LEFT", right: "DIR_RIGHT",
  start: "START", select: "SELECT",
};
export const padEvent = "aurora-gamepad";
const selector = "button,input,textarea,select,[tabindex],a[href],[role=button]";
const layers = [];
let editing, press, marked, virtualFocus = false;
const observed = new WeakSet();
const scope = () => layers.at(-1)?.node ?? document.querySelector(".plugin-content");
const usable = node => !!node?.isConnected && !node.closest("[hidden],[inert],[aria-hidden=true],:disabled,[aria-disabled=true]")
  && node.getClientRects().length > 0 && getComputedStyle(node).visibility === "visible";

// An offscreen WebKit page can have a DOM focus target without painting
// :focus. Keep one explicit gamepad target, including across inactive windows.
function mark(node, virtual = false) {
  if (marked === node) return;
  const previous = marked;
  const wasVirtual = virtualFocus;
  previous?.removeAttribute("data-decky-focus");
  marked = node;
  virtualFocus = virtual;
  node?.setAttribute("data-decky-focus", "");
  // Only supply gamepad callbacks when the window did not emit native focus.
  // Never synthesize text input, DOM blur commits or activation on navigation.
  if (wasVirtual && previous) previous.dispatchEvent(new FocusEvent("aurora-blur", {
    bubbles: true, relatedTarget: node,
  }));
  if (virtual && node) node.dispatchEvent(new FocusEvent("aurora-focus", {
    bubbles: true, relatedTarget: previous,
  }));
  dirty();
}
function currentFocus(root = scope()) {
  return marked && root?.contains(marked) && usable(marked) ? marked : document.activeElement;
}
export function focusWithin(element) {
  return !!element?.contains(currentFocus());
}
function observeFocus(root) {
  if (observed.has(root)) return;
  observed.add(root);
  root.addEventListener("focusin", event => {
    if (visible && scope() === root && usable(event.target)) mark(event.target);
  }, true);
}

function candidates(root) {
  if (!root) return [];
  return Array.from(root.querySelectorAll(selector)).filter(node =>
    node.tabIndex >= 0 && usable(node));
}
export function focus(node) {
  if (!visible || !node || !scope()?.contains(node) || !usable(node)) return false;
  const root = scope();
  observeFocus(root);
  const previous = marked;
  node.focus({preventScroll: true});
  // Respect a plugin that redirected focus in its own handler.
  if (marked !== previous && marked !== node) return false;
  if (!usable(node) || scope() !== root) return false;
  mark(node, true);
  node.scrollIntoView({block: "nearest", inline: "nearest"});
  return true;
}
export function takeFocus(root) {
  const items = candidates(root);
  const first = items.find(el => el.hasAttribute("data-decky-preferred")) ?? items[0];
  return focus(first ?? root?.querySelector("[data-decky-fallback]") ?? root);
}
// The host calls this after every route render, including after a plugin has
// already chosen an initial tab or target in its layout effects.
export function focusFirst() {
  if (!visible) return false;
  const root = scope();
  if (!root) return false;
  observeFocus(root);
  const active = currentFocus(root);
  if (active !== root && root.contains(active) && usable(active)) {
    mark(active);
    return true;
  }
  if (!root.hasAttribute("tabindex")) root.tabIndex = -1;
  return takeFocus(root);
}

// A panel can initially contain only loading text, or a refresh can disable
// the current control. Batch recovery per commit without a polling observer.
let recoveryPending = false;
export function scheduleFocus() {
  if (recoveryPending || !visible) return;
  recoveryPending = true;
  queueMicrotask(() => {
    recoveryPending = false;
    const root = scope();
    const active = currentFocus(root);
    if (root && (active === root || active === document.body || !usable(active))) focusFirst();
  });
}

// Only the top layer can receive input. Restore the opener, even for nested menus.
export function enterLayer(node, cancel, dismiss) {
  // A popup requested just before hide may only commit after the visibility change.
  if (!visible) {
    dismiss();
    return;
  }
  const layer = {node, cancel, dismiss, opener: currentFocus(), previous: scope()};
  editing = press = null;
  layers.push(layer);
  if (layer.previous) layer.previous.inert = true;
  focusFirst();
  return () => {
    const index = layers.indexOf(layer);
    if (index < 0) return;
    const next = layers[index + 1];
    layers.splice(index, 1);
    if (next) {
      next.previous = layer.previous;
      next.opener = layer.opener;
      return;
    }
    if (layer.previous) layer.previous.inert = false;
    editing = press = null;
    if (visible && !focus(layer.opener)) queueMicrotask(focusFirst);
  };
}

export function setView(value) {
  if (visible === !!value) return;
  updateVisibility(!!value);
  editing = press = null;
  if (!visible) {
    mark(null);
    for (const layer of layers.slice().reverse()) layer.dismiss();
  } else {
    queueMicrotask(focusFirst);
  }
}

export function requestKeyboard(node) {
  editing = null;
  if (!visible || readOnly || !scope()?.contains(node) || node.readOnly || !usable(node)) return;
  if (secret(node)) {
    toast("Password entry unavailable");
    return;
  }
  if (!focus(node)) return;
  if (secret(node) || node.readOnly || !usable(node)) return;
  editing = node;
  node.addEventListener("blur", discardEdit, {once: true});
  if (!requestWebKeyboard(node)) {
    editing = null;
    toast("Keyboard unavailable");
  }
}
function discardEdit(event) {
  if (editing === event.currentTarget) editing = null;
}
function secret(node) {
  return node.type === "password" || node.hasAttribute("data-decky-secret")
    || /password|one-time-code/i.test(node.autocomplete);
}

// Use the native setter so React's value tracker sees the edit as an input event.
function writeValue(node, value) {
  const prototype = node instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  Object.getOwnPropertyDescriptor(prototype, "value").set.call(node, value);
  node.dispatchEvent(new Event("input", {bubbles: true}));
  dirty();
}
export function clearInput(node) {
  if (!node || readOnly || node.readOnly || !visible || !usable(node) || !scope()?.contains(node)) return;
  editing = null;
  focus(node);
  writeValue(node, "");
}
export function change(text) {
  const node = editing;
  editing = null;
  if (!node || !visible || readOnly || node !== currentFocus() || !scope()?.contains(node)
    || !usable(node) || node.readOnly || secret(node) || typeof text !== "string") return;
  const value = node.maxLength >= 0 ? text.slice(0, node.maxLength) : text;
  // HTML limits count UTF-16 units. Avoid retaining half a supplementary glyph.
  writeValue(node, value.replace(/[\uD800-\uDBFF]$/, ""));
}

function dispatch(node, key) {
  if (!node || readOnly) return false;
  const event = new CustomEvent(padEvent, {
    bubbles: true, cancelable: true, detail: {key, button: GamepadButton[buttonNames[key]], is_repeat: false},
  });
  // The bridge can deliver several presses in one event loop turn. React must
  // commit each plugin callback before we inspect the next target or tab.
  const parent = node.parentNode;
  const previous = node.previousElementSibling;
  const handled = flushSync(() => !node.dispatchEvent(event));
  // In-place edit modes often disable the action and make its enclosing row
  // focusable. Switching back should re-enter that row, not jump to the top.
  if (node.isConnected && !usable(node)) {
    const row = node.parentElement?.closest('[tabindex="0"]');
    if (row && (document.activeElement === document.body || document.activeElement === node)) focus(row);
    return true;
  }
  if (node.tabIndex < 0 && node === document.activeElement && node.matches(".dfl-field")) {
    if (focus(candidates(node)[0])) return true;
  }
  if (handled || !node.isConnected || node !== currentFocus()) return true;
  if (parent !== node.parentNode || previous !== node.previousElementSibling) {
    focus(node);
    return true;
  }
  return false;
}
export function back() {
  if (!visible) return false;
  editing = null;
  const layer = layers.at(-1);
  const current = currentFocus();
  if (scope()?.contains(current) && dispatch(current, "back")) return true;
  if (!layer) return false;
  layer.cancel();
  return true;
}

// Compare facing edges first. Rows can contain controls of very different widths.
function neighbor(root, from, key) {
  const horizontal = key === "left" || key === "right";
  const positive = key === "right" || key === "down";
  const axis = horizontal ? ["left", "right", "top", "bottom"] : ["top", "bottom", "left", "right"];
  const [start, end, low, high] = axis;
  const a = from.getBoundingClientRect();
  let best, distance = Infinity;
  for (const node of candidates(root)) {
    if (node === from || node.contains(from) || from.contains(node)) continue;
    const b = node.getBoundingClientRect();
    const gap = positive ? b[start] - a[end] : a[start] - b[end];
    if (gap < -2) continue;
    const cross = Math.max(a[low] - b[high], b[low] - a[high], 0);
    if (horizontal && cross > 0) continue;
    const center = Math.abs(a[low] + a[high] - b[low] - b[high]) / 2;
    const score = gap + cross * 3 + center * 0.12;
    if (score < distance) {
      distance = score;
      best = node;
    }
  }
  return best;
}

function scroll(node, delta) {
  const root = scope();
  if (node === root) node = root.querySelector(".dfl-card") ?? root;
  for (let parent = node; parent && root?.contains(parent); parent = parent.parentElement) {
    if (parent.scrollHeight <= parent.clientHeight || !/auto|scroll/.test(getComputedStyle(parent).overflowY)) continue;
    const before = parent.scrollTop;
    parent.scrollTop += delta;
    if (parent.scrollTop !== before) {
      dirty();
      return;
    }
  }
}

export function move(key) {
  if (!visible) return;
  if (key === "back") return back();
  key = ({a: "accept", secondary: "x", options: "y"})[key] ?? key;
  if (!Object.hasOwn(buttonNames, key)) return;
  editing = null;
  const root = scope();
  if (!root) return;
  const current = currentFocus();
  if (!root.contains(current) || !usable(current)) return focusFirst();
  if (dispatch(current, key)) return;
  if (key === "accept") {
    if (!readOnly && current !== root) flushSync(() => current.click());
    return;
  }
  if (!["up", "down", "left", "right"].includes(key)) return;
  if (current.matches("input[type=range]") && (key === "left" || key === "right")) {
    if (!readOnly && !current.readOnly) {
      const before = current.value;
      if (key === "left") current.stepDown(); else current.stepUp();
      if (before !== current.value) current.dispatchEvent(new Event("input", {bubbles: true}));
    }
    return;
  }
  if (current === root && candidates(root).length) return focusFirst();
  if (!focus(neighbor(root, current, key)) && (key === "down" || key === "up")) {
    scroll(current, key === "down" ? 140 : -140);
  }
}

function rangeAt(node, x) {
  const rect = node.getBoundingClientRect();
  if (!rect.width) return;
  const min = Number(node.min || 0), max = Number(node.max || 100);
  const fraction = Math.min(1, Math.max(0, (x - rect.left) / rect.width));
  writeValue(node, min + fraction * (max - min));
}

export function pointer({x, y, kind, delta}) {
  if (!visible || !Number.isFinite(x) || !Number.isFinite(y)) return;
  const hit = document.elementFromPoint(x, y);
  const inside = hit && scope()?.contains(hit);
  if (kind === "wheel" || kind === "scroll") {
    if (inside && Number.isFinite(delta)) scroll(hit, delta);
    return;
  }
  if (readOnly) return;
  const target = inside ? hit.closest(selector) ?? hit : null;
  const send = (node, type, buttons) => node.dispatchEvent(new PointerEvent(type, {
    bubbles: true, cancelable: true, clientX: x, clientY: y, pointerId: 1,
    isPrimary: true, pointerType: "touch", buttons,
  }));
  if (kind === "down") {
    press = null;
    if (!target || !usable(target)) return;
    press = {hit, target, x, y};
    if (target.matches(selector)) focus(target);
    if (target.matches("input[type=range]")) rangeAt(target, x);
    send(hit, "pointerdown", 1);
    return;
  }
  if (kind === "move" && press) {
    if (Math.hypot(x - press.x, y - press.y) > 8) press.dragged = true;
    if (press.target.matches("input[type=range]")) rangeAt(press.target, x);
    send(press.hit, "pointermove", 1);
    return;
  }
  if (kind === "up" || kind === "cancel") {
    const start = press;
    press = null;
    if (!start) return;
    send(start.hit, kind === "up" ? "pointerup" : "pointercancel", 0);
    if (kind === "cancel" || start.dragged || start.target !== target) return;
  } else if (kind !== "click" && kind !== "tap") return;
  if (!target || !usable(target)) return;
  if (target.matches(selector)) focus(target);
  if (target.matches("input[type=range]")) {
    if (kind !== "up") rangeAt(target, x);
  } else {
    hit.dispatchEvent(new MouseEvent("click", {bubbles: true, cancelable: true, clientX: x, clientY: y}));
  }
  dirty();
}
