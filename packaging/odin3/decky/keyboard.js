// The focus module owns activation and React's value setter. This module
// binds one asynchronous reply to that exact element and original value.
import {readOnly, visible} from "./ui/runtime.js";
import {
  ADMITTED_INPUT_TYPES,
  captureInputIdentity,
  isInvalidatedMutationBatch,
  isSafeSingleLineText,
  isUtf16Boundary,
  normalizeSelectionBounds,
} from "./ui/keyboard_input.js";

let serial = 0, pending = null;
const hostToken = globalThis.__AURORA_HOST_TOKEN;
const send = packet => window.webkit.messageHandlers.aurora.postMessage(JSON.stringify(hostToken ? {...packet, __aurora_host: hostToken} : packet));

const sensitive = /password|passcode|mot[ -]?de[ -]?passe|contrase(?:ñ|n)a|парол[ьяею]|user.?name|account|login|one.?time|api.?key|token|secret|(?:^|\W)(?:pin|otp|cvv|cvc)(?:$|\W)|密码|口令|密钥|令牌|验证码|账号|账户|用户名/i;

function isSecret(node) {
  if (node.type === "password" || node.closest("[data-decky-secret]")) return true;
  const style = getComputedStyle(node);
  if (style.webkitTextSecurity && style.webkitTextSecurity !== "none") return true;
  const hint = (node.getAttribute("autocomplete") || "").trim().toLowerCase();
  if (hint && !["on", "off"].includes(hint)) return true;
  return [node.name, node.id, node.placeholder, node.getAttribute("aria-label")]
    .some(s => s && sensitive.test(s));
}

function eligible(node) {
  if (!visible || readOnly || !node?.isConnected || node.ownerDocument !== document ||
      !(node instanceof HTMLInputElement || node instanceof HTMLTextAreaElement) ||
      !ADMITTED_INPUT_TYPES.includes(node.type) || node.readOnly ||
      node.closest("[hidden],[inert],:disabled,[aria-hidden=true],[aria-disabled=true],[aria-readonly=true]") ||
      !node.hasAttribute("data-decky-focus") || !node.getClientRects().length) return false;
  const style = getComputedStyle(node);
  return style.visibility === "visible";
}

function detach(keepObserver = false) {
  const edit = pending;
  pending = null;
  if (!keepObserver) edit.observer.disconnect();
  edit.events.abort();
  return edit;
}

export function cancelWebKeyboard() {
  if (!pending) return;
  const {id} = detach();
  // Losing the bridge must still release our reference to the field.
  try { send({type: "keyboard", id, cancel: true}); } catch {}
  return id;
}

export function requestWebKeyboard(node) {
  cancelWebKeyboard();
  if (!eligible(node) || serial >= Number.MAX_SAFE_INTEGER) return false;
  const secret = isSecret(node);
  let value = "", selectionStart = 0, selectionEnd = 0;
  const {maxLength} = node;
  if (!secret) {
    ({value} = node);
    if (!isSafeSingleLineText(value) || (maxLength >= 0 && value.length > maxLength)) return false;
    const bounds = normalizeSelectionBounds(node, value);
    if (!bounds) return false;
    ({selectionStart, selectionEnd} = bounds);
  }

  const id = ++serial;
  const identity = captureInputIdentity(node, secret);
  const events = new AbortController();
  const revoke = () => { if (pending === edit) cancelWebKeyboard(); };
  const observer = new MutationObserver(records => {
    if (pending !== edit) return;
    if (isInvalidatedMutationBatch(records, edit.identity) || !eligible(node) || isSecret(node) !== secret ||
        (!secret && !edit.applying && node.value !== edit.value)) revoke();
  });
  const router = globalThis.Router;
  const edit = {id, node, secret, identity, value: secret ? null : value, events, observer,
    router, route: router?.currentPath, form: formFor(node),
    lastAttempt: 0, applying: null, invalidated: false, appliedCaret: null};
  // Native/user input, extra synthetic events, blur and owner changes still
  // revoke. Only the one input/change emitted by this synchronous write is
  // exempt; a nested input of the same type consumes no extra allowance.
  const observeEdit = event => {
    if (pending !== edit) return;
    if (edit.applying && event.isTrusted === false && event.target === node &&
        edit.applying.delete(event.type)) return;
    revoke();
  };
  pending = edit;
  try {
    for (const name of ["blur", "aurora-blur"]) {
      node.addEventListener(name, revoke, {signal: events.signal});
    }
    for (const name of ["input", "change"]) {
      node.addEventListener(name, observeEdit, {capture: true, signal: events.signal});
    }
    window.addEventListener("pagehide", revoke, {signal: events.signal});
    observer.observe(document.body, {subtree: true, childList: true, attributes: true,
      attributeFilter: ["type", "disabled", "readonly", "autocomplete", "data-decky-secret", "data-decky-focus",
        "inert", "hidden", "aria-hidden", "aria-disabled", "aria-readonly", "value", "name", "id", "maxlength",
        "aria-label", "placeholder"]});
    if (identity.canReconcileTypeName) {
      // Old values are needed only for this input's type/name, not other fields or text.
      observer.observe(node, {attributeOldValue: true, attributeFilter: ["type", "name"]});
    }
    send({type: "keyboard", id, secret, value, selectionStart, selectionEnd, maxLength,
      inputType: secret ? "password" : node.type === "search" ? "search" : "text", domAckVersion: 1});
    return true;
  } catch {
    if (pending?.id === id) detach();
    return false;
  }
}

