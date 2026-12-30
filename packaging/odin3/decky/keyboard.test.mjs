// Run with node --test keyboard.test.mjs. No browser, accounts or plugin code.
import assert from "node:assert/strict";
import {getEventListeners} from "node:events";
import {afterEach, beforeEach, test} from "node:test";
import {cancelWebKeyboard, finishWebKeyboard, requestWebKeyboard} from "./keyboard.js";
import {configure} from "./ui/runtime.js";
import {commitControlledValue} from "./ui/keyboard_input.js";
import {change as focusChange} from "./ui/focus.js";

const packets = [];
const observers = new Set();
const previous = new Map();
class Observer {
  records = [];
  registrations = new Map();
  constructor(callback) { this.callback = callback; }
  observe(root, options) { this.registrations.set(root, options); observers.add(this); }
  deliver() { this.callback(this.takeRecords()); }
  takeRecords() { return this.records.splice(0); }
  disconnect() { observers.delete(this); }
}
class Field extends EventTarget {
  ownerDocument = document;
  isConnected = true;
  attrs = new Map([["data-decky-focus", ""]]);
  value = "A😀中";
  selectionStart = 1;
  selectionEnd = 3;
  maxLength = -1;
  get type() { return this.getAttribute("type") ?? "text"; }
  set type(value) { this.setAttribute("type", value); }
  get name() { return this.getAttribute("name") ?? ""; }
  set name(value) { this.setAttribute("name", value); }
  getAttribute(key) { return this.attrs.get(key) ?? null; }
  hasAttribute(key) { return this.attrs.has(key); }
  recordAttribute(key) {
    for (const observer of observers) {
      const registrations = [...observer.registrations].filter(([root, options]) =>
        (root === this || (root === document.body && options.subtree)) && options.attributeFilter.includes(key));
      if (!registrations.length) continue;
      // Overlapping observed targets still generate one record per observer.
      observer.records.push({type: "attributes", target: this, attributeName: key,
        oldValue: registrations.some(([, options]) => options.attributeOldValue) ? this.getAttribute(key) : null});
    }
  }
  setAttribute(key, value) {
    this.recordAttribute(key); // Setting the same value still queues a MutationRecord.
    this.attrs.set(key, String(value));
  }
  removeAttribute(key) {
    if (!this.hasAttribute(key)) return;
    this.recordAttribute(key);
    this.attrs.delete(key);
  }
  closest(selector) {
    if (this.disabled && selector.includes(":disabled")) return this;
    return [...this.attrs.keys()].some(key => selector.includes("[" + key + "]")) ? this : null;
  }
  getClientRects() { return [{}]; }
  setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; }
}

beforeEach(() => {
  configure({context: {}});
  packets.length = 0;
  const win = new EventTarget();
  win.webkit = {messageHandlers: {aurora: {postMessage: raw => packets.push(JSON.parse(raw))}}};
  const mocks = {
    window: win, document: {body: {}}, HTMLInputElement: Field, HTMLTextAreaElement: class extends Field {},
    getComputedStyle: node => ({visibility: "visible", webkitTextSecurity: node.mask}),
    MutationObserver: Observer,
  };
  for (const [name, value] of Object.entries(mocks)) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, {configurable: true, value});
  }
});

afterEach(() => {
  cancelWebKeyboard();
  assert.equal(observers.size, 0);
  assert.equal(getEventListeners(window, "pagehide").length, 0);
  for (const [name, descriptor] of previous) {
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete globalThis[name];
  }
});

function open(node) {
  assert.equal(requestWebKeyboard(node), true);
  const packet = packets.at(-1);
  assert.ok(Number.isSafeInteger(packet.id) && packet.id > 0);
  return packet.id;
}

// Synthetic acknowledgements only for tests that isolate the bridge from
// focus.js; the legacy owner regressions below exercise the real focus.change.
const confirmedWrite = () => ({committed: true, domMatched: true, ownerMatched: true,
  stillOwned: () => true});

test("posts a UTF-16 selection and applies the matching Rust reply once", () => {
  const field = new Field();
  const id = open(field);
  assert.deepEqual(packets, [{type: "keyboard", id, value: "A😀中", secret: false,
    selectionStart: 1, selectionEnd: 3, maxLength: -1, inputType: "text", domAckVersion: 1}]);
  const reply = {id, value: "A游戏中", caret: 3};
  const changes = [];
  const apply = value => {
    changes.push(value);
    field.value = value;
    field.dispatchEvent(new Event("input"));
    return confirmedWrite();
  };
  finishWebKeyboard(reply, apply);
  finishWebKeyboard(reply, apply);
  assert.deepEqual(changes, ["A游戏中"]);
  assert.deepEqual([field.selectionStart, field.selectionEnd], [3, 3]);
  assert.equal(packets.length, 1);
});

