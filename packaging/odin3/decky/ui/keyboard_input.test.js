// Run with: node --test packaging/odin3/decky/ui/keyboard_input.test.js
import assert from "node:assert/strict";
import {afterEach, beforeEach, test} from "node:test";
import {
  ADMITTED_INPUT_TYPES,
  captureInputIdentity,
  clampInputValue,
  commitControlledValue,
  isInvalidatedMutationBatch,
  isSafeSingleLineText,
  isUtf16Boundary,
  normalizeSelectionBounds,
  resolveCommitTarget,
} from "./keyboard_input.js";

const previousGlobals = new Map();

class MockInputBase extends EventTarget {
  isConnected = true;
  disabled = false;
  readOnly = false;
  maxLength = -1;
  selectionStart = 0;
  selectionEnd = 0;
  #rawValue = "";
  attrs = new Map([["data-decky-focus", ""]]);
  records = [];

  get value() {
    return this.#rawValue;
  }
  set value(v) {
    this.#rawValue = String(v);
  }
  get type() {
    return (this.getAttribute("type") ?? "text").toLowerCase();
  }
  set type(v) {
    this.setAttribute("type", v);
  }
  get name() {
    return this.getAttribute("name") ?? "";
  }
  set name(v) {
    this.setAttribute("name", v);
  }
  getAttribute(key) {
    return this.attrs.has(key) ? this.attrs.get(key) : null;
  }
  hasAttribute(key) {
    return this.attrs.has(key);
  }
  setAttribute(key, value) {
    const oldValue = this.getAttribute(key);
    this.records.push({type: "attributes", target: this, attributeName: key, oldValue});
    this.attrs.set(key, String(value));
  }
  removeAttribute(key) {
    if (!this.hasAttribute(key)) return;
    const oldValue = this.getAttribute(key);
    this.records.push({type: "attributes", target: this, attributeName: key, oldValue});
    this.attrs.delete(key);
  }
  setSelectionRange(start, end) {
    this.selectionStart = start;
    this.selectionEnd = end;
  }
  takeRecords() {
    return this.records.splice(0);
  }
}

class MockHTMLInputElement extends MockInputBase {
  tagName = "INPUT";
}

class MockHTMLTextAreaElement extends MockInputBase {
  tagName = "TEXTAREA";
  get type() {
    return "textarea";
  }
}

function react19ControlledReconcile(node, typeAttr, nameAttr = null) {
  node.setAttribute("name", "");
  if (typeAttr == null) node.removeAttribute("type");
  else node.setAttribute("type", typeAttr);
  if (nameAttr == null) node.removeAttribute("name");
  else node.setAttribute("name", nameAttr);
}

beforeEach(() => {
  for (const [key, val] of [
    ["HTMLInputElement", MockHTMLInputElement],
    ["HTMLTextAreaElement", MockHTMLTextAreaElement],
  ]) {
    previousGlobals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, {configurable: true, value: val});
  }
});

afterEach(() => {
  for (const [key, desc] of previousGlobals) {
    if (desc) Object.defineProperty(globalThis, key, desc);
    else delete globalThis[key];
  }
  previousGlobals.clear();
});

test("Clash URL, number, email, tel, password, and secret inputs survive 1..N React 19 re-renders", () => {
  for (const {typeAttr, secret, nameAttr} of [
    {typeAttr: "url", secret: false, nameAttr: null},
    {typeAttr: "text", secret: false, nameAttr: null},
    {typeAttr: "search", secret: false, nameAttr: null},
    {typeAttr: "email", secret: false, nameAttr: null},
    {typeAttr: "number", secret: false, nameAttr: null},
    {typeAttr: "tel", secret: false, nameAttr: null},
    {typeAttr: "password", secret: true, nameAttr: null},
    {typeAttr: "text", secret: true, nameAttr: null}, // Clash 用户名 (secret regex)
    {typeAttr: "url", secret: false, nameAttr: "webdav_url"},
    {typeAttr: null, secret: false, nameAttr: null},
  ]) {
    const field = new MockHTMLInputElement();
    if (typeAttr != null) field.setAttribute("type", typeAttr);
    if (nameAttr != null) field.setAttribute("name", nameAttr);
    field.takeRecords();

    const identity = captureInputIdentity(field, secret);
    // Simulate 3 back-to-back React 19 controlled-input renders in ONE MutationObserver batch
    // (e.g. Clash 1s status poll + telemetry update arriving before observer microtask drains).
    for (let i = 0; i < 3; i++) {
      react19ControlledReconcile(field, typeAttr, nameAttr);
    }
    assert.equal(
      isInvalidatedMutationBatch(field.takeRecords(), identity),
      false,
      `benign React 19 reconcile must not revoke type=${typeAttr} secret=${secret} name=${nameAttr}`,
    );
  }
});

