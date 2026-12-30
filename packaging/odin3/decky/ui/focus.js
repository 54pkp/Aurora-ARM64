import {flushSync} from "react-dom";
import {requestWebKeyboard} from "../keyboard.js";
import {commitControlledValue, resolveCommitTarget} from "./keyboard_input.js";
import {dirty, readOnly, toast, updateVisibility, visible} from "./runtime.js";

export const GamepadButton = Object.freeze({
  INVALID: 0, OK: 1, CANCEL: 2, SECONDARY: 3, OPTIONS: 4,
  BUMPER_LEFT: 5, BUMPER_RIGHT: 6, TRIGGER_LEFT: 7, TRIGGER_RIGHT: 8,
  DIR_UP: 9, DIR_DOWN: 10, DIR_LEFT: 11, DIR_RIGHT: 12, SELECT: 13, START: 14,
});
export const GamepadEvent = Object.freeze({
  GAMEPAD_BUTTON_DOWN: 0, GAMEPAD_BUTTON_UP: 1, GAMEPAD_DIRECTION: 2,
  FOCUS_CHANGED: 3, FOCUS_RING_CHANGED: 4,
});
const buttonNames = {
  accept: "OK", back: "CANCEL", x: "SECONDARY", y: "OPTIONS",
  lb: "BUMPER_LEFT", rb: "BUMPER_RIGHT", lt: "TRIGGER_LEFT", rt: "TRIGGER_RIGHT",
  up: "DIR_UP", down: "DIR_DOWN", left: "DIR_LEFT", right: "DIR_RIGHT",
  start: "START", select: "SELECT",
};
export const padEvent = "aurora-gamepad";
const binaryRoles = "[role=switch],[role=checkbox],[role=radio],[role=option]";
const selector = "button,input,textarea,select,[tabindex],a[href],[role=button],[role=tab]," + binaryRoles;
const layers = [];
let editing, press, marked, focusAttempt, virtualFocus = false;
const observed = new WeakSet();
let panelTarget, returning = false, suspended, pendingTarget;
const inRoute = () => globalThis.Router?.currentPath != null;
const scope = () => layers.at(-1)?.node ?? document.querySelector(".plugin-content");
const available = node => !!node?.isConnected && !node.closest("[hidden],[inert],[aria-hidden=true],:disabled,[aria-disabled=true]")
  && node.getClientRects().length > 0 && getComputedStyle(node).visibility === "visible";