test("password and protected fields use masked entry without reading existing value, while disabled/hidden/readOnly are refused", () => {
  for (const props of [{type: "password"}, {mask: "disc"},
    {name: "apiKey"}, {placeholder: "验证码"}, {id: "account"},
    {placeholder: "Mot de passe"}, {placeholder: "Contraseña"}, {placeholder: "Пароль"}]) {
    const field = Object.assign(new Field(), props);
    Object.defineProperty(field, "value", {get: () => assert.fail("read protected value")});
    const id = open(field);
    assert.deepEqual(packets.at(-1), {type: "keyboard", id, value: "", secret: true,
      selectionStart: 0, selectionEnd: 0, maxLength: -1, inputType: "password", domAckVersion: 1});
    const changes = [];
    finishWebKeyboard({id, value: "s3cr3t", caret: 6}, v => changes.push(v));
    assert.deepEqual(changes, ["s3cr3t"]);
  }
  for (const [name, value] of [["data-decky-secret", ""], ["autocomplete", "one-time-code"],
    ["autocomplete", "current-password"], ["aria-label", "用户名"]]) {
    const field = new Field();
    field.attrs.set(name, value);
    Object.defineProperty(field, "value", {get: () => assert.fail("read protected value")});
    const id = open(field);
    assert.equal(packets.at(-1).secret, true);
    assert.equal(packets.at(-1).inputType, "password");
    assert.equal(packets.at(-1).value, "");
    cancelWebKeyboard();
  }
  packets.length = 0;
  for (const props of [{readOnly: true}, {disabled: true}, {type: "hidden"}]) {
    const field = Object.assign(new Field(), props);
    Object.defineProperty(field, "value", {get: () => assert.fail("read refused value")});
    assert.equal(requestWebKeyboard(field), false);
  }
  for (const context of [{readOnly: true}, {visible: false}]) {
    configure({context});
    assert.equal(requestWebKeyboard(new Field()), false);
  }
  assert.deepEqual(packets, []);
});

test("moving focus or reopening the same node invalidates earlier ids", () => {
  const first = open(new Field());
  const second = Object.assign(new Field(), {type: "search"});
  const prior = open(second);
  const current = open(second);
  assert.ok(first < prior && prior < current);
  assert.equal(packets.at(-1).inputType, "search");
  assert.deepEqual(packets.filter(p => p.cancel), [first, prior].map(id => ({type: "keyboard", id, cancel: true})));
  for (const id of [first, prior, String(current), undefined]) {
    finishWebKeyboard({id, value: "old", caret: 3}, () => assert.fail("stale reply"));
  }
  const changes = [];
  finishWebKeyboard({id: current, value: "", caret: 0}, value => changes.push(value));
  assert.deepEqual(changes, [""]);
});

test("cancel consumes the reply without treating it as an empty replacement", () => {
  const id = open(new Field());
  const changes = [];
  finishWebKeyboard({id, cancel: true}, value => changes.push(value));
  finishWebKeyboard({id, value: "late", caret: 4}, value => changes.push(value));
  assert.deepEqual(changes, [null]);
  assert.equal(observers.size, 0);
});

for (const event of ["blur", "aurora-blur", "input", "change", "pagehide"]) {
  test(event + " revokes once and removes listeners without leaking the draft", () => {
    const field = new Field();
    const id = open(field);
    (event === "pagehide" ? window : field).dispatchEvent(new Event(event));
    cancelWebKeyboard();
    assert.equal(packets.length, 2);
    assert.deepEqual(packets[1], {type: "keyboard", id, cancel: true});
    assert.equal(observers.size, 0);
    for (const type of ["blur", "aurora-blur", "input", "change"]) {
      assert.equal(getEventListeners(field, type).length, 0);
    }
    finishWebKeyboard({id, value: "late", caret: 4}, () => assert.fail("late reply"));
  });
}

test("an outstanding reply cannot edit a hidden, changed or repurposed node", () => {
  for (const modify of [
    field => { field.value = "external"; },
    field => { field.isConnected = false; },
    field => { field.type = "password"; },
    field => field.attrs.delete("data-decky-focus"),
    field => field.attrs.set("data-decky-secret", ""),
    field => [...observers][0].records.push({type: "attributes", target: field, attributeName: "type"}),
    field => [...observers][0].records.push({type: "childList", removedNodes: [{contains: node => node === field}]}),
  ]) {
    const field = new Field();
    const id = open(field);
    modify(field);
    const results = [];
    finishWebKeyboard({id, value: "new", caret: 3}, value => results.push(value));
    assert.deepEqual(results, [null]);
  }
});

