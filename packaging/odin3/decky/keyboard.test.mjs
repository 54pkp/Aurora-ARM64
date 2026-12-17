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
  constructor(callback) { this.callback = callback; }
  observe() { observers.add(this); }
  takeRecords() { return this.records.splice(0); }
  disconnect() { observers.delete(this); }
}
class Field extends EventTarget {
  ownerDocument = document;
  isConnected = true;
  attrs = new Map([["data-decky-focus", ""]]);
  type = "text";
  value = "A😀中";
  selectionStart = 1;
  selectionEnd = 3;
  maxLength = -1;
  getAttribute(key) { return this.attrs.get(key) ?? null; }
  hasAttribute(key) { return this.attrs.has(key); }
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
