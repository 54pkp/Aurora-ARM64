// Modular WebInput DOM/React-19 input reconciliation & controlled value delivery
// helpers for Decky plugin views (W91-A4 / QA-AGY009).
//
// Fixes two root causes observed on Decky Clash ARM64 (`订阅链接` & `WebDAV 文件 URL`):
// 1. React DOM 19 controlled-input reconciliation writes `name=""`, `type=<same>`,
//    and restores/removes `name` on every parent re-render (e.g. Clash 1s status
//    polling or host telemetry updates). Previously `keyboard.js` only exempted
//    un-named non-secret `text`/`search` inputs and capped `nameWrites <= 2`,
//    immediately revoking open WebInput sessions on `url`/`email`/`number`/`tel`,
//    `password`/secret fields, named inputs, or multi-render batches.
// 2. React 16-19 controlled `<input>`/`<textarea>` updates require the native
//    prototype value setter + `_valueTracker.setValue(...)` synchronization +
//    synchronous `flushSync` commit of bubbling/composed `input` (and `change`)
//    events BEFORE Enter submit dispatch, plus recovery when `focus.js`'s
//    transient `editing` ref was cleared while `keyboard.js`'s verified `pending`
//    session remained intact.

export const ADMITTED_INPUT_TYPES = Object.freeze([
  "text",
  "search",
  "password",
  "textarea",
  "url",
  "email",
  "number",
  "tel",
]);

const HARD_INVALIDATING_ATTRS = new Set([
  "data-decky-focus",
  "data-decky-secret",
  "autocomplete",
  "disabled",
  "readonly",
  "id",
  "maxlength",
]);

export function isSafeSingleLineText(text) {
  return (
    typeof text === "string" &&
    text.length <= 4096 &&
    !/[\u0000-\u001f\u007f-\u009f\u2028\u2029\ud800-\udfff]/u.test(text)
  );
}

export function isUtf16Boundary(text, offset) {
  return (
    typeof text === "string" &&
    Number.isInteger(offset) &&
    offset >= 0 &&
    offset <= text.length &&
    !(offset < text.length && /[\udc00-\udfff]/.test(text[offset]))
  );
}

/**
 * Clamp and validate UTF-16 selection bounds for all admitted HTML5 input types.
 * Returns `{selectionStart, selectionEnd}` or `null` (fail closed on split
 * surrogates, negative indices, or inverted ranges).
 */
export function normalizeSelectionBounds(node, value) {
  if (typeof value !== "string") return null;
  let selectionStart = null;
  let selectionEnd = null;
  try {
    selectionStart = node?.selectionStart ?? null;
    selectionEnd = node?.selectionEnd ?? null;
  } catch {
    selectionStart = null;
    selectionEnd = null;
  }
  if (selectionStart == null && selectionEnd == null) {
    selectionStart = 0;
    selectionEnd = value.length;
  } else if (selectionStart == null) {
    selectionStart = selectionEnd;
  } else if (selectionEnd == null) {
    selectionEnd = selectionStart;
  }
  if (
    !isUtf16Boundary(value, selectionStart) ||
    !isUtf16Boundary(value, selectionEnd) ||
    selectionStart > selectionEnd
  ) {
    return null;
  }
  return {selectionStart, selectionEnd};
}

function isHtmlInputNode(node) {
  if (!node || typeof node !== "object") return false;
  const InputCtor = globalThis.HTMLInputElement;
  const AreaCtor = globalThis.HTMLTextAreaElement;
  if (typeof AreaCtor === "function" && node instanceof AreaCtor) return false;
  if (typeof InputCtor === "function") return node instanceof InputCtor;
  return String(node.tagName || "").toUpperCase() === "INPUT";
}

function isHtmlTextAreaNode(node) {
  if (!node || typeof node !== "object") return false;
  const AreaCtor = globalThis.HTMLTextAreaElement;
  if (typeof AreaCtor === "function") return node instanceof AreaCtor;
  return String(node.tagName || "").toUpperCase() === "TEXTAREA";
}

/**
 * Snapshot immutable DOM identity at WebInput open time so MutationObserver
 * checks can distinguish benign React 19 controlled-input reconciliation from
 * real element detachment, repurposing, or security-attribute changes.
 */