// React DOM 19 controlled-input updates temporarily clear name even when
// both type and value are unchanged and there is no name prop.
function rewriteControlledInput(field, type) {
  field.name = "";
  if (type == null) field.removeAttribute("type");
  else field.type = type;
  field.removeAttribute("name");
}

test("unchanged Store-style renders leave the same OSK request open", () => {
  for (const type of ["search", "text", undefined]) {
    const field = new Field();
    if (type) field.type = type;
    const id = open(field);
    const [observer] = observers;
    for (let tick = 0; tick < 3; tick++) {
      rewriteControlledInput(field, type);
      observer.deliver();
      assert.deepEqual(packets.at(-1), {
        type: "keyboard", id, value: field.value, secret: false,
        selectionStart: 1, selectionEnd: 3, maxLength: -1, inputType: type === "search" ? "search" : "text", domAckVersion: 1,
      });
    }
    finishWebKeyboard({id, value: "result", caret: 6}, text => { field.value = text; return confirmedWrite(); });
    assert.equal(field.value, "result");
    assert.equal(field.selectionStart, 6);
  }
  assert.equal(packets.filter(packet => packet.cancel).length, 0);
});

test("a synchronous Done reply accepts the complete no-op batch before observer delivery", () => {
  const field = Object.assign(new Field(), {type: "search"});
  const id = open(field);
  rewriteControlledInput(field, "search");
  const results = [];
  finishWebKeyboard({id, value: "query", caret: 5}, text => results.push(text));
  assert.deepEqual(results, ["query"]);
  assert.equal(packets.length, 1);
});

for (const delivery of ["observer", "reply"]) {
  test(`${delivery}: real state changes still revoke even with controlled-input rewrites`, () => {
    for (const [label, modify] of [
      ["changed type", field => { field.type = "text"; }],
      ["password transit", field => { field.type = "password"; field.type = "search"; }],
      ["actual name", field => { field.name = "query"; }],
      ["transient nonempty name", field => { field.name = "account"; field.removeAttribute("name"); }],
      ["incomplete name pair", field => { field.name = ""; }],
      ["unpaired extra name write", field => { rewriteControlledInput(field, "search"); field.name = ""; }],
      ["read-only transit", field => { field.setAttribute("readonly", ""); field.removeAttribute("readonly"); }],
      ["disabled transit", field => { field.setAttribute("disabled", ""); field.removeAttribute("disabled"); }],
      ["hidden", field => { field.setAttribute("hidden", ""); }],
      ["changed value", field => { field.value = "external"; }],
      ["replacement", field => { field.isConnected = false; }],
      ["same node detached and reinserted", (field, observer) => {
        observer.records.push({type: "childList", removedNodes: [{contains: node => node === field}]});
      }],
    ]) {
      const field = Object.assign(new Field(), {type: "search"});
      const id = open(field);
      const [observer] = observers;
      rewriteControlledInput(field, "search");
      modify(field, observer);
      if (delivery === "observer") {
        observer.deliver();
        assert.deepEqual(packets.at(-1), {type: "keyboard", id, cancel: true}, label);
        finishWebKeyboard({id, value: "late", caret: 4}, () => assert.fail(label));
      } else {
        const results = [];
        finishWebKeyboard({id, value: "late", caret: 4}, value => results.push(value));
        assert.deepEqual(results, [null], label);
      }
    }
  });
}

test("old values are recorded only for the eligible editor's type and name", () => {
  const field = Object.assign(new Field(), {type: "search"});
  const unrelated = Object.assign(new Field(), {type: "text"});
  field.setAttribute("value", "previous default");
  open(field);
  const [observer] = observers;
  field.setAttribute("value", "next default");
  unrelated.type = "password";
  field.type = "search";
  assert.deepEqual(observer.takeRecords().map(({attributeName, oldValue}) => [attributeName, oldValue]),
    [["value", null], ["type", null], ["type", "search"]]);
});

test("React 19 controlled-input reconciliation survives multiple cycles across named, url, and protected inputs", () => {
  for (const props of [{type: "text", name: "query"}, {type: "password", placeholder: "Access token"}, {type: "url"}]) {
    const field = Object.assign(new Field(), props);
    const id = open(field);
    const [observer] = observers;
    // Two complete React 19 reconciliation cycles in one observer batch stay open.
    for (let cycle = 0; cycle < 2; cycle++) {
      const prevName = field.getAttribute("name");
      const prevType = field.getAttribute("type");
      field.setAttribute("name", "");
      if (prevType === null) field.removeAttribute("type");
      else field.setAttribute("type", prevType);
      if (prevName === null) field.removeAttribute("name");
      else field.setAttribute("name", prevName);
    }
    observer.deliver();
    assert.equal(packets.filter(packet => packet.cancel).length, 0);
    // A real attribute mutation on the same field still revokes immediately.
    field.setAttribute("name", "retargeted");
    observer.deliver();
    assert.deepEqual(packets.at(-1), {type: "keyboard", id, cancel: true});
    packets.length = 0;
  }
});