test("security fail-closed: type transit, non-empty name transit, unpaired name, removal, and protected attrs still revoke", () => {
  const cases = [
    ["url -> password -> url transit", field => {
      field.setAttribute("type", "password");
      field.setAttribute("type", "url");
    }],
    ["url -> text type change", field => {
      field.setAttribute("type", "text");
    }],
    ["transient non-empty name", field => {
      field.setAttribute("name", "account");
      field.removeAttribute("name");
    }],
    ["unpaired empty name write", field => {
      field.setAttribute("name", "");
    }],
    ["changed name to query", field => {
      field.setAttribute("name", "query");
    }],
    ["readonly transit", field => {
      field.setAttribute("readonly", "");
      field.removeAttribute("readonly");
    }],
    ["disabled transit", field => {
      field.setAttribute("disabled", "");
      field.removeAttribute("disabled");
    }],
    ["data-decky-secret added", field => {
      field.setAttribute("data-decky-secret", "");
    }],
    ["data-decky-focus removed", field => {
      field.removeAttribute("data-decky-focus");
    }],
    ["autocomplete changed", field => {
      field.setAttribute("autocomplete", "current-password");
    }],
    ["id changed", field => {
      field.setAttribute("id", "other");
    }],
    ["maxlength changed", field => {
      field.setAttribute("maxlength", "12");
    }],
    ["DOM node detached and reinserted", field => {
      field.records.push({
        type: "childList",
        removedNodes: [{contains: n => n === field}],
      });
    }],
  ];

  for (const [label, mutate] of cases) {
    const field = new MockHTMLInputElement();
    field.setAttribute("type", "url");
    field.takeRecords();
    const identity = captureInputIdentity(field, false);
    react19ControlledReconcile(field, "url", null);
    mutate(field);
    assert.equal(
      isInvalidatedMutationBatch(field.takeRecords(), identity),
      true,
      `must revoke on: ${label}`,
    );
  }
});

test("strictLegacyStableType option preserves legacy text/search-only exemption when explicitly requested", () => {
  const field = new MockHTMLInputElement();
  field.setAttribute("type", "url");
  field.takeRecords();
  const identity = captureInputIdentity(field, false);
  react19ControlledReconcile(field, "url", null);
  const records = field.takeRecords();
  assert.equal(isInvalidatedMutationBatch(records, identity), false);
  assert.equal(isInvalidatedMutationBatch(records, identity, {strictLegacyStableType: true}), true);
});

test("normalizeSelectionBounds handles null selection safely and rejects split surrogates", () => {
  const urlNode = {selectionStart: null, selectionEnd: null};
  assert.deepEqual(
    normalizeSelectionBounds(urlNode, "http://127.0.0.1:40597/agy-test-sub-1.yaml"),
    {selectionStart: 0, selectionEnd: 42},
  );
  const partialNode = {selectionStart: 4, selectionEnd: null};
  assert.deepEqual(normalizeSelectionBounds(partialNode, "abcdef"), {selectionStart: 4, selectionEnd: 4});
  // Throwing getter (e.g. HTML5 number input on strict WebKit).
  const throwingNode = {
    get selectionStart() { throw new Error("InvalidStateError"); },
    get selectionEnd() { throw new Error("InvalidStateError"); },
  };
  assert.deepEqual(normalizeSelectionBounds(throwingNode, "120"), {selectionStart: 0, selectionEnd: 3});
  // Split surrogate pair in "A😀中" (offset 2 is low surrogate).
  assert.equal(normalizeSelectionBounds({selectionStart: 2, selectionEnd: 2}, "A😀中"), null);
  assert.equal(normalizeSelectionBounds({selectionStart: 3, selectionEnd: 1}, "A😀中"), null);
  assert.equal(normalizeSelectionBounds({selectionStart: 0, selectionEnd: 99}, "A😀中"), null);
});

test("resolveCommitTarget recovers from cleared focus.editing while failing closed on mismatched target", () => {
  const inputA = new MockHTMLInputElement();
  const inputB = new MockHTMLInputElement();
  const eligible = node => node.isConnected && node.hasAttribute("data-decky-focus");

  // Normal case: editing === pendingNode === currentFocus.
  assert.equal(resolveCommitTarget(inputA, inputA, inputA, eligible), inputA);
  // QA-AGY009 race case: beginPadInput() cleared focus.editing to null while pendingNode kept focus.
  assert.equal(resolveCommitTarget(inputA, null, inputA, eligible), inputA);
  // Fail-closed: focus.editing points to a DIFFERENT node.
  assert.equal(resolveCommitTarget(inputA, inputB, inputA, eligible), null);
  // Fail-closed: focus moved away from pendingNode.
  assert.equal(resolveCommitTarget(inputA, null, inputB, eligible), null);
  // Fail-closed: pendingNode lost eligibility.
  inputA.removeAttribute("data-decky-focus");
  assert.equal(resolveCommitTarget(inputA, inputA, inputA, eligible), null);
});