// Off unless the native host explicitly enabled its local QA export. Never
// retain a DOM node in a packet, observe keystrokes, or read form field values.
let qaReporter = null, qaGeneration = 0, qaQueued = false, qaText, qaTab;
export function setQaFocusReporter(fn) {
  qaReporter = typeof fn === "function" ? fn : null;
  qaGeneration++; qaQueued = false; qaText = qaTab = undefined;
}
const qaPrivate = /(?:\b(?:account|profile|chat|message|username|email|contact|authentication|credential)\b)|账号|帳號|聊天|邮件|郵件|password|passphrase|passcode|(?:\bpin\b)|activation|product[-_ ]?key|one[-_ ]?time|secret|token|steam[-_ ]?guard|recovery[-_ ]?code|密码|口令|激活|验证码|密钥|парол|contrase[ñn]a|mot de passe/i;
const qaSensitive = "input[type=password],[data-private],[data-sensitive],[data-decky-secret]";
const qaExcluded = "input,textarea,select,[contenteditable],[data-private],[data-sensitive],[data-decky-secret],.dfl-description";
function sanitizeQaText(raw, limit) {
  if (!raw) return "";
  if (raw.length > 2048 || qaPrivate.test(raw) ||
      /(?:\S+@\S+|[a-z][a-z0-9+.-]*:\/\/|www\.|[A-Z0-9]{5}(?:-[A-Z0-9]{5}){2,}|(?:^|\s)\d{4,8}(?:\s|$))/i.test(raw)) return null;
  return [...raw.replace(/[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/g, " ").trim()].slice(0, limit).join("");
}
// Read only visible label text. Never descend into a form, private subtree,
// description, or nested field. An incomplete traversal is not an identity.
function visibleTextOf(el, limit) {
  if (!el || el.closest(qaExcluded) || !available(el)) return "";
  const stack = [el];
  let raw = "", count = 0;
  while (stack.length) {
    if (++count > 128) return null;
    const n = stack.pop();
    if (n.nodeType === 3) {
      raw += n.nodeValue ?? "";
      if (raw.length > 2048) return null;
    } else if (n.nodeType === 1 && !n.matches(qaExcluded) && available(n) &&
               (n === el || !n.matches(".dfl-field"))) {
      const kids = n.childNodes ?? n.children;
      if (kids.length + stack.length > 128 - count) return null;
      for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
    }
  }
  return sanitizeQaText(raw, limit);
}
function qaLabel(node, limit) {
  if (!node || !available(node) || node.closest(qaExcluded)) return null;
  const field = node.closest(".dfl-field");
  const isField = node === field && node.tabIndex >= 0;
  const role = node.getAttribute("role");
  if (!isField && !["BUTTON","A","LABEL"].includes(node.tagName) &&
      !["button","tab","menuitem","switch","checkbox","radio","slider","option"].includes(role)) return null;
  for (let p = node; p; p = p.parentElement) {
    for (const attr of ["aria-label","id","name","autocomplete","type"]) {
      if (qaPrivate.test(p.getAttribute?.(attr) ?? "")) return null;
    }
  }
  if (field?.querySelector(qaSensitive) ||
      (!isField && node.querySelector("input,textarea,select,[contenteditable]," + qaSensitive))) return null;
  let fieldLabel = "";
  if (field) {
    const labelEl = Array.from(field.querySelectorAll(".dfl-label")).find(el => el.closest(".dfl-field") === field);
    fieldLabel = visibleTextOf(labelEl, limit);
    if (isField || fieldLabel === null) return fieldLabel || null;
  }
  const aria = node.getAttribute("aria-label");
  const own = aria ? sanitizeQaText(aria, limit) : visibleTextOf(node, limit);
  if (own === null) return null; // a rejected label is not an icon-only action
  if (!fieldLabel || own === fieldLabel || own.startsWith(fieldLabel + " · ")) return own || null;
  if (own) return sanitizeQaText(fieldLabel + " · " + own, limit);
  const controls = candidates(field).filter(el => el.closest(".dfl-field") === field);
  const slot = controls.indexOf(node) + 1;
  return slot ? sanitizeQaText(fieldLabel + " · #" + slot, limit) : null;
}
export function reportQaFocus() {
  if (!qaReporter || qaQueued) return;
  const generation=qaGeneration; qaQueued=true;
  queueMicrotask(()=>{
    if (generation!==qaGeneration || !qaReporter) return;
    qaQueued=false;
    let text=null, tab=null;
    const root=visible ? scope() : null;
    if (root) {
      const active=currentFocus(root);
      if (active && root.contains(active)) text=qaLabel(active,120);
      const selected=Array.from(root.querySelectorAll("[role=tab]")).find(el=>el.getAttribute("aria-selected")==="true" && available(el));
      tab=qaLabel(selected,64);
    }
    if (qaText===text && qaTab===tab) return;
    qaText=text; qaTab=tab;
    try { qaReporter({activeText:text,activeTab:tab}); } catch {}
  });
}

// Explicitly opting out of pad focus still allows taps and focusable children.
const usable = node => available(node) && !node.hasAttribute("data-decky-no-pad");

// Per-visit bookmarks never retain a detached page, text or field value.
function describeTarget(node, root) {
  if (!node || node.tabIndex < 0 || !root?.contains(node)) return;
  const path = [];
  for (let el = node; el !== root; el = el.parentElement) {
    if (!el.parentElement) return;
    path.push(Array.prototype.indexOf.call(el.parentElement.children, el));
  }
  return {path: path.reverse(), id: node.getAttribute("id"), tag: node.tagName, role: node.getAttribute("role")};
}
function rememberPanelTarget(node) {
  if (!node || node.tabIndex < 0 || layers.length || returning || inRoute()) return;
  panelTarget = describeTarget(node, scope());
}
export function captureRouteFocus() {
  if (!visible) return pendingTarget ?? suspended?.target;
  const root = document.querySelector(".plugin-content");
  return describeTarget(layers[0]?.opener ?? currentFocus(root), root);
}
export function prepareRouteFocus(target) {
  suspended = null;
  pendingTarget = target;
  if (inRoute()) returning = true;
}

function pendingFocus() {
  return layers.length ? layers.at(-1).pending : pendingTarget;
}

function restorePanelTarget(root) {
  const layer = layers.at(-1);
  if (layer) {
    if (!layer.pending) return false;
    const {id, tag, role} = layer.pending;
    const node = Array.from(root.querySelectorAll("[id]")).find(el => el.getAttribute("id") === id);
    if (!node) return false;
    layer.pending = null;
    return node.tagName === tag && node.getAttribute("role") === role && candidates(root).includes(node) && focus(node);
  }
  if (inRoute()) returning = true;
  else if (returning) {
    returning = false;
    pendingTarget = panelTarget;
  }
  if (!pendingTarget) return false;
  const {path, id, tag, role} = pendingTarget;
  const node = id ? Array.from(root.querySelectorAll("[id]")).find(el => el.getAttribute("id") === id) :
    path.reduce((parent, index) => parent?.children[index], root);
  // A toolbar can mount before the form. Wait for a missing stable ID,
  // but never steal focus after input or re-enter a known disabled target.
  if (id && !node) return false;
  const items = candidates(root);
  if (!id && !items.length) return false;
  pendingTarget = null;
  return items.includes(node) && node.tagName === tag && node.getAttribute("role") === role && focus(node);
}

function cancelRouteRecovery() {
  if (layers.length) {
    layers.at(-1).pending = null;
    return;
  }
  pendingTarget = null;
  // Touch can arrive after the route render but before its focus microtask.
  if (!inRoute()) returning = false;
}

// Reuse the host observer for asynchronously inserted native controls too.
export function recoverRouteFocus(records) {
  if (qaReporter && records.some(r=>r.type==="childList" || r.type==="characterData" || r.attributeName==="aria-selected" || r.attributeName==="aria-label")) reportQaFocus();
  if (!pendingFocus() || !visible) return;
  if (records.some(r => r.type === "childList" || r.attributeName === "id")) scheduleFocus();
}

// An offscreen WebKit page can have a DOM focus target without painting
// :focus. Keep one explicit gamepad target, including across inactive windows.
function mark(node, virtual = false, blurPrevious = virtualFocus) {
  if (marked === node) {
    if (!virtual) virtualFocus = false;
    return false;
  }
  const previous = marked;
  previous?.removeAttribute("data-decky-focus");
  marked = node;
  if (qaReporter) reportQaFocus();
  rememberPanelTarget(node);
  virtualFocus = virtual;
  node?.setAttribute("data-decky-focus", "");
  // Only supply gamepad callbacks when the window did not emit native focus.
  // Never synthesize text input, DOM blur commits or activation on navigation.
  if (blurPrevious && previous) previous.dispatchEvent(new FocusEvent("aurora-blur", {
    bubbles: true, relatedTarget: node,
  }));
  if (virtual && node) node.dispatchEvent(new FocusEvent("aurora-focus", {
    bubbles: true, relatedTarget: previous,
  }));
  return true;
}
function currentFocus(root = scope()) {
  return marked && root?.contains(marked) && usable(marked) ? marked : document.activeElement;
}
export function focusOutside(element) {
  const root = scope();
  const active = currentFocus(root);
  return active !== root && root?.contains(active) && usable(active) && !element?.contains(active);
}
export function focusWithin(element) {
  return !!element?.contains(currentFocus());
}
function observeFocus(root) {
  if (observed.has(root)) return;
  observed.add(root);
  root.addEventListener("focusout", event => {
    if (focusAttempt?.root === root && event.target === focusAttempt.previous) focusAttempt.nativeBlurred = true;
    // The native handler will clear this control's React focus state.
    if (event.target === marked) virtualFocus = false;
  }, true);
  root.addEventListener("focusin", event => {
    if (!visible || scope() !== root || !usable(event.target)) return;
    if (qaReporter) reportQaFocus();
    const attempt = focusAttempt?.root === root ? focusAttempt : null;
    if (attempt?.node === event.target) attempt.nativeFocused = true;
    const blurPrevious = attempt && attempt.previous === marked ? !attempt.nativeBlurred : virtualFocus;
    if (mark(event.target, false, blurPrevious)) dirty();
  }, true);
}

function candidates(root) {
  if (!root) return [];
  const items = Array.from(root.querySelectorAll(selector)).filter(node =>
    (node.tabIndex >= 0 || (!node.hasAttribute("tabindex") && node.matches(binaryRoles))) && usable(node));
  return items.filter(node => !node.hasAttribute("data-decky-group") ||
    !items.some(child => child !== node && node.contains(child)));
}
export function focus(node) {
  if (!visible || !node || !scope()?.contains(node) || !usable(node)) return false;
  const root = scope();
  observeFocus(root);
  const previous = marked;
  // A plugin can redirect or nest focus calls. Keep native delivery local
  // to this attempt, and count blur only for the control we are leaving.
  const outer = focusAttempt;
  const attempt = {root, node, previous, nativeFocused: false, nativeBlurred: false};
  focusAttempt = attempt;
  try { node.focus({preventScroll: true}); }
  finally { focusAttempt = outer; }
  // Respect a plugin that redirected focus in its own handler.
  if (marked !== previous && marked !== node) return false;
  if (!usable(node) || scope() !== root) return false;
  const {nativeFocused, nativeBlurred} = attempt;
  node.scrollIntoView({behavior: "instant", block: "nearest", inline: "nearest"});
  if (!nativeFocused && flushSync(() => mark(node, true, !nativeBlurred))) dirty();
  return true;
}
export function takeFocus(root) {
  const items = candidates(root);
  const first = items.find(el => el.hasAttribute("data-decky-preferred")) ?? items[0];
  const fallback = !first && root ? Array.from(root.querySelectorAll("[data-decky-fallback]")).find(usable) : null;
  return focus(first ?? fallback ?? root);
}
// The host calls this after every route render, including after a plugin has
// already chosen an initial tab or target in its layout effects.
export function focusFirst() {
  if (!visible) return false;
  const root = scope();
  if (!root) return false;
  observeFocus(root);
  if (restorePanelTarget(root)) return true;
  const active = currentFocus(root);
  if (active !== root && root.contains(active) && usable(active)) {
    if (active.hasAttribute("data-decky-fallback") || active.hasAttribute("data-decky-group")) {
      const child = candidates(active)[0];
      if (child) return takeFocus(active);
    }
    if (active !== marked) {
      active.scrollIntoView({block: "nearest", inline: "nearest"});
      if (flushSync(() => mark(active, true))) dirty();
    }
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
    if (!root) return;
    const active = currentFocus(root);
    if (pendingFocus() || active === root || !root.contains(active) || !usable(active)) {
      focusFirst();
      return;
    }
    if ((active.hasAttribute("data-decky-fallback") || active.hasAttribute("data-decky-group")) &&
      candidates(active).length > 0) {
      focusFirst();
    }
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
  layer.target = describeTarget(layer.opener, layer.previous);
  editing = null;
  cancelPress();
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
      next.target = layer.target;
      return;
    }
    if (layer.previous) layer.previous.inert = false;
    editing = null;
    cancelPress();
    if (visible && !focus(layer.opener)) {
      // A background refresh may have replaced the opener. Only restore
      // a stable ID on the same page, never another row at its old index.
      if (layer.previous === scope() && layer.target?.id && !layer.opener.isConnected) {
        if (!layers.length) pendingTarget ??= layer.target;
        else {
          // The parent dialog may still be loading its controls after B.
          layers.at(-1).pending = layer.target;
          if (restorePanelTarget(layer.previous)) return;
        }
      }
      queueMicrotask(focusFirst);
    }
  };
}