test("observer cancels an edit when the field becomes protected", () => {
  const field = new Field();
  const id = open(field);
  const [observer] = observers;
  field.type = "password";
  Object.defineProperty(field, "value", {get: () => assert.fail("read protected value")});
  observer.callback([{type: "attributes", target: field, attributeName: "type"}]);
  assert.deepEqual(packets.at(-1), {type: "keyboard", id, cancel: true});
  assert.equal(observers.size, 0);
});

test("invalid UTF-16, length and multiline input are rejected in both directions", () => {
  for (const props of [{selectionStart: 2}, {selectionEnd: 5}, {value: "A\r\n中"}, {value: "a".repeat(4097)},
    {value: "a\ud800bc"}, {maxLength: 3}]) {
    assert.equal(requestWebKeyboard(Object.assign(new Field(), props)), false);
  }
  assert.equal(packets.length, 0);
  for (const [value, caret] of [["a😀", 2], ["abcd", 5], ["a\udc00", 1], ["a\nb", 1], ["12345", 5]]) {
    const id = open(Object.assign(new Field(), {maxLength: 4}));
    const results = [];
    finishWebKeyboard({id, value, caret}, text => results.push(text));
    assert.deepEqual(results, [null]);
  }
});

test("a failed bridge releases the field immediately and permits another request", () => {
  const field = new Field();
  const bridge = window.webkit.messageHandlers.aurora;
  const send = bridge.postMessage;
  bridge.postMessage = () => { throw Error("bridge closed"); };
  assert.equal(requestWebKeyboard(field), false);
  assert.equal(observers.size, 0);
  assert.equal(getEventListeners(field, "blur").length, 0);
  bridge.postMessage = send;
  open(field);
  bridge.postMessage = () => { throw Error("bridge closed"); };
  cancelWebKeyboard();
  assert.equal(observers.size, 0);
});

test("HTML5 url, email, number and tel inputs are admitted with null-selection and InvalidStateError safety", () => {
  for (const type of ["url", "tel"]) {
    const field = Object.assign(new Field(), {type, value: "https://example.test", selectionStart: 0, selectionEnd: 5});
    const id = open(field);
    assert.equal(packets.at(-1).inputType, "text");
    assert.equal(packets.at(-1).secret, false);
    const applied = [];
    finishWebKeyboard({id, value: "https://aurora.test", caret: 19}, v => { applied.push(v); field.value = v; });
    assert.deepEqual(applied, ["https://aurora.test"]);
  }
  for (const [type, initial, updated] of [
    ["email", "deck@example.test", "odin@example.test"],
    ["number", "42", "120"],
  ]) {
    const field = Object.assign(new Field(), {type, value: initial, selectionStart: null, selectionEnd: null});
    field.setSelectionRange = () => { throw new DOMException("InvalidStateError", "InvalidStateError"); };
    const id = open(field);
    assert.deepEqual(packets.at(-1), {
      type: "keyboard", id, secret: false, value: initial,
      selectionStart: 0, selectionEnd: initial.length, maxLength: -1, inputType: "text", domAckVersion: 1,
    });
    const applied = [];
    finishWebKeyboard({id, value: updated, caret: updated.length}, v => { applied.push(v); field.value = v; });
    assert.deepEqual(applied, [updated]);
  }
  // Protected-field guards still apply to new HTML5 types.
  const secretEmail = Object.assign(new Field(), {type: "email", selectionStart: null, selectionEnd: null});
  secretEmail.attrs.set("autocomplete", "email");
  Object.defineProperty(secretEmail, "value", {get: () => assert.fail("read protected email value")});
  const sid = open(secretEmail);
  assert.equal(packets.at(-1).secret, true);
  assert.equal(packets.at(-1).inputType, "password");
  assert.equal(packets.at(-1).value, "");
  cancelWebKeyboard();
  assert.ok(sid > 0);
});