function enterEvent(type, charCode = 0) {
  const init = {
    key: "Enter",
    code: "Enter",
    keyCode: 13,
    which: 13,
    charCode,
    bubbles: true,
    cancelable: true,
    composed: true,
  };
  const Ctor = typeof KeyboardEvent === "function" ? KeyboardEvent : Event;
  const event = new Ctor(type, init);
  for (const [prop, val] of [
    ["key", "Enter"],
    ["code", "Enter"],
    ["keyCode", 13],
    ["which", 13],
    ["charCode", charCode],
  ]) {
    if (event[prop] !== val) {
      try { Object.defineProperty(event, prop, {value: val, configurable: true}); } catch {}
    }
  }
  return event;
}

function formFor(node) {
  if (!(node instanceof HTMLInputElement) || node instanceof HTMLTextAreaElement || node.type === "textarea") {
    return null;
  }
  if (node.form && node.form.isConnected !== false) return node.form;
  if (typeof node.closest !== "function") return null;
  const form = node.closest("form");
  return form && form !== node ? form : null;
}

function canImplicitSubmit(node, form) {
  if (!form || !(node instanceof HTMLInputElement) || node instanceof HTMLTextAreaElement || node.type === "textarea") {
    return false;
  }
  if (node.type === "search") return true;
  if (typeof form.querySelector !== "function") return true;
  if (form.querySelector(
    'button:not([type]):not(:disabled),button[type="submit"]:not(:disabled),input[type="submit"]:not(:disabled),input[type="image"]:not(:disabled)'
  )) return true;
  const fields = form.querySelectorAll?.(
    'input:not([type]),input[type="text"],input[type="search"],input[type="url"],input[type="tel"],input[type="email"],input[type="password"],input[type="number"]'
  );
  return !fields || fields.length <= 1;
}

function submitForm(form, owned) {
  if (!owned()) return;
  if (typeof form.requestSubmit === "function") {
    try {
      form.requestSubmit();
      return;
    } catch {}
  }
  if (owned() && typeof form.dispatchEvent === "function") {
    form.dispatchEvent(new Event("submit", {bubbles: true, cancelable: true}));
  }
}

function dispatchEnterSubmit(node, form, owned) {
  if (!owned()) return;
  const downOk = node.dispatchEvent(enterEvent("keydown", 0));
  let pressOk = false;
  if (downOk && owned()) {
    pressOk = node.dispatchEvent(enterEvent("keypress", 13));
  }
  if (downOk && pressOk && owned()) {
    if (node instanceof HTMLInputElement && !(node instanceof HTMLTextAreaElement) && node.type === "search") {
      try { node.dispatchEvent(new Event("search", {bubbles: false, cancelable: false})); } catch {}
    }
    if (owned() && canImplicitSubmit(node, form)) submitForm(form, owned);
  }
  if (owned()) node.dispatchEvent(enterEvent("keyup", 0));
}

// Only real, non-secret, still-owned DOM can accept a compound write.
// Snapshot/mutation checks are repeated without reading a newly secret value.
function ownsCompound(edit) {
  if (pending !== edit || edit.invalidated || edit.secret) return false;
  try {
    if (isInvalidatedMutationBatch(edit.observer.takeRecords(), edit.identity) ||
        !eligible(edit.node) || isSecret(edit.node)) {
      edit.invalidated = true;
      return false;
    }
    return true;
  } catch {
    edit.invalidated = true;
    return false;
  }
}

