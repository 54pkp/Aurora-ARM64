// Run with node --test keyboard.test.mjs. No browser, accounts or plugin code.
import assert from "node:assert/strict";
import {getEventListeners} from "node:events";
import {afterEach, beforeEach, test} from "node:test";
import {cancelWebKeyboard, finishWebKeyboard, requestWebKeyboard} from "./keyboard.js";
import {configure} from "./ui/runtime.js";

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

test("posts a UTF-16 selection and applies the matching Rust reply once", () => {
  const field = new Field();
  const id = open(field);
  assert.deepEqual(packets, [{type: "keyboard", id, value: "A😀中", secret: false,
    selectionStart: 1, selectionEnd: 3, maxLength: -1, inputType: "text"}]);
  const reply = {id, value: "A游戏中", caret: 3};
  const changes = [];
  const apply = value => { changes.push(value); field.value = value; field.dispatchEvent(new Event("input")); };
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
      selectionStart: 0, selectionEnd: 0, maxLength: -1, inputType: "password"});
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
        selectionStart: 1, selectionEnd: 3, maxLength: -1, inputType: type === "search" ? "search" : "text",
      });
    }
    finishWebKeyboard({id, value: "result", caret: 6}, text => { field.value = text; });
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
      ["extra name writes", field => { rewriteControlledInput(field, "search"); }],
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

test("the exemption never applies to an already named or protected input", () => {
  for (const props of [{name: "query"}, {placeholder: "Access token"}, {type: "url"}]) {
    const field = Object.assign(new Field(), props);
    const id = open(field);
    const [observer] = observers;
    field.type = field.type;
    observer.deliver();
    assert.deepEqual(packets.at(-1), {type: "keyboard", id, cancel: true});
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
      selectionStart: 0, selectionEnd: initial.length, maxLength: -1, inputType: "text",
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