test("Enter/Done dispatches keydown/keypress/keyup with key/code/keyCode/which and triggers search form requestSubmit", () => {
  const events = [];
  const form = new EventTarget();
  form.isConnected = true;
  let requested = 0;
  form.requestSubmit = () => {
    requested++;
    events.push({type: "requestSubmit", value: field.value});
    form.dispatchEvent(new Event("submit", {bubbles: true, cancelable: true}));
  };
  form.addEventListener("submit", e => {
    e.preventDefault();
    events.push({type: "submit", cancelable: e.cancelable, bubbles: e.bubbles, value: field.value});
  });

  const field = Object.assign(new Field(), {type: "search", value: "", selectionStart: 0, selectionEnd: 0, form});
  for (const name of ["keydown", "keypress", "search", "keyup"]) {
    field.addEventListener(name, e => {
      events.push({
        type: e.type,
        key: e.key,
        code: e.code,
        keyCode: e.keyCode,
        which: e.which,
        charCode: e.charCode,
        bubbles: e.bubbles,
        cancelable: e.cancelable,
        value: field.value,
      });
    });
  }

  // Simulate WebKit KeyboardEvent whose constructor drops legacy numeric keyCode/which.
  const prevKb = Object.getOwnPropertyDescriptor(globalThis, "KeyboardEvent");
  class WebKitLikeKeyboardEvent extends Event {
    constructor(type, init = {}) {
      super(type, init);
      this.key = init.key ?? "";
      this.code = init.code ?? "";
      this.keyCode = 0;
      this.which = 0;
      this.charCode = 0;
    }
  }
  Object.defineProperty(globalThis, "KeyboardEvent", {configurable: true, value: WebKitLikeKeyboardEvent});
  try {
    const id = open(field);
    finishWebKeyboard({id, value: "firefox", caret: 7}, value => {
      events.push({type: "change", value});
      field.value = value;
      field.dispatchEvent(new Event("input", {bubbles: true}));
      return confirmedWrite();
    });
  } finally {
    if (prevKb) Object.defineProperty(globalThis, "KeyboardEvent", prevKb);
    else delete globalThis.KeyboardEvent;
  }

  assert.equal(requested, 1);
  assert.deepEqual([field.selectionStart, field.selectionEnd], [7, 7]);
  assert.deepEqual(events.map(e => e.type), ["change", "keydown", "keypress", "search", "requestSubmit", "submit", "keyup"]);
  const [down, press, , , , up] = events.slice(1);
  assert.deepEqual(
    {key: down.key, code: down.code, keyCode: down.keyCode, which: down.which, charCode: down.charCode, bubbles: down.bubbles, cancelable: down.cancelable, value: down.value},
    {key: "Enter", code: "Enter", keyCode: 13, which: 13, charCode: 0, bubbles: true, cancelable: true, value: "firefox"},
  );
  assert.deepEqual(
    {key: press.key, code: press.code, keyCode: press.keyCode, which: press.which, charCode: press.charCode, value: press.value},
    {key: "Enter", code: "Enter", keyCode: 13, which: 13, charCode: 13, value: "firefox"},
  );
  assert.deepEqual(
    {key: up.key, code: up.code, keyCode: up.keyCode, which: up.which, charCode: up.charCode, value: up.value},
    {key: "Enter", code: "Enter", keyCode: 13, which: 13, charCode: 0, value: "firefox"},
  );
});

test("preventDefault on keydown or keypress suppresses duplicate form submit while preserving keyup", () => {
  for (const cancelOn of ["keydown", "keypress"]) {
    const log = [];
    const form = new EventTarget();
    form.isConnected = true;
    form.requestSubmit = () => log.push("requestSubmit");
    const field = Object.assign(new Field(), {type: "search", value: "", selectionStart: 0, selectionEnd: 0, form});
    for (const type of ["keydown", "keypress", "search", "keyup"]) {
      field.addEventListener(type, e => {
        log.push(type);
        if (type === cancelOn) e.preventDefault();
      });
    }
    const id = open(field);
    finishWebKeyboard({id, value: "retro", caret: 5}, value => { field.value = value; return confirmedWrite(); });
    assert.deepEqual(
      log,
      cancelOn === "keydown" ? ["keydown", "keyup"] : ["keydown", "keypress", "keyup"],
      cancelOn,
    );
  }
});