export function setView(value) {
  if (visible === !!value) return;
  updateVisibility(!!value);
  if (qaReporter) reportQaFocus();
  editing = null;
  cancelPress();
  if (!visible) {
    const node = layers[0]?.opener ?? currentFocus();
    // Offscreen roots may remount while hidden, losing native focus and
    // invalidating the WeakRef before the host reopens the panel.
    suspended = node && {
      node: new WeakRef(node),
      target: describeTarget(node, document.querySelector(".plugin-content")),
    };
    if (mark(null)) dirty();
    for (const layer of layers.slice().reverse()) layer.dismiss();
  } else {
    const node = suspended?.node.deref();
    if (!node?.isConnected) pendingTarget ??= suspended?.target;
    suspended = null;
    queueMicrotask(() => {
      if (pendingTarget || node === scope() || !focus(node)) focusFirst();
    });
  }
}

export function requestKeyboard(node) {
  editing = null;
  if (!visible || readOnly || !scope()?.contains(node) || node.readOnly || !usable(node)) return;
  if (!focus(node)) return;
  if (node.readOnly || !usable(node)) return;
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

// Use the native setter so React's value tracker sees the edit as an input event.
function writeValue(node, value, gesture) {
  const prototype = node instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const set = Object.getOwnPropertyDescriptor(prototype, "value").set;
  const before = node.type === "range" ? node.value : undefined;
  set.call(node, value);
  if (node.type === "range") {
    // A controlled slider may revert until its owner acknowledges the edit.
    // Compare browser-normalized steps against this gesture's last report.
    const step = node.value;
    const previous = gesture?.reported ?? before;
    if (step === previous) {
      set.call(node, before);
      return;
    }
    if (step === before) {
      // Returning to the original step is still an edit during a drag.
      node.value = previous;
      set.call(node, step);
    }
    if (gesture) gesture.reported = step;
  }
  node.dispatchEvent(new Event("input", {bubbles: true}));
  dirty();
}
function fieldWriteOwner(root, node) {
  const router = globalThis.Router;
  const route = router?.currentPath;
  const writable = () => Boolean(visible && !readOnly && root === scope() &&
    router === globalThis.Router && route === router?.currentPath && root?.contains(node) &&
    usable(node) && !node.readOnly && !node.closest("[aria-readonly=true]"));
  return {writable, focused: () => writable() && currentFocus(root) === node};
}

export function clearInput(node) {
  if (!node) return;
  const owner = fieldWriteOwner(scope(), node);
  if (!owner.writable()) return;
  editing = null;
  if (!focus(node) || !owner.focused() || editing != null) return;
  writeValue(node, "");
}
export function change(text, pendingNode = null, opts = {}) {
  const editingNode = editing;
  const compound = opts?.domAck === true;
  if (!compound) editing = null;
  const reject = {committed: false, domMatched: false, ownerMatched: false};
  if (!visible || readOnly || typeof text !== "string") return reject;
  const root = scope();
  const focused = currentFocus(root);
  if (!focused) return reject;
  const node = resolveCommitTarget(
    pendingNode ?? editingNode,
    editingNode,
    focused,
    candidate => Boolean(root?.contains(candidate) && usable(candidate) && !candidate.readOnly),
  );
  if (!node) return reject;
  if (!compound && typeof opts.stillOwned !== "function") return commitControlledValue(node, text, {
    caret: opts?.caret ?? null,
    secret: Boolean(opts?.secret),
    flushSync,
    onDirty: dirty,
  });

  // Keyboard owns the request; focus owns the current page and field.
  const owner = fieldWriteOwner(root, node);
  const owned = () => owner.focused() &&
    (compound ? (editing == null || editing === editingNode || editing === node) : editing == null) &&
    typeof opts.stillOwned === "function" && opts.stillOwned();
  if (!owned() || (compound && opts.secret)) return reject;
  if (compound && opts.verifyOnly === true) return {committed: true, domMatched: node.value === text,
    ownerMatched: owned()};
  const verify = () => { if (!owned()) throw new Error("keyboard owner changed"); };
  const guardedFlush = operation => {
    verify();
    const result = flushSync(operation);
    verify();
    return result;
  };
  let result;
  try {
    // Commit the input first. If that callback revoked the field or changed
    // scope/security, do not deliver a second change event or read its value.
    result = commitControlledValue(node, text, {
      caret: opts.caret, secret: Boolean(opts.secret), dispatchChange: false,
      flushSync: guardedFlush,
      onDirty: () => {
        verify();
        // A scalar reply needs the final DOM result, including any response
        // to change. Recheck before that event and before the existing readback.
        if (!compound) guardedFlush(() => node.dispatchEvent(new Event("change", {bubbles: true})));
        dirty();
        verify();
      },
    });
    if (!owned()) return reject;
    if (compound && result.committed && result.domMatched) {
      guardedFlush(() => node.dispatchEvent(new Event("change", {bubbles: true})));
    }
  } catch {
    return {...reject, ownerMatched: Boolean(owned())};
  }
  return {...result, ownerMatched: Boolean(owned()), ...(!compound && {stillOwned: owned})};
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
// Pad input takes ownership before the plugin handles the key. A form can
// consume B without unmounting, so a later touch release must not commit it.
function beginPadInput() {
  cancelRouteRecovery();
  editing = null;
  if (!press) return true;
  const root = scope();
  flushSync(() => cancelPress());
  return visible && root === scope();
}
export function back() {
  if (!visible) return false;
  if (!beginPadInput()) return true;
  const layer = layers.at(-1);
  const current = currentFocus();
  if (scope()?.contains(current) && usable(current) && dispatch(current, "back")) return true;
  if (!layer) return false;
  layer.cancel();
  return true;
}

const rowStop = "[role=tabpanel],.dfl-body,.dfl-section,.dfl-modal";
function singleLineField(node) {
  return node?.matches(".dfl-field") && !node.matches(".dfl-below");
}
// A group can wrap each control in its own element. Select the innermost row
// rather than requiring direct siblings or looking through a neighboring field.
function horizontalScope(from, root, items, grid) {
  const field = from.closest(".dfl-field");
  if (field === from) return;
  for (let el = from.parentElement; el && root.contains(el); el = el.parentElement) {
    if (el === grid || el.matches(rowStop)) break;
    const declared = el.matches("[data-decky-flow=row],[data-decky-flow=horizontal],[role=tablist]");
    const {display, flexDirection, flexWrap} = getComputedStyle(el);
    const flexRow = ["flex", "inline-flex"].includes(display) &&
      (!flexDirection || flexDirection === "row" || flexDirection === "row-reverse");
    // WebKit provides the computed wrap value. Without layout information use
    // the conservative geometric line fallback, never assume separate lines align.
    const nowrap = flexRow && flexWrap === "nowrap";
    const fieldRow = el === field && singleLineField(field) &&
      items.filter(n => n !== field && n.closest(".dfl-field") === field).length >= 2;
    if (declared || nowrap || (flexRow && !flexWrap) || fieldRow)
      return {el, singleLine: nowrap || singleLineField(field)};
    if (el === field || el === root) break;
  }
}
function rowOf(node, root) {
  let row, field;
  for (let el = node; el && root.contains(el); el = el.parentElement) {
    if (el.matches(rowStop)) break;
    if (el.matches(".dfl-row,.dfl-reorderable-item")) row = el;
    if (!field && el.matches(".dfl-field")) field = el;
    if (el === root) break;
  }
  return row ?? field;
}

// Scope two-dimensional navigation to the nearest declared/CSS grid. A
// slightly enlarged focused card can overlap its neighbor's facing edge.
function gridOf(node, root, cache) {
  if (node.matches("[role=tab]")) return; // a tablist inside a grid still owns its horizontal sequence
  const trail = cache ? [] : null;
  let result;
  for (let el = node.parentElement; el && root?.contains(el); el = el.parentElement) {
    if (cache?.has(el)) {
      result = cache.get(el);
      break;
    }
    trail?.push(el);
    if (el.matches("[role=tablist]")) break;
    if (el.matches("[role=grid],[data-decky-flow=grid]")) {
      result = el;
      break;
    }
    const {display, flexWrap, flexDirection} = getComputedStyle(el);
    if (["grid", "inline-grid"].includes(display) ||
        (["flex", "inline-flex"].includes(display) && ["wrap", "wrap-reverse"].includes(flexWrap) &&
         !flexDirection?.startsWith("column"))) {
      result = el;
      break;
    }
    if (el === root) break;
  }
  if (trail) for (const el of trail) cache.set(el, result);
  return result;
}

function gridPeer(items, root, grid, from, axis, positive, gridCache, rectOf) {
  const [start, end, low, high] = axis, a = rectOf(from);
  const vertical = start === "top";
  let best, bestGap = Infinity, bestCross = Infinity, bestCenter = Infinity;
  for (const node of items) {
    if (node === from || node.contains(from) || from.contains(node) || !grid.contains(node) || gridOf(node, root, gridCache) !== grid) continue;
    const b = rectOf(node);
    const advance = (b[start] + b[end] - a[start] - a[end]) * (positive ? 0.5 : -0.5);
    const overlap = Math.min(a[high], b[high]) - Math.max(a[low], b[low]);
    if (advance <= 1 || (!vertical && overlap <= 0)) continue;
    // In a wrapped/ragged row the nearest column need not overlap. Never
    // mistake another card on this same row (e.g. taller text) for Down.
    if (vertical && (positive ? b.top < a.bottom - 6 : b.bottom > a.top + 6)) continue;
    const gap = Math.max(0, positive ? b[start] - a[end] : a[start] - b[end]);
    const center = Math.abs(b[low] + b[high] - a[low] - a[high]) / 2;
    const cross = Math.max(0, -overlap);
    if (gap < bestGap || (gap === bestGap && (cross < bestCross || (cross === bestCross && center < bestCenter)))) {
      best = node; bestGap = gap; bestCross = cross; bestCenter = center;
    }
  }
  return best;
}

// Compare facing edges first. Rows can contain controls of very different widths.
function neighbor(root, from, key) {
  const horizontal = key === "left" || key === "right";
  const positive = key === "right" || key === "down";
  const axis = horizontal ? ["left", "right", "top", "bottom"] : ["top", "bottom", "left", "right"];
  const [start, end, low, high] = axis;
  const gridCache = new Map();
  const rectCache = new Map();
  const rectOf = node => {
    let rect = rectCache.get(node);
    if (!rect) rectCache.set(node, rect = node.getBoundingClientRect());
    return rect;
  };
  const a = rectOf(from);
  const items = candidates(root), grid = gridOf(from, root, gridCache);
  const field = from.closest(".dfl-field");
  const flow = horizontal && horizontalScope(from, root, items, grid);
  const nestedField = horizontal && grid && field && field !== grid && grid.contains(field);
  if (grid && !flow && !nestedField) {
    const peer = gridPeer(items, root, grid, from, axis, positive, gridCache, rectOf);
    if (peer || horizontal) return peer;
    // Only leave the grid when there is no further visible row.
  }
  const fromRow = !horizontal && !grid && rowOf(from, root);
  let best, distance = Infinity, bestStep = Infinity, fallback, fallbackStep = Infinity;
  for (const node of items) {
    if (grid && !flow && !nestedField && grid.contains(node)) continue;
    if (node === from || node.contains(from) || from.contains(node)) continue;
    if (flow && !flow.el.contains(node)) continue;
    if (horizontal && field && node.closest(".dfl-field") !== field) continue;
    if (!horizontal && !grid && singleLineField(field) && node.closest(".dfl-field") === field) continue;
    const b = rectOf(node);
    const gap = positive ? b[start] - a[end] : a[start] - b[end];
    const cross = Math.max(a[low] - b[high], b[low] - a[high], 0);
    const center = Math.abs(a[low] + a[high] - b[low] - b[high]) / 2;
    if (flow) {
      const step = (b.left + b.right - a.left - a.right) * (positive ? 0.5 : -0.5);
      if (step <= 0 || (!flow.singleLine && cross > 4)) continue;
      // If facing edges overlap heavily, choose by visual advance, not DOM
      // order. A wrapped line with a small inter-line gap still isn't a peer.
      if ((flow.singleLine || center <= Math.max(4, Math.min(a.height, b.height) / 2)) &&
          step < fallbackStep) { fallback = node; fallbackStep = step; }
      if (gap >= -6 && (gap < distance || (gap === distance && step < bestStep))) {
        best = node; distance = gap; bestStep = step;
      }
      continue;
    }
    const lateral = cross * 3 + center * 0.12;
    const row = fromRow && rowOf(node, root);
    let advance = gap, tie = lateral;
    if (row && row !== fromRow) {
      const r = rectOf(fromRow), s = rectOf(row);
      const rowGap = positive ? s.top - r.bottom : r.top - s.bottom;
      if (rowGap >= -4) {
        // Rank by row bounds, not the offset of a small control inside it.
        advance = Math.max(0, rowGap);
        tie = lateral / (1 + lateral);
      } else if (Math.min(r.right, s.right) > Math.max(r.left, s.left)) {
        if ((s.top + s.bottom - r.top - r.bottom) * (positive ? 1 : -1) < -4) continue;
        tie = lateral / (1 + lateral);
      }
    }
    if (advance < -2 || (horizontal && cross > 0)) continue;
    const score = advance + tie;
    if (score < distance) { distance = score; best = node; }
  }
  return best ?? fallback;
}

function scroll(node, delta, horizontal = false) {
  const root = scope();
  if (node === root) node = root.querySelector(".dfl-card") ?? root;
  for (let parent = node; parent && root?.contains(parent); parent = parent.parentElement) {
    const extent = horizontal ? parent.scrollWidth - parent.clientWidth : parent.scrollHeight - parent.clientHeight;
    if (!(extent > 0)) continue;
    const style = getComputedStyle(parent);
    if (!/auto|scroll/.test(horizontal ? style.overflowX : style.overflowY)) continue;
    if (!horizontal) {
      const before = parent.scrollTop;
      const target = Math.max(0, Math.min(extent, before + delta));
      if (target !== before) {
        parent.scrollTop = target;
        dirty();
        return;
      }
      continue;
    }
    const before = parent.scrollLeft;
    parent.scrollLeft += delta; // browser clamps, including RTL scrollLeft
    if (parent.scrollLeft !== before) {
      dirty();
      return;
    }
  }
}

// Scrolling past the last action to read trailing text must stay possible.
// Clipped controls remain navigation candidates, but cannot accept blindly.
function clipped(node) {
  const rect = node.getBoundingClientRect();
  let top = Math.max(0, rect.top), bottom = Math.min(globalThis.innerHeight ?? Infinity, rect.bottom);
  let left = Math.max(0, rect.left), right = Math.min(globalThis.innerWidth ?? Infinity, rect.right);
  for (let el = node.parentElement; el; el = el.parentElement) {
    const {overflowX, overflowY} = getComputedStyle(el);
    const x = overflowX && overflowX !== "visible", y = overflowY && overflowY !== "visible";
    if (!x && !y) continue;
    const box = el.getBoundingClientRect();
    if (x) { left = Math.max(left, box.left); right = Math.min(right, box.right); }
    if (y) { top = Math.max(top, box.top); bottom = Math.min(bottom, box.bottom); }
  }
  return top >= bottom || left >= right;
}

export function move(key) {
  if (!visible) return;
  if (key === "back") return back();
  key = ({a: "accept", secondary: "x", options: "y"})[key] ?? key;
  if (!Object.hasOwn(buttonNames, key) || !beginPadInput()) return;
  const root = scope();
  if (!root) return;
  let current = marked && root.contains(marked) && usable(marked) ? marked : null;
  if (!current) {
    current = document.activeElement;
    if (current === marked || !root.contains(current) || !usable(current)) return focusFirst();
  }
  const adjusting = (key === "left" || key === "right") && current.matches("input[type=range]");
  if (key === "accept" && current !== root) {
    if (current.matches(".dfl-field")) {
      const child = current.querySelector("button[role=switch],input[type=checkbox],button[role=checkbox]");
      if (child) {
        if (!usable(child) || !focus(child)) return;
        current = child;
      }
    }
    if (clipped(current)) {
      current.scrollIntoView({behavior: "instant", block: "center", inline: "nearest"});
      if (clipped(current) || currentFocus() !== current || !root.contains(current) || !usable(current)) return;
    }
  } else if (adjusting && clipped(current)) return focus(current);
  if (dispatch(current, key)) return;
  if (key === "accept") {
    if (!readOnly && current !== root) flushSync(() => current.click());
    return;
  }
  if (!["up", "down", "left", "right"].includes(key)) return;
  if (adjusting) {
    if (!readOnly && !current.readOnly) {
      if (current.step?.toLowerCase() === "any") {
        // Native stepUp/stepDown throw on continuous sliders.
        const span = Number(current.max || 100) - Number(current.min || 0);
        flushSync(() => writeValue(current, current.valueAsNumber + (key === "left" ? -span : span) / 100));
        return;
      }
      const before = current.value;
      if (key === "left") current.stepDown(); else current.stepUp();
      if (before !== current.value) flushSync(() => current.dispatchEvent(new Event("input", {bubbles: true})));
    }
    return;
  }
  if (current === root && candidates(root).length) return focusFirst();
  if (key === "up") {
    // Geometry excludes ancestors. Let the first control return to the
    // actionable group that Down entered, including after dismissing a menu.
    const parent = current.parentElement?.closest("[data-decky-action]");
    if (parent?.tabIndex >= 0 && candidates(parent)[0] === current && focus(parent)) return;
  }
  if (key === "down" && !current.matches("button,input,textarea,select") && candidates(current).length) {
    return takeFocus(current);
  }
  if (!focus(neighbor(root, current, key))) {
    if (key === "down" || key === "up") scroll(current, key === "down" ? 140 : -140);
    else if (gridOf(current, root)) scroll(current, key === "right" ? 140 : -140, true);
  }
}

function rangeAt(node, x, gesture) {
  if (readOnly || node.readOnly || !usable(node)) return;
  const rect = node.getBoundingClientRect();
  if (!rect.width) return;
  const min = Number(node.min || 0), max = Number(node.max || 100);
  const fraction = Math.min(1, Math.max(0, (x - rect.left) / rect.width));
  writeValue(node, min + fraction * (max - min), gesture);
}

const touchSlop = 8;
const touchable = (hit, target) => !!target && available(target) && scope()?.contains(hit) &&
  !hit.closest("[hidden],[inert],:disabled,[aria-disabled=true]");

function sendPointer(start, type, x, y) {
  if (!start.active) return;
  const end = type === "pointerup" || type === "pointercancel";
  if (end) start.active = false;
  return start.hit.dispatchEvent(new PointerEvent(type, {
    bubbles: true, cancelable: true, clientX: x, clientY: y, pointerId: 1,
    isPrimary: true, pointerType: "touch", buttons: end ? 0 : 1,
  }));
}

function cancelPress(x, y) {
  const start = press;
  press = null;
  if (start) sendPointer(start, "pointercancel",
    Number.isFinite(x) ? x : start.lastX, Number.isFinite(y) ? y : start.lastY);
}

// The bridge can coalesce moves. Classify the release too, and keep the
// initial axis even when a swipe later crosses back over its starting point.
function drag(start, x, y) {
  const dx = x - start.x, dy = y - start.y;
  if (!start.axis && Math.hypot(dx, dy) > touchSlop) {
    start.axis = !start.custom && Math.abs(dy) >= Math.abs(dx) ? "scroll" : "drag";
    if (start.axis === "scroll") sendPointer(start, "pointercancel", x, y);
    else if (start.active && start.range) focus(start.target);
  }
  if (start.axis === "scroll") {
    if (y !== start.lastY) scroll(start.hit, start.lastY - y);
  } else if (start.axis === "drag" && start.range && start.active && start.lastX !== x) {
    rangeAt(start.target, x, start);
  }
  if (start.axis) {
    start.lastX = x;
    start.lastY = y;
  }
}

export function pointer({x, y, kind, delta}) {
  if (kind === "cancel") return cancelPress(x, y);
  if (!visible || !Number.isFinite(x) || !Number.isFinite(y)) {
    if (kind === "up" || kind === "down") cancelPress();
    return;
  }
  const root = scope();
  const hit = document.elementFromPoint(x, y);
  const inside = hit && root?.contains(hit);
  if (inside && ["down", "tap", "click", "wheel", "scroll"].includes(kind)) cancelRouteRecovery();
  if (kind === "wheel" || kind === "scroll") {
    if (inside && Number.isFinite(delta)) scroll(hit, delta);
    return;
  }
  const target = inside ? hit.closest(selector) ?? hit : null;
  if (kind === "down") {
    cancelPress();
    if (!target) return;
    // Disabled controls and read-only panels can still be scrolled. Never
    // focus, activate, or change a range just because a finger landed on it.
    const start = {
      hit, target, x, y, lastX: x, lastY: y,
      active: !readOnly && touchable(hit, target), range: target.matches("input[type=range]"),
    };
    press = start;
    if (start.active) {
      const accepted = sendPointer(start, "pointerdown", x, y);
      // Explicitly claimed gestures (e.g. a draggable SVG point) remain
      // with the original control. Range inputs use our axis lock instead.
      start.custom = !start.range && (!accepted || getComputedStyle(hit).touchAction === "none");
    }
    return;
  }
  if (kind === "move" || kind === "up") {
    const start = press;
    if (!start) return;
    if (!root?.contains(start.hit) || (start.active && (readOnly || !touchable(start.hit, start.target)))) {
      return cancelPress(x, y);
    }
    if (kind === "up") press = null;
    drag(start, x, y);
    if (!start.active) return;
    if (kind === "move") {
      sendPointer(start, "pointermove", x, y);
      return;
    }
    // A control can consume a long press by canceling pointerup.
    if (!sendPointer(start, "pointerup", x, y)) return;
    if (start.axis || start.target !== target) return;
  } else if (kind !== "click" && kind !== "tap") return;
  if (readOnly || !touchable(hit, target)) return;
  // A nested field owns its caption. Let swipes and custom pointer handlers
  // work there, but don't forward a caption tap to a surrounding action.
  const field = hit.closest(".dfl-field");
  if (field && field !== target && target.contains(field) &&
    field.querySelector("button,input,textarea,select,[data-decky-action]")) return;
  // Titles and padding inherit a container's tabindex=-1. Preserve the
  // selected field instead of arming the modal's empty-state OK action.
  const container = target === root || target.matches(".dfl-modal,[role=tabpanel]");
  if (!container && !target.hasAttribute("data-decky-no-pad") && target.matches(selector) && !flushSync(() => focus(target))) return;
  // A focus handler can synchronously disable or replace the tapped control.
  if (!touchable(hit, target)) return;
  if (target.hasAttribute("data-decky-ok")) {
    dispatch(target, "accept");
  } else if (target.matches("input[type=range]")) {
    rangeAt(target, x);
  } else {
    flushSync(() => hit.dispatchEvent(new MouseEvent("click", {
      bubbles: true, cancelable: true, clientX: x, clientY: y,
    })));
  }
  dirty();
}