test("commitControlledValue updates React 19 controlled input via prototype setter + _valueTracker + flushSync", () => {
  const field = new MockHTMLInputElement();
  field.setAttribute("type", "url");
  field.value = "";

  // Simulate React 19's instance-level value tracker wrapper:
  // React shadows `node.value` on the instance so direct `node.value = x` updates
  // `trackerValue` and causes React's `updateValueIfChanged` to IGNORE `input`!
  let trackerValue = "";
  const protoDesc = Object.getOwnPropertyDescriptor(MockInputBase.prototype, "value");
  field._valueTracker = {
    getValue: () => trackerValue,
    setValue: v => { trackerValue = String(v); },
  };
  Object.defineProperty(field, "value", {
    configurable: true,
    get() { return protoDesc.get.call(this); },
    set(v) {
      trackerValue = String(v);
      protoDesc.set.call(this, v);
    },
  });

  // Simulate React's onChange listener (fires ONLY when trackerValue !== node.value).
  let reactState = "";
  const events = [];
  let flushed = 0;
  field.addEventListener("input", e => {
    events.push({type: e.type, bubbles: e.bubbles, composed: e.composed, value: field.value});
    if (trackerValue !== field.value) {
      trackerValue = field.value;
      reactState = field.value;
    }
  });
  field.addEventListener("change", e => {
    events.push({type: e.type, bubbles: e.bubbles, value: field.value});
    // React ignores duplicate change because trackerValue already equals field.value.
    if (trackerValue !== field.value) {
      trackerValue = field.value;
      reactState = field.value;
    }
  });

  const url = "http://127.0.0.1:40597/agy-test-sub-1.yaml";
  const result = commitControlledValue(field, url, {
    caret: url.length,
    secret: false,
    flushSync: fn => { flushed++; fn(); },
  });

  assert.deepEqual(result, {committed: true, value: url, domMatched: true, changed: true});
  assert.equal(flushed, 1);
  assert.equal(field.value, url);
  assert.equal(reactState, url, "React controlled state MUST receive the committed URL");
  assert.deepEqual([field.selectionStart, field.selectionEnd], [url.length, url.length]);
  assert.deepEqual(events.map(e => e.type), ["input", "change"]);
  assert.equal(events[0].bubbles, true);
  assert.equal(events[0].composed, true);
});

test("commitControlledValue supports textarea, maxLength UTF-16 clamping, InvalidStateError, and secret re-entry", () => {
  // 1. Textarea + maxLength without splitting surrogate pair ("A😀" has length 3; maxLength=2 -> "A").
  const area = new MockHTMLTextAreaElement();
  area.maxLength = 2;
  const resArea = commitControlledValue(area, "A😀中", {caret: 1});
  assert.equal(resArea.committed, true);
  assert.equal(resArea.value, "A");
  assert.equal(area.value, "A");
  assert.equal(clampInputValue("A😀", 2), "A");

  // 2. HTML5 email/number throwing InvalidStateError on setSelectionRange.
  const num = new MockHTMLInputElement();
  num.setAttribute("type", "number");
  num.setSelectionRange = () => { throw new Error("InvalidStateError"); };
  const resNum = commitControlledValue(num, "7890", {caret: 4});
  assert.equal(resNum.committed, true);
  assert.equal(num.value, "7890");

  // 3. Secret field keeps caret untouched and notifies React even on same-value overwrite.
  const pwd = new MockHTMLInputElement();
  pwd.setAttribute("type", "password");
  pwd.value = "s3cr3t";
  let tracker = "s3cr3t";
  pwd._valueTracker = {
    getValue: () => tracker,
    setValue: v => { tracker = String(v); },
  };
  let secretNotified = 0;
  let selectionCalled = false;
  pwd.setSelectionRange = () => { selectionCalled = true; };
  pwd.addEventListener("input", () => {
    if (tracker !== pwd.value) {
      tracker = pwd.value;
      secretNotified++;
    }
  });
  const resPwd = commitControlledValue(pwd, "s3cr3t", {caret: 6, secret: true});
  assert.equal(resPwd.committed, true);
  assert.equal(secretNotified, 1);
  assert.equal(selectionCalled, false);
});

test("helpers validate single-line text, UTF-16 boundaries, and admitted types", () => {
  assert.ok(ADMITTED_INPUT_TYPES.includes("url"));
  assert.ok(ADMITTED_INPUT_TYPES.includes("password"));
  assert.equal(isSafeSingleLineText("http://127.0.0.1:40597/agy-test-dav/backup.zip"), true);
  assert.equal(isSafeSingleLineText("line1\nline2"), false);
  assert.equal(isSafeSingleLineText("a\u{2028}b"), false);
  assert.equal(isUtf16Boundary("A😀中", 1), true);
  assert.equal(isUtf16Boundary("A😀中", 2), false);
  assert.equal(isUtf16Boundary("A😀中", 3), true);
});