test("cancel, explicit submit=false, textarea, and multi-field forms without submit button avoid unintended form submit", () => {
  // 1. Cancel emits zero key/submit events.
  {
    const log = [];
    const form = new EventTarget();
    form.requestSubmit = () => log.push("requestSubmit");
    const field = Object.assign(new Field(), {type: "search", value: "", selectionStart: 0, selectionEnd: 0, form});
    for (const type of ["keydown", "keypress", "search", "keyup"]) field.addEventListener(type, () => log.push(type));
    const id = open(field);
    finishWebKeyboard({id, cancel: true}, () => {});
    assert.deepEqual(log, []);
  }

  // 2. Explicit submit: false updates text/caret without Enter or form submit.
  {
    const log = [];
    const form = new EventTarget();
    form.requestSubmit = () => log.push("requestSubmit");
    const field = Object.assign(new Field(), {type: "search", value: "", selectionStart: 0, selectionEnd: 0, form});
    for (const type of ["keydown", "keypress", "search", "keyup"]) field.addEventListener(type, () => log.push(type));
    const id = open(field);
    finishWebKeyboard({id, value: "draft", caret: 5, submit: false}, value => { field.value = value; return confirmedWrite(); });
    assert.equal(field.value, "draft");
    assert.deepEqual([field.selectionStart, field.selectionEnd], [5, 5]);
    assert.deepEqual(log, []);
  }

  // 3. Textarea inside a form never triggers form submit.
  {
    const log = [];
    const form = new EventTarget();
    form.requestSubmit = () => log.push("requestSubmit");
    const area = Object.assign(new HTMLTextAreaElement(), {type: "textarea", value: "", selectionStart: 0, selectionEnd: 0, form});
    for (const type of ["keydown", "keypress", "keyup"]) area.addEventListener(type, () => log.push(type));
    const id = open(area);
    finishWebKeyboard({id, value: "note", caret: 4}, value => { area.value = value; return confirmedWrite(); });
    assert.deepEqual(log, ["keydown", "keypress", "keyup"]);
  }

  // 4. Multi-field form without a submit button does not implicitly submit a normal text input,
  //    while a form with a submit button (or single text input) does.
  for (const [hasSubmitter, fieldCount, expectSubmit] of [
    [false, 2, false],
    [true, 2, true],
    [false, 1, true],
  ]) {
    let submitted = 0;
    const form = new EventTarget();
    form.isConnected = true;
    form.querySelector = () => (hasSubmitter ? {} : null);
    form.querySelectorAll = () => Array.from({length: fieldCount}, () => ({}));
    form.addEventListener("submit", () => submitted++);
    const field = Object.assign(new Field(), {type: "text", value: "", selectionStart: 0, selectionEnd: 0, form});
    const id = open(field);
    finishWebKeyboard({id, value: "hello", caret: 5}, value => { field.value = value; return confirmedWrite(); });
    assert.equal(submitted, expectSubmit ? 1 : 0, `submitter=${hasSubmitter},fields=${fieldCount}`);
  }
});

test("reopening the keyboard or detaching the input during keydown aborts follow-up keypress/submit/keyup", () => {
  for (const action of ["reopen", "detach"]) {
    const log = [];
    const form = new EventTarget();
    form.requestSubmit = () => log.push("requestSubmit");
    const field = Object.assign(new Field(), {type: "search", value: "", selectionStart: 0, selectionEnd: 0, form});
    const next = Object.assign(new Field(), {type: "text", value: "", selectionStart: 0, selectionEnd: 0});
    field.addEventListener("keydown", () => {
      log.push("keydown");
      if (action === "reopen") open(next);
      else field.isConnected = false;
    });
    for (const type of ["keypress", "search", "keyup"]) field.addEventListener(type, () => log.push(type));
    const id = open(field);
    finishWebKeyboard({id, value: "go", caret: 2}, value => { field.value = value; return confirmedWrite(); });
    assert.deepEqual(log, ["keydown"], action);
    cancelWebKeyboard();
  }
});

test("legacy_done_requires_confirmed_write", () => {
  for (const state of ["accepted", "denied", "normalized", "change-rejected", "old-route", "route", "scope", "focus", "readonly", "masked"]) {
    configure({context: {}});
    const form = Object.assign(new EventTarget(), {isConnected: true});
    const field = Object.assign(new Field(), {type: "search", value: "", selectionStart: 0, selectionEnd: 0, form});
    const root = {contains: node => node === field};
    document.querySelector = () => root;
    document.activeElement = field;
    const priorRouter = Object.getOwnPropertyDescriptor(globalThis, "Router");
    const router = {currentPath: "/old"};
    Object.defineProperty(globalThis, "Router", {configurable: true, value: router});
    const events = [];
    let forbiddenReads = 0;
    form.requestSubmit = () => events.push("submit");
    for (const type of ["keydown", "keypress", "search", "keyup", "change"]) {
      field.addEventListener(type, () => events.push(type));
    }
    field.addEventListener("change", () => {
      if (state === "change-rejected") field.value = "";
    });
    field.addEventListener("input", () => {
      events.push("input");
      if (state === "normalized") field.value = "normalized";
      if (state === "route") router.currentPath = "/new";
      if (state === "scope") document.querySelector = () => ({contains: () => true});
      if (state === "focus") document.activeElement = new Field();
      if (state === "readonly") field.readOnly = true;
      if (state === "masked") {
        field.type = "password";
        Object.defineProperty(field, "value", {get() { forbiddenReads++; throw new Error("private"); }});
      }
    });
    try {
      const id = open(field);
      const posted = packets.length;
      if (state === "denied") document.activeElement = new Field();
      if (state === "old-route") router.currentPath = "/new";
      finishWebKeyboard({id, value: "go", caret: 2}, focusChange);
      finishWebKeyboard({id, value: "go", caret: 2}, () => assert.fail("replayed Done"));
      assert.equal(forbiddenReads, 0);
      assert.deepEqual(events, state === "accepted"
        ? ["input", "change", "keydown", "keypress", "search", "submit", "keyup"]
        : ["denied", "old-route"].includes(state) ? []
          : ["normalized", "change-rejected"].includes(state) ? ["input", "change"] : ["input"], state);
      assert.equal(packets.length, posted, state); // No scalar receipt, including the masked case.
    } finally {
      if (priorRouter) Object.defineProperty(globalThis, "Router", priorRouter);
      else delete globalThis.Router;
    }
  }
});

