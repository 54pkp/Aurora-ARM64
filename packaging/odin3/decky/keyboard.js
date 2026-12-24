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

function detach() {
  const edit = pending;
  pending = null;
  edit.observer.disconnect();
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
  const revoke = () => { if (pending?.id === id) cancelWebKeyboard(); };
  const observer = new MutationObserver(records => {
    if (pending?.id !== id) return;
    if (isInvalidatedMutationBatch(records, pending.identity) || !eligible(node) || isSecret(node) !== secret ||
        (!secret && node.value !== value)) revoke();
  });
  pending = {id, node, secret, identity, value: secret ? null : value, events, observer};
  try {
    for (const name of ["blur", "aurora-blur", "input", "change"]) {
      node.addEventListener(name, revoke, {signal: events.signal});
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
      inputType: secret ? "password" : node.type === "search" ? "search" : "text"});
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

function submitForm(form) {
  if (typeof form.requestSubmit === "function") {
    try {
      form.requestSubmit();
      return;
    } catch {}
  }
  if (typeof form.dispatchEvent === "function") {
    form.dispatchEvent(new Event("submit", {bubbles: true, cancelable: true}));
  }
}

function dispatchEnterSubmit(node) {
  if (pending || !eligible(node)) return;
  const downOk = node.dispatchEvent(enterEvent("keydown", 0));
  let pressOk = false;
  if (downOk && !pending && eligible(node)) {
    pressOk = node.dispatchEvent(enterEvent("keypress", 13));
  }
  if (downOk && pressOk && !pending && eligible(node)) {
    if (node instanceof HTMLInputElement && !(node instanceof HTMLTextAreaElement) && node.type === "search") {
      try { node.dispatchEvent(new Event("search", {bubbles: false, cancelable: false})); } catch {}
    }
    if (!pending && eligible(node)) {
      const form = formFor(node);
      if (canImplicitSubmit(node, form)) submitForm(form);
    }
  }
  if (!pending && node.isConnected && visible && !readOnly) {
    node.dispatchEvent(enterEvent("keyup", 0));
  }
}

export function finishWebKeyboard(reply, change) {
  if (!pending || reply?.id !== pending.id) return;
  // Consume before firing any event. A React callback can open a new editor.
  const stale = isInvalidatedMutationBatch(pending.observer.takeRecords(), pending.identity);
  const {node, secret, value: original} = detach();
  const {value, caret} = reply;
  if ("cancel" in reply || stale || !eligible(node) || isSecret(node) !== secret ||
      (!secret && node.value !== original) || !isSafeSingleLineText(value) ||
      (node.maxLength >= 0 && value.length > node.maxLength) || !isUtf16Boundary(value, caret)) {
    change(null, node, {caret: null, secret});
    return;
  }
  change(value, node, {caret, secret});
  if (!secret && !pending && eligible(node) && node.value === value) {
    try { node.setSelectionRange(caret, caret); } catch {}
  }
  if (reply.submit !== false) {
    dispatchEnterSubmit(node);
  }
}