export function captureInputIdentity(node, secret) {
  const isHtmlInput = isHtmlInputNode(node);
  const typeAttr = typeof node?.getAttribute === "function" ? node.getAttribute("type") : null;
  const nameAttr = typeof node?.getAttribute === "function" ? node.getAttribute("name") : null;
  const effectiveType = typeof node?.type === "string" ? node.type : "";
  const admittedType = ADMITTED_INPUT_TYPES.includes(effectiveType);
  const canReconcileTypeName =
    isHtmlInput &&
    admittedType &&
    (typeAttr === null || typeAttr.toLowerCase() === effectiveType);
  return Object.freeze({
    node,
    secret: Boolean(secret),
    isHtmlInput,
    typeAttr,
    effectiveType,
    nameAttr,
    canReconcileTypeName,
  });
}

/**
 * Inspect MutationObserver records for an active WebInput session.
 *
 * Returns `true` (invalidated -> must revoke) on ANY:
 * - DOM removal/detachment of `node` or an ancestor containing `node`
 * - Security/focus/constraint attribute mutation (`data-decky-focus`,
 *   `data-decky-secret`, `autocomplete`, `disabled`, `readonly`, `id`, `maxlength`)
 * - Actual or transient `type` change (e.g. `url -> password -> url`)
 * - Actual, transient non-empty, or unpaired `name` write
 *
 * Returns `false` (safe -> keep OSK open) for 1..N complete React 19 controlled
 * `<input>` reconciliation cycles (`name=""`, identical `type`, restore `name`)
 * across all admitted HTML5 input types (`text`, `search`, `url`, `email`,
 * `number`, `tel`, `password`).
 */
export function isInvalidatedMutationBatch(records, identity, options = {}) {
  if (!identity?.node || !Array.isArray(records)) return true;
  const {node, typeAttr, effectiveType, nameAttr, canReconcileTypeName} = identity;
  const strictLegacy = options.strictLegacyStableType === true;
  const currentTypeAttr = typeof node.getAttribute === "function" ? node.getAttribute("type") : null;
  const currentNameAttr = typeof node.getAttribute === "function" ? node.getAttribute("name") : null;

  const allowReconcile =
    canReconcileTypeName &&
    currentTypeAttr === typeAttr &&
    node.type === effectiveType &&
    currentNameAttr === nameAttr &&
    (!strictLegacy || (!identity.secret && ["text", "search"].includes(effectiveType) && nameAttr === null));

  // Track paired React 19 name reconciliation:
  //   step 0 (idle) -> write `name=""` with oldValue === nameAttr -> step 1 (open)
  //   step 1 (open) -> restore/remove `name` with oldValue === "" -> step 0 (idle)
  // If nameAttr was already "", either a 1-write no-op or 2-write pair has oldValue === "".
  let namePairOpen = false;
  let nameWrites = 0;

  for (const record of records) {
    if (!record) continue;
    if (record.type === "childList") {
      if (record.removedNodes && [...record.removedNodes].some(removed =>
        removed === node || (typeof removed?.contains === "function" && removed.contains(node))
      )) {
        return true;
      }
      continue;
    }
    if (record.target !== node) continue;
    const {attributeName, oldValue} = record;
    if (HARD_INVALIDATING_ATTRS.has(attributeName)) {
      return true;
    }
    if (attributeName === "type") {
      if (!allowReconcile || oldValue !== typeAttr) {
        return true;
      }
      continue;
    }
    if (attributeName === "name") {
      if (!allowReconcile) return true;
      nameWrites++;
      if (strictLegacy && nameWrites > 2) return true;
      if (nameAttr === "") {
        // Already empty name attribute: any mutation with oldValue !== "" proves
        // transient non-empty name retargeting.
        if (oldValue !== "") return true;
      } else if (!namePairOpen) {
        if (oldValue !== nameAttr) return true;
        namePairOpen = true;
      } else {
        if (oldValue !== "") return true;
        namePairOpen = false;
      }
      continue;
    }
  }

  return namePairOpen;
}

/**
 * Resolve the authoritative DOM target when committing a verified WebInput reply.
 *
 * Prevents silent empty commits when `focus.js`'s transient `editing` reference
 * was cleared (e.g. by a racing `beginPadInput()` or offscreen WebKit blur) while
 * `keyboard.js`'s verified `pending.node` is still focused and eligible.
 * Fails closed (`null`) if `focusEditingNode` points to a DIFFERENT element.
 */
export function resolveCommitTarget(pendingNode, focusEditingNode, currentFocusNode, isEligibleFn) {
  if (!pendingNode || typeof isEligibleFn !== "function") return null;
  if (focusEditingNode != null && focusEditingNode !== pendingNode) return null;
  const target = focusEditingNode ?? pendingNode;
  if (currentFocusNode != null && currentFocusNode !== target) return null;
  if (!isEligibleFn(target)) return null;
  return target;
}