test("legacy Done rechecks the owner after change and during Enter delivery", () => {
  for (const revokeOn of ["change", "keypress", "search"]) {
    const form = Object.assign(new EventTarget(), {isConnected: true});
    const field = Object.assign(new Field(), {type: "search", value: "", selectionStart: 0, selectionEnd: 0, form});
    const root = {contains: node => node === field};
    document.querySelector = () => root;
    document.activeElement = field;
    const events = [];
    form.requestSubmit = () => events.push("submit");
    for (const type of ["input", "change", "keydown", "keypress", "search", "keyup"]) {
      field.addEventListener(type, () => {
        events.push(type);
        if (type === revokeOn) document.querySelector = () => ({contains: () => true});
      });
    }
    finishWebKeyboard({id: open(field), value: "go", caret: 2}, focusChange);
    const expected = ["input", "change", "keydown", "keypress", "search"];
    assert.deepEqual(events, expected.slice(0, expected.indexOf(revokeOn) + 1));
  }
});

// W13 isolated mock: same production controlled setter and UTF-16 readback.
const compoundReply = (id, attempt, value = "A😀中!", caret = value.length) =>
  ({id, domAckAttempt: attempt, value, caret, submit: false});
const ackPacket = (id, attempt, accepted) =>
  ({type: "keyboard", id, domAckAttempt: attempt, domAccepted: accepted});