function finishCompound(reply, change, edit) {
  const {id, node} = edit;
  const attempt = reply.domAckAttempt;
  // A single monotonic valid ticket is consumed BEFORE any DOM callback.
  // No malformed/stale/duplicate/recursive packet ever falls into legacy Enter.
  if (!Number.isSafeInteger(attempt) || attempt <= edit.lastAttempt || attempt < 1 || edit.applying) return;
  edit.lastAttempt = attempt;
  const ack = accepted => {
    try { send({type: "keyboard", id, domAckAttempt: attempt, domAccepted: accepted}); } catch {}
  };
  const revoke = () => { if (pending === edit) cancelWebKeyboard(); };
  if (edit.secret) { ack(false); return; }
  try {
    if (!ownsCompound(edit) || node.value !== edit.value) { ack(false); revoke(); return; }
  } catch { ack(false); revoke(); return; }
  const {value, caret} = reply;
  if (Object.hasOwn(reply, "cancel") || Object.hasOwn(reply, "domAccepted") || reply.submit !== false ||
      !isSafeSingleLineText(value) || (node.maxLength >= 0 && value.length > node.maxLength) ||
      !isUtf16Boundary(value, caret)) {
    ack(false);
    return;
  }

  let result, applied = false;
  // If an earlier positive reply was lost/timed out, a new explicit ticket
  // can verify the already-applied exact text/caret without another input event.
  let verifyOnly = false;
  try {
    verifyOnly = edit.appliedCaret === caret && edit.value === value &&
      node.selectionStart === caret && node.selectionEnd === caret;
  } catch { ack(false); return; }
  edit.applying = new Set(verifyOnly ? [] : ["input", "change"]);
  try {
    result = change(value, node, {caret, secret: false, domAck: true, verifyOnly,
      stillOwned: () => ownsCompound(edit)});
    if (ownsCompound(edit) && result?.ownerMatched === true &&
        result?.committed === true && result?.domMatched === true &&
        node.value === value && node.selectionStart === caret && node.selectionEnd === caret) {
      applied = true;
    }
  } catch {
    // A throwing or rejected setter is never an acknowledgement.
  } finally {
    edit.applying = null;
  }
  const owned = ownsCompound(edit);
  if (owned && result?.ownerMatched !== false) {
    // Read only the exact nonsensitive owner after our synchronous callback.
    // If React rejects or normalizes the value, keep the actually observed
    // baseline for a later explicit retry; never send that text back.
    try {
      const observed = node.value;
      if (!isSafeSingleLineText(observed) || (node.maxLength >= 0 && observed.length > node.maxLength)) {
        applied = false;
        edit.invalidated = true;
      } else {
        edit.value = observed;
        edit.appliedCaret = applied ? caret : null;
      }
    } catch { applied = false; edit.invalidated = true; }
  } else {
    applied = false;
  }
  ack(applied);
  if ((!owned || edit.invalidated || result?.ownerMatched === false) && pending === edit) revoke();
  // Keep this exact owner until normal revoke/cancel/reopen. There is no
  // host-to-JS receipt-of-receipt: even a posted ACK can time out at the host.
  // A higher explicit attempt verifies an already applied value, not a replay.
}

export function finishWebKeyboard(reply, change) {
  if (!pending || reply?.id !== pending.id) return;
  if (Object.hasOwn(reply, "domAckAttempt") || Object.hasOwn(reply, "domAccepted")) {
    finishCompound(reply, change, pending);
    return;
  }
  // Once a compound transaction was attempted, only another same-owner
  // acknowledged transaction or explicit cancel may touch it.
  if (pending.lastAttempt > 0 && reply.cancel !== true) return;
  // Consume before any callback, but keep the owner observer alive through this
  // synchronous transaction so a detach/reinsert cannot restore an old grant.
  const {id, node, secret, value: original, observer, identity, router, route, form} = detach(true);
  const {value, caret} = reply;
  try {
    let invalidated = false;
    const stillOwned = () => {
      if (invalidated || pending || serial !== id || router !== globalThis.Router ||
          route !== router?.currentPath || isInvalidatedMutationBatch(observer.takeRecords(), identity) ||
          !eligible(node) || isSecret(node) !== secret || formFor(node) !== form) {
        invalidated = true;
      }
      return !invalidated;
    };
    if ("cancel" in reply || !stillOwned() || (!secret && node.value !== original) ||
        !isSafeSingleLineText(value) || (node.maxLength >= 0 && value.length > node.maxLength) ||
        !isUtf16Boundary(value, caret)) {
      change(null, node, {caret: null, secret});
      return;
    }
    const result = change(value, node, {caret, secret, stillOwned});
    if (result?.committed !== true || result.domMatched !== true || result.ownerMatched !== true ||
        typeof result.stillOwned !== "function") return;
    const owned = () => stillOwned() && result.stillOwned();
    if (!owned()) return;
    if (!secret) {
      if (node.value !== value) return;
      try { node.setSelectionRange(caret, caret); } catch {}
    }
    if (reply.submit !== false) dispatchEnterSubmit(node, form, owned);
  } finally {
    observer.disconnect();
  }
}
