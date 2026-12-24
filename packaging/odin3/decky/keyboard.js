// The focus module owns activation and React's value setter. This module
// binds one asynchronous reply to that exact element and original value.
import {readOnly, visible} from "./ui/runtime.js";

let serial = 0, pending = null;
const hostToken = globalThis.__AURORA_HOST_TOKEN;
const send = packet => window.webkit.messageHandlers.aurora.postMessage(JSON.stringify(hostToken ? {...packet, __aurora_host: hostToken} : packet));
const safeText = text => typeof text === "string" && text.length <= 4096 &&
  !/[\u0000-\u001f\u007f-\u009f\u2028\u2029\ud800-\udfff]/u.test(text);
const boundary = (text, offset) => Number.isInteger(offset) && offset >= 0 && offset <= text.length &&
  !(offset < text.length && /[\udc00-\udfff]/.test(text[offset]));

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
      !["text", "search", "password", "textarea", "url", "email", "number", "tel"].includes(node.type) || node.readOnly ||
      node.closest("[hidden],[inert],:disabled,[aria-hidden=true],[aria-disabled=true],[aria-readonly=true]") ||
      !node.hasAttribute("data-decky-focus") || !node.getClientRects().length) return false;
  const style = getComputedStyle(node);
  return style.visibility === "visible";
}

// React can detach and reinsert the same node, or retarget it, before
// MutationObserver runs. A synchronous reply must also see these changes.
function invalidated(records, {node, stableType}) {
  // React can rewrite the same type and clear/remove an already absent name.
  // Only a complete empty-name pair is harmless; old values expose retargeting.
  const stable = stableType !== undefined && node.getAttribute("type") === stableType &&
    node.getAttribute("name") === null;
  let nameWrites = 0;
  return records.some(record => {
    if (record.type === "childList") {
      return [...record.removedNodes].some(removed => removed.contains(node));
    }
    if (record.target !== node) return false;
    const {attributeName, oldValue} = record;
    if (stable && attributeName === "type" && oldValue === stableType) return false;
    if (stable && attributeName === "name") {
      nameWrites++;
      return nameWrites > 2 || oldValue !== (nameWrites === 1 ? null : "");
    }
    return ["type", "data-decky-focus", "data-decky-secret", "autocomplete",
      "disabled", "readonly", "name", "id", "maxlength"].includes(attributeName);
  }) || nameWrites === 1;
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
    ({value, selectionStart, selectionEnd} = node);
    if (!safeText(value) || (maxLength >= 0 && value.length > maxLength)) return false;
    if (selectionStart == null && selectionEnd == null && (node.type === "email" || node.type === "number")) {
      selectionStart = 0;
      selectionEnd = value.length;
    }
    if (!boundary(value, selectionStart) || !boundary(value, selectionEnd) || selectionStart > selectionEnd) return false;
  }

  const id = ++serial;
  const typeAttribute = node.getAttribute("type");
  const stableType = !secret && node instanceof HTMLInputElement && ["text", "search"].includes(node.type) &&
    (typeAttribute === null || typeAttribute === node.type) && node.getAttribute("name") === null
    ? typeAttribute : undefined;
  const events = new AbortController();
  const revoke = () => { if (pending?.id === id) cancelWebKeyboard(); };
  const observer = new MutationObserver(records => {
    if (pending?.id !== id) return;
    if (invalidated(records, pending) || !eligible(node) || isSecret(node) !== secret ||
        (!secret && node.value !== value)) revoke();
  });
  pending = {id, node, secret, stableType, value: secret ? null : value, events, observer};
  try {
    for (const name of ["blur", "aurora-blur", "input", "change"]) {
      node.addEventListener(name, revoke, {signal: events.signal});
    }
    window.addEventListener("pagehide", revoke, {signal: events.signal});
    observer.observe(document.body, {subtree: true, childList: true, attributes: true,
      attributeFilter: ["type", "disabled", "readonly", "autocomplete", "data-decky-secret", "data-decky-focus",
        "inert", "hidden", "aria-hidden", "aria-disabled", "aria-readonly", "value", "name", "id", "maxlength",
        "aria-label", "placeholder"]});
    if (stableType !== undefined) {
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
  const stale = invalidated(pending.observer.takeRecords(), pending);
  const {node, secret, value: original} = detach();
  const {value, caret} = reply;
  if ("cancel" in reply || stale || !eligible(node) || isSecret(node) !== secret ||
      (!secret && node.value !== original) || !safeText(value) ||
      (node.maxLength >= 0 && value.length > node.maxLength) || !boundary(value, caret)) {
    change(null);
    return;
  }
  change(value);
  if (!secret && !pending && eligible(node) && node.value === value) {
    try { node.setSelectionRange(caret, caret); } catch {}
  }
  if (reply.submit !== false) {
    dispatchEnterSubmit(node);
  }
}