function applied(value, field, opts) {
  assert.equal(opts.domAck, true);
  assert.ok(opts.stillOwned());
  if (opts.verifyOnly) return {committed: true, domMatched: field.value === value, ownerMatched: true};
  const result = commitControlledValue(field, value, {caret: opts.caret, secret: false});
  return {...result, ownerMatched: opts.stillOwned()};
}
test("compound transaction reads exact UTF-16 value and caret, emits one ACK, never Enter or duplicate writes", () => {
  const field = new Field(), id = open(field);
  const log = [];
  field.form = {requestSubmit: () => assert.fail("implicit submit")};
  for (const event of ["input","change","keydown","keypress","keyup","search"]) {
    field.addEventListener(event, e => log.push(e.type));
  }
  finishWebKeyboard(compoundReply(id, 1), applied);
  assert.deepEqual(packets.at(-1), ackPacket(id, 1, true));
  assert.deepEqual([field.value, field.selectionStart, field.selectionEnd], ["A😀中!", 5, 5]);
  assert.deepEqual(log, ["input","change"]);
  finishWebKeyboard(compoundReply(id, 1), () => assert.fail("replayed ticket"));
  finishWebKeyboard({id, value:"x", caret:1}, () => assert.fail("scalar bypass"));
  finishWebKeyboard(compoundReply(id, 2), applied); // ACK loss: explicit higher ticket, verifyOnly
  assert.deepEqual(packets.at(-1), ackPacket(id, 2, true));
  assert.deepEqual(log, ["input","change"]);
  assert.equal(packets.filter(p => p.domAckAttempt === 1).length, 1);
});
test("controlled rejection, wrong caret, throw and explicit retry keep the same nonsecret owner", () => {
  const field = new Field(), id = open(field);
  finishWebKeyboard(compoundReply(id, 1), (value, node, opts) => {
    const original = node.value;
    node.addEventListener("input", () => { node.value = original; }, {once:true});
    return applied(value,node,opts);
  });
  assert.deepEqual(packets.at(-1), ackPacket(id, 1, false));
  finishWebKeyboard(compoundReply(id, 2), (value,node,opts) => {
    const result=applied(value,node,opts); node.selectionEnd=1; return result;
  });
  assert.deepEqual(packets.at(-1), ackPacket(id, 2, false));
  finishWebKeyboard(compoundReply(id, 3), () => {throw new Error("rejected")});
  assert.deepEqual(packets.at(-1), ackPacket(id, 3, false));
  finishWebKeyboard(compoundReply(id, 4), applied);
  assert.deepEqual(packets.at(-1), ackPacket(id, 4, true));
  assert.equal(packets.filter(p => p.cancel).length,0);
});
test("unsafe tickets and split surrogates fail closed; protected compound is never read or written", () => {
  const field=new Field(), id=open(field);
  const no=()=>assert.fail("invalid ticket wrote");
  finishWebKeyboard({...compoundReply(id,1),domAckAttempt:1.5},no);
  finishWebKeyboard(compoundReply(id,1,"A😀",2),no);
  assert.deepEqual(packets.at(-1),ackPacket(id,1,false));
  finishWebKeyboard({...compoundReply(id,2),submit:true},no);
  assert.deepEqual(packets.at(-1),ackPacket(id,2,false));
  finishWebKeyboard({...compoundReply(id,3),domAccepted:true},no);
  assert.deepEqual(packets.at(-1),ackPacket(id,3,false));
  const secret=Object.assign(new Field(),{type:"password"});
  Object.defineProperty(secret,"value",{get:()=>assert.fail("secret read")});
  const sid=open(secret);
  finishWebKeyboard(compoundReply(sid,4),no);
  assert.deepEqual(packets.at(-1),ackPacket(sid,4,false));
});
test("blur, reentrant editor and unexpected nested input cannot ACK or touch successor", () => {
  for (const kind of ["blur","reopen","nested","replace","owner"]) {
    const field=new Field(), id=open(field), next=new Field();
    finishWebKeyboard(compoundReply(id,1),(value,node,opts)=>{
      if (kind==="blur") field.dispatchEvent(new Event("blur"));
      if (kind==="reopen") open(next);
      if (kind==="nested") {
        field.dispatchEvent(new Event("input"));
        field.dispatchEvent(new Event("input"));
      }
      if (kind==="replace") { field.isConnected=false; }
      return {committed:true,domMatched:true,ownerMatched:kind!=="owner"};
    });
    assert.ok(packets.some(p=>p.id===id && p.domAckAttempt===1 && p.domAccepted===false));
    assert.ok(!packets.some(p=>p.id===id && p.domAccepted===true));
    if (kind==="reopen") {
      const nid=packets.findLast(p=>p.type==="keyboard" && p.domAckVersion===1).id;
      finishWebKeyboard(compoundReply(nid,2),applied);
      assert.deepEqual(packets.at(-1),ackPacket(nid,2,true));
    }
  }
});
test("lost bridge ACK retains exact observed baseline for explicit higher ticket without duplicate input", () => {
  const field=new Field(), id=open(field), bridge=window.webkit.messageHandlers.aurora;
  let inputs=0;
  field.addEventListener("input",()=>inputs++);
  const sender=bridge.postMessage;
  bridge.postMessage=()=>{throw new Error("ACK transport lost")};
  finishWebKeyboard(compoundReply(id,1),applied);
  bridge.postMessage=sender;
  finishWebKeyboard(compoundReply(id,1),()=>assert.fail("replay after transport loss"));
  finishWebKeyboard(compoundReply(id,2),applied);
  assert.equal(inputs,1);
  assert.deepEqual(packets.at(-1),ackPacket(id,2,true));
});

test("actual focus.change uses current scope, guarded flushSync, exact UTF16 readback and no Enter", () => {
  const field = new Field(), root={contains:n=>n===field}, log=[];
  document.querySelector=()=>root;
  document.activeElement=field;
  for (const kind of ["input","change","keydown","keypress","keyup","search"]) {
    field.addEventListener(kind,()=>log.push(kind));
  }
  const id=open(field);
  finishWebKeyboard(compoundReply(id,1),focusChange);
  assert.deepEqual(packets.at(-1),ackPacket(id,1,true));
  assert.deepEqual([field.value,field.selectionStart,field.selectionEnd],["A😀中!",5,5]);
  assert.deepEqual(log,["input","change"]);
  finishWebKeyboard(compoundReply(id,2),focusChange);
  assert.deepEqual(packets.at(-1),ackPacket(id,2,true));
  assert.deepEqual(log,["input","change"]);
});
test("actual focus.change aborts second event and post-read after scope replacement or secret reclassification", () => {
  for(const kind of ["scope","secret"]) {
    const field = new Field(), root={contains:n=>n===field};
    document.querySelector=()=>root;
    document.activeElement=field;
    let lateReads=0, changes=0;
    field.addEventListener("change",()=>changes++);
    field.addEventListener("input",()=>{
      if(kind==="scope") document.querySelector=()=>({contains:()=>false});
      else {
        field.type="password";
        Object.defineProperty(field,"value",{configurable:true,get(){lateReads++;throw Error("private")}});
      }
    });
    const id=open(field);
    finishWebKeyboard(compoundReply(id,1),focusChange);
    assert.ok(packets.some(p=>p.id===id&&p.domAckAttempt===1&&p.domAccepted===false));
    assert.ok(!packets.some(p=>p.id===id&&p.domAccepted===true));
    assert.equal(changes,0);
    assert.equal(lateReads,0);
  }
});
