// The focus module owns activation and React's value setter. This module
// binds one asynchronous reply to that exact element and original value.
import {readOnly, visible} from "./ui/runtime.js";

let serial = 0, pending = null;
const send = packet => window.webkit.messageHandlers.aurora.postMessage(JSON.stringify(packet));
const safeText = text => typeof text === "string" && text.length <= 4096 &&
  !/[\u0000-\u001f\u007f-\u009f\u2028\u2029\ud800-\udfff]/u.test(text);
const boundary = (text, offset) => Number.isInteger(offset) && offset >= 0 && offset <= text.length &&
  !(offset < text.length && /[\udc00-\udfff]/.test(text[offset]));

function eligible(node) {
  if (!visible || readOnly || !node?.isConnected || node.ownerDocument !== document ||
      !(node instanceof HTMLInputElement || node instanceof HTMLTextAreaElement) ||
      !["text", "search", "textarea"].includes(node.type) || node.readOnly ||
      node.closest("[data-decky-secret],[hidden],[inert],:disabled,[aria-hidden=true],[aria-disabled=true],[aria-readonly=true]") ||
      !node.hasAttribute("data-decky-focus") || !node.getClientRects().length) return false;
  const style = getComputedStyle(node);
  if (style.visibility !== "visible" || (style.webkitTextSecurity && style.webkitTextSecurity !== "none")) return false;
  const hint = (node.getAttribute("autocomplete") || "").trim().toLowerCase();
  if (!["", "on", "off"].includes(hint)) return false;
  // Check field purpose before reading the value, even for plain text inputs.
  const sensitive = /password|passcode|mot[ -]?de[ -]?passe|contrase(?:ñ|n)a|парол[ьяею]|user.?name|account|login|one.?time|api.?key|token|secret|(?:^|\W)(?:pin|otp|cvv|cvc)(?:$|\W)|密码|口令|密钥|令牌|验证码|账号|账户|用户名/i;
  return ![node.name, node.id, node.placeholder, node.getAttribute("aria-label")].some(s => s && sensitive.test(s));
}

// React can detach and reinsert the same node, or retarget it, before
// MutationObserver runs. A synchronous reply must also see these changes.
function invalidated(records, node) {
  return records.some(record => {
    if (record.type === "childList") {
      return [...record.removedNodes].some(removed => removed.contains(node));
    }
    return record.target === node && ["type", "data-decky-focus", "data-decky-secret", "autocomplete",
      "disabled", "readonly", "name", "id", "maxlength"].includes(record.attributeName);
  });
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
  const {value, selectionStart, selectionEnd, maxLength} = node;
  if (!safeText(value) || (maxLength >= 0 && value.length > maxLength) ||
      !boundary(value, selectionStart) || !boundary(value, selectionEnd) || selectionStart > selectionEnd) return false;

  const id = ++serial;
  const events = new AbortController();
  const revoke = () => { if (pending?.id === id) cancelWebKeyboard(); };
  const observer = new MutationObserver(records => {
    if (pending?.id !== id) return;
    if (invalidated(records, node) || !eligible(node) || node.value !== value) revoke();
  });
  pending = {id, node, value, events, observer};
  try {
    for (const name of ["blur", "aurora-blur", "input", "change"]) {
      node.addEventListener(name, revoke, {signal: events.signal});
    }
    window.addEventListener("pagehide", revoke, {signal: events.signal});
    observer.observe(document.body, {subtree: true, childList: true, attributes: true,
      attributeFilter: ["type", "disabled", "readonly", "autocomplete", "data-decky-secret", "data-decky-focus",
        "inert", "hidden", "aria-hidden", "aria-disabled", "aria-readonly", "value", "name", "id", "maxlength",
        "aria-label", "placeholder"]});
    send({type: "keyboard", id, secret: false, value, selectionStart, selectionEnd, maxLength,
      inputType: node.type === "search" ? "search" : "text"});
    return true;
  } catch {
    if (pending?.id === id) detach();
    return false;
  }
}

export function finishWebKeyboard(reply, change) {
  if (!pending || reply?.id !== pending.id) return;
  // Consume before firing any event. A React callback can open a new editor.
  const stale = invalidated(pending.observer.takeRecords(), pending.node);
  const {node, value: original} = detach();
  const {value, caret} = reply;
  if ("cancel" in reply || stale || !eligible(node) || node.value !== original || !safeText(value) ||
      (node.maxLength >= 0 && value.length > node.maxLength) || !boundary(value, caret)) {
    change(null);
    return;
  }
  change(value);
  if (!pending && eligible(node) && node.value === value) node.setSelectionRange(caret, caret);
}