function resolveNativeValueSetter(node) {
  const isArea = isHtmlTextAreaNode(node);
  const Ctor = isArea ? globalThis.HTMLTextAreaElement : globalThis.HTMLInputElement;
  let proto = Ctor?.prototype ?? (node ? Object.getPrototypeOf(node) : null);
  while (proto && proto !== Object.prototype) {
    const desc = Object.getOwnPropertyDescriptor(proto, "value");
    if (desc && typeof desc.set === "function") return desc.set;
    proto = Object.getPrototypeOf(proto);
  }
  return null;
}

/**
 * Clamp `rawValue` to `node.maxLength` UTF-16 units without retaining a lone
 * trailing high surrogate (`U+D800..U+DBFF`).
 */
export function clampInputValue(rawValue, maxLength) {
  if (typeof rawValue !== "string") return "";
  const clipped = Number.isInteger(maxLength) && maxLength >= 0
    ? rawValue.slice(0, maxLength)
    : rawValue;
  return clipped.replace(/[\uD800-\uDBFF]$/, "");
}

/**
 * Commit a verified WebInput string into a React 16/17/18/19 controlled
 * `<input>` or `<textarea>` deterministically.
 *
 * Steps:
 * 1. Clamp value to `maxLength` without splitting UTF-16 surrogate pairs.
 * 2. Snapshot pre-edit DOM value (kept local, never logged) and apply new value
 *    via `Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set`.
 * 3. Synchronize React's internal `_valueTracker` (`setValue(...)`) so React's
 *    `updateValueIfChanged` is guaranteed to invoke controlled `onChange`.
 * 4. Inside `options.flushSync` (when supplied), dispatch bubbling+composed
 *    `input` event so React state updates synchronously BEFORE any Enter submit.
 * 5. Dispatch bubbling `change` event (unless `dispatchChange === false`) for
 *    native DOM listeners without double-firing React's `onChange`.
 * 6. Restore caret via `setSelectionRange(caret, caret)` safely (`try/catch`
 *    for HTML5 `email`/`number` InvalidStateError) when `!secret`.
 */
export function commitControlledValue(node, rawValue, options = {}) {
  const {
    caret = null,
    secret = false,
    flushSync = null,
    dispatchChange = true,
    onDirty = null,
    forceNotifyOnSameSecret = true,
  } = options;

  if (!node || !node.isConnected || node.disabled || node.readOnly || typeof rawValue !== "string") {
    return {committed: false, value: null, domMatched: false, changed: false};
  }

  const value = clampInputValue(rawValue, node.maxLength);
  let previousValue;
  try {
    previousValue = node.value;
  } catch {
    previousValue = "";
  }
  const changed = previousValue !== value;

  const applyDomAndEvents = () => {
    const nativeSetter = resolveNativeValueSetter(node);
    if (nativeSetter) {
      nativeSetter.call(node, value);
    } else {
      node.value = value;
    }

    // Ensure React's internal input value tracker observes the transition.
    const tracker = node._valueTracker;
    if (tracker && typeof tracker.setValue === "function") {
      if (changed) {
        tracker.setValue(String(previousValue ?? ""));
      } else if (secret && forceNotifyOnSameSecret) {
        tracker.setValue("\0" + value);
      }
    }

    if (typeof node.dispatchEvent === "function") {
      const InputEvt = typeof Event === "function" ? Event : null;
      if (InputEvt) {
        node.dispatchEvent(new InputEvt("input", {bubbles: true, composed: true}));
        if (dispatchChange && node.isConnected) {
          node.dispatchEvent(new InputEvt("change", {bubbles: true}));
        }
      }
    }
  };

  if (typeof flushSync === "function") {
    flushSync(applyDomAndEvents);
  } else {
    applyDomAndEvents();
  }

  if (typeof onDirty === "function") {
    onDirty();
  }

  let domMatched = false;
  try {
    domMatched = node.value === value;
  } catch {
    domMatched = false;
  }

  if (!secret && domMatched && Number.isInteger(caret) && caret >= 0 && caret <= value.length) {
    try {
      node.setSelectionRange?.(caret, caret);
    } catch {
      // HTML5 email/number inputs throw InvalidStateError on setSelectionRange.
    }
  }

  return {committed: true, value, domMatched, changed};
}
