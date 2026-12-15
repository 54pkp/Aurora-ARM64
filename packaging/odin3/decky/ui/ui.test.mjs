// node --test ui/ui.test.mjs
// Exercise the bundled UI and React's real client renderer with synthetic content.
// The small DOM below supplies only the selectors, events and geometry used here.
// It does not try to reproduce browser layout or native WebKit input.
import {test} from "node:test";
import assert from "node:assert/strict";
import {fileURLToPath} from "node:url";
import {Script} from "node:vm";
import {buildSync} from "esbuild";

const decky = fileURLToPath(new URL("..", import.meta.url));
const bundle = buildSync({
  absWorkingDir: decky,
  stdin: {
    resolveDir: decky,
    contents: `
      export * from "./ui.jsx";
      export {createElement as h, useState} from "react";
      export {createRoot} from "react-dom/client";
      export {flushSync} from "react-dom";
    `,
  },
  bundle: true, write: false, platform: "browser", jsx: "automatic", target: "safari17",
  format: "iife", globalName: "fixture", define: {"process.env.NODE_ENV": '"production"'},
});
const script = new Script(bundle.outputFiles[0].text, {filename: "ui-fixture.js"});

class UIEvent {
  constructor(type, options) { Object.assign(this, options, {type}); }
  preventDefault() { this.defaultPrevented = true; }
  stopPropagation() { this.cancelBubble = true; }
}

class Element {
  constructor(name, doc) {
    this.ownerDocument = doc;
    this.tagName = this.nodeName = name.toUpperCase();
    this.nodeType = name === "#text" ? 3 : 1;
    this.namespaceURI = "http://www.w3.org/1999/xhtml";
    this.children = [];
    this.attrs = new Map();
    this.listeners = new Map();
    this.style = {};
  }
  get firstChild() { return this.children[0] ?? null; }
  get parentElement() { return this.parentNode; }
  get previousElementSibling() {
    const siblings = this.parentNode?.children ?? [];
    return siblings[siblings.indexOf(this) - 1] ?? null;
  }
  get isConnected() { return this.ownerDocument?.body.contains(this); }
  get textContent() { return this.nodeType === 3 ? this.nodeValue : this.children.map(n => n.textContent).join(""); }
  set textContent(text) {
    for (const child of [...this.children]) this.removeChild(child);
    if (text) this.appendChild(this.ownerDocument.createTextNode(text));
  }
  contains(child) { return !!child && (child === this || this.contains(child.parentNode)); }
  appendChild(child) { return this.insertBefore(child, null); }
  insertBefore(child, next) {
    child.parentNode?.removeChild(child);
    child.parentNode = this;
    this.children.splice(next ? this.children.indexOf(next) : this.children.length, 0, child);
    return child;
  }
  removeChild(child) {
    assert.equal(child.parentNode, this);
    this.children.splice(this.children.indexOf(child), 1);
    child.parentNode = null;
  }
  remove() { this.parentNode?.removeChild(this); }
  get tabIndex() { return Number(this.getAttribute("tabindex") ?? (this.tagName === "BUTTON" ? 0 : -1)); }
  set tabIndex(index) { this.setAttribute("tabindex", index); }
  setAttribute(key, value) { this.attrs.set(key, String(value)); }
  removeAttribute(key) { this.attrs.delete(key); }
  getAttribute(key) { return this.attrs.get(key) ?? null; }
  hasAttribute(key) { return this.attrs.has(key); }
  matches(selector) {
    return selector.split(",").some(part => {
      if (part === ":disabled") return this.hasAttribute("disabled");
      if (part === "[inert]") return this.inert;
      if (part.startsWith(".")) return this.getAttribute("class")?.split(" ").includes(part.slice(1));
      const match = /^\[([\w-]+)(?:="?([\w-]+)"?)?\]$/.exec(part);
      if (match) return match[2] ? this.getAttribute(match[1]) === match[2] : this.hasAttribute(match[1]);
      return this.tagName === part.toUpperCase();
    });
  }
  closest(selector) { return this.matches(selector) ? this : this.parentNode?.closest(selector); }
  querySelectorAll(selector) {
    return this.children.flatMap(n => n.matches(selector) ? [n, ...n.querySelectorAll(selector)] : n.querySelectorAll(selector));
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
  getClientRects() { return this.isConnected ? [this.getBoundingClientRect()] : []; }
  getBoundingClientRect() {
    const [left, top] = this.position ?? [0, 0];
    return {left, top, right: left + 100, bottom: top + 32};
  }
  scrollIntoView() { this.revealed = true; }
  addEventListener(name, fn, capture = false) {
    if (!this.listeners.has(name)) this.listeners.set(name, new Map());
    this.listeners.get(name).set(fn, capture === true || !!capture.capture);
  }
  removeEventListener(name, fn) { this.listeners.get(name)?.delete(fn); }
  dispatchEvent(event) {
    const path = [];
    for (let node = this; node; node = node.parentNode) path.push(node);
    event.target = this;
    for (const capture of [true, false]) {
      for (const node of capture ? [...path].reverse() : path) {
        if (event.cancelBubble) break;
        event.currentTarget = node;
        for (const [fn, phase] of node.listeners.get(event.type) ?? []) {
          if (capture === phase) fn.call(node, event);
        }
      }
    }
    return !event.defaultPrevented;
  }
  focus() {
    const previous = this.ownerDocument.activeElement;
    if (previous === this || this.closest(":disabled,[inert]")) return;
    previous.dispatchEvent(new UIEvent("focusout", {relatedTarget: this}));
    this.ownerDocument.activeElement = this;
    this.dispatchEvent(new UIEvent("focusin", {relatedTarget: previous}));
  }
  click() { this.dispatchEvent(new UIEvent("click", {button: 0})); }
}

function setup(t, context = {}) {
  const document = new Element("#document");
  document.nodeType = 9;
  document.createElement = name => new Element(name, document);
  document.createTextNode = value => Object.assign(document.createElement("#text"), {nodeValue: value});
  document.body = document.activeElement = document.createElement("body");
  document.appendChild(document.body);
  const host = document.body.appendChild(document.createElement("main"));
  const env = {
    console, queueMicrotask, setTimeout, clearTimeout, setImmediate, performance,
    CustomEvent: UIEvent, FocusEvent: UIEvent, HTMLIFrameElement: class {},
    getComputedStyle: () => ({visibility: "visible"}),
  };
  env.window = env;
  script.runInNewContext(env);
  env.document = document;
  document.defaultView = env;
  const {components, createRoot, flushSync, h, move, back, setView, focusFirst} = env.fixture;
  const root = createRoot(host);
  let dirty = 0;
  const router = {currentPath: "/pages/two", Navigate(path) { this.currentPath = path; }};
  const api = components({router, changed: () => dirty++, context: {language: "schinese", ...context}});
  const mount = content => {
    flushSync(() => root.render(h("div", {className: "plugin-content"}, content)));
    focusFirst();
  };
  t.after(() => { setView(false); root.unmount(); });
  return {
    ...env.fixture, api, router, mount, document, dirty: () => dirty,
    key: key => flushSync(() => move(key)), cancel: () => flushSync(() => back()),
    active: () => document.activeElement,
    buttons: () => document.querySelectorAll("button"),
    show: value => flushSync(() => setView(value)),
  };
}

test("public entry points and shared controls are available to a synthetic module", t => {
  const ui = setup(t);
  for (const name of ["components", "move", "back", "pointer", "focusFirst", "change", "setView"]) {
    assert.equal(typeof ui[name], "function", name);
  }
  for (const name of [
    "Button", "ButtonItem", "ConfirmModal", "DialogBody", "DialogButton", "DialogButtonPrimary",
    "DialogControlsSection", "DialogControlsSectionHeader", "DialogFooter", "DialogHeader",
    "Dropdown", "DropdownItem", "Field", "Focusable", "Marquee", "Menu", "MenuItem", "ModalRoot",
    "PanelSection", "PanelSectionRow", "ProgressBar", "ProgressBarWithInfo", "SidebarNavigation",
    "SliderField", "Spinner", "Tabs", "TextField", "ToggleField", "afterPatch", "definePlugin",
    "fakeRenderComponent", "findClassModule", "findModuleChild", "findModuleExport", "replacePatch",
    "showContextMenu", "showModal", "useQuickAccessVisible",
  ]) assert.equal(typeof ui.api[name], "function", name);
  const {api, h, mount, document} = ui;
  const entry = api.definePlugin(() => ({content: h(api.PanelSection, {title: "设置"}, h(api.ButtonItem, null, "预览"))}));
  mount(entry().content);
  assert.equal(document.body.textContent, "设置预览");
  assert.equal(document.querySelector("." + api.staticClasses.PanelSectionTitle).textContent, "设置");
  assert.ok(api.findClassModule(m => m.TabRowTabs && m.TabContentsScroll));
  assert.equal(api.findModuleExport(() => true), undefined);
  assert.ok(Array.isArray(api.classMap));
  assert.ok(api.classMap.includes(api.gamepadDialogClasses));
  assert.ok(api.classMap.includes(api.gamepadSliderClasses));
  assert.ok(Number.isInteger(api.NavEntryPositionPreferences.FIRST));
  assert.ok(Number.isInteger(api.QuickAccessTab.Decky));
  const directions = ["DIR_UP", "DIR_DOWN", "DIR_LEFT", "DIR_RIGHT", "BUMPER_LEFT", "BUMPER_RIGHT"];
  const codes = directions.map(name => api.GamepadButton[name]);
  assert.ok(codes.every(Number.isInteger));
  assert.equal(new Set(codes).size, directions.length);
});


test("sidebar follows the current route and falls back when a page disappears", async t => {
  const {api, h, router, mount, document, flushSync} = setup(t);
  const pages = ["one", "two"].map((key, i) => ({
    route: "/pages/" + key, title: ["常规", "高级"][i], content: ["第一页", "第二页"][i],
  }));
  const render = list => mount(h(api.SidebarNavigation, {title: "设置", showTitle: true, pages: list}));
  assert.equal(api.Navigation, router);
  assert.equal(api.Router, router);
  render(pages);
  assert.equal(document.querySelector("[role=tabpanel]").textContent, "第二页");
  api.Navigation.Navigate("/pages/one");
  render(pages);
  await new Promise(resolve => setImmediate(resolve));
  flushSync(() => {});
  assert.equal(document.querySelector("[role=tabpanel]").textContent, "第一页");
  render(pages.slice(1));
  assert.equal(document.querySelector("[role=tabpanel]").textContent, "第二页");
});

test("controlled tabs consume arrows and consecutive bumper presses, skipping disabled tabs", t => {
  const {api, h, mount, key, active, document, useState} = setup(t);
  const shown = [];
  function Pages() {
    const [id, select] = useState("one");
    return h(api.Tabs, {
      activeTab: id,
      onShowTab: value => { shown.push(value); select(value); },
      tabs: ["one", "two", "three", "four"].map(key => ({
        id: key, disabled: key === "two", title: key, content: h(api.DialogButton, null, key + " content"),
      })),
    });
  }
  mount(h(Pages));
  assert.equal(active().textContent, "one");
  key("rb");
  key("rb");
  key("lb");
  key("left");
  key("right");
  assert.deepEqual(shown, ["three", "four", "three", "one", "three"]);
  assert.equal(document.querySelector('[aria-selected="true"]').textContent, "three");
  key("down");
  assert.equal(active().textContent, "three content");
});

test("spatial focus skips disabled and hidden targets and never wraps vertically", t => {
  const {api, h, mount, buttons, key, active, dirty, document} = setup(t);
  const activated = [];
  mount(h(api.Focusable, null, ["甲", "乙", "丙", "丁", "戊"].map((label, index) =>
    h(api.DialogButton, {
      key: label, disabled: index === 1, hidden: index === 2,
      onClick: () => activated.push(label),
    }, label))));
  const items = buttons();
  items.forEach((node, i) => { node.position = [[0, 0], [0, 40], [0, 80], [0, 120], [140, 120]][i]; });
  const before = dirty();
  assert.equal(active(), items[0]);
  key("down");
  assert.equal(active(), items[3]);
  assert.equal(items[3].revealed, true);
  assert.ok(dirty() > before);
  key("right");
  key("down");
  key("accept");
  assert.deepEqual(activated, ["戊"]);
  key("left");
  key("up");
  assert.equal(active(), items[0]);
  assert.deepEqual(document.querySelectorAll("[data-decky-focus]"), [items[0]]);
});

test("a plugin can consume direction and cancel, and navRef restores the target", t => {
  const {api, h, mount, active, key, cancel} = setup(t);
  const navRef = {current: null};
  const seen = [];
  mount(h(api.PanelSection, null, h(api.DialogButton, null, "前一项"),
    h(api.Focusable, {
      navRef, onButtonDown: event => {
        if (event.detail.button === api.GamepadButton.DIR_UP) {
          seen.push("up");
          event.preventDefault();
        }
      },
      onCancelButton: () => seen.push("cancel"),
    }, h(api.DialogButton, null, "目标"))));
  assert.equal(navRef.current.TakeFocus(), true);
  assert.equal(navRef.current.BFocusWithin(), true);
  key("up");
  assert.equal(active().textContent, "目标");
  assert.equal(cancel(), true);
  assert.deepEqual(seen, ["up", "cancel"]);
});

test("dropdown selects by data, preserves option identity and restores focus after B", t => {
  const {api, h, mount, active, key, cancel, document} = setup(t);
  const options = [{data: 0, label: "扬声器"}, {data: 1, label: "耳机"}];
  const changed = [];
  mount(h(api.DropdownItem, {label: "设备", selectedOption: 0, rgOptions: options, onChange: v => changed.push(v)}));
  const opener = active();
  assert.match(opener.textContent, /扬声器/);
  const open = () => {
    key("accept");
    const entries = document.querySelectorAll("[role=menuitemradio]");
    assert.equal(entries.length, 2);
    entries[1].position = [0, 50];
    assert.equal(active(), entries[0]);
    assert.match(document.querySelector("[role=dialog]").textContent, /取消/);
    key("down");
    assert.equal(active(), entries[1]);
  };
  open();
  assert.equal(cancel(), true);
  assert.equal(active(), opener);
  assert.equal(changed.length, 0);
  open();
  key("accept");
  assert.equal(changed.length, 1);
  assert.equal(changed[0], options[1]);
  assert.equal(active(), opener);
  assert.equal(cancel(), false);
});

test("empty dropdown and confirmation use localized labels and host overrides", t => {
  const {api, h, mount, document, cancel, key} = setup(t, {messages: {Cancel: "返回上级"}});
  mount(h(api.Dropdown, {rgOptions: []}));
  assert.match(document.body.textContent, /请选择/);
  key("accept");
  assert.match(document.body.textContent, /暂无选项返回上级/);
  cancel();
  mount(h(api.ConfirmModal, {strTitle: "确认设置"}));
  assert.match(document.body.textContent, /确认设置确定返回上级/);
});

test("read-only mode prevents actions, edits and menus", t => {
  const {api, h, mount, document, key, buttons} = setup(t, {readOnly: true});
  let actions = 0;
  const activate = () => actions++;
  mount(h(api.PanelSection, null,
    h(api.ButtonItem, {onClick: activate}, "写入"),
    h(api.ToggleField, {label: "开关", checked: true, onChange: activate}),
    h(api.DropdownItem, {rgOptions: [{label: "默认", data: 0}], onChange: activate})));
  assert.equal(buttons().length, 3);
  assert.ok(buttons().every(node => node.hasAttribute("disabled")));
  key("down");
  key("accept");
  assert.equal(actions, 0);
  assert.equal(api.showContextMenu(h(api.Menu, null)), undefined);
  assert.equal(document.querySelector("[role=dialog]"), null);
});

test("visibility hook gates activation and repeated visibility notifications remain idle", async t => {
  const {api, h, mount, document, key, show, dirty} = setup(t);
  let actions = 0;
  function Panel() {
    return h(api.ButtonItem, {onClick: () => actions++}, api.useQuickAccessVisible() ? "可见" : "隐藏");
  }
  mount(h(Panel));
  assert.equal(document.body.textContent, "可见");
  show(false);
  key("accept");
  assert.equal(actions, 0);
  assert.equal(document.body.textContent, "隐藏");
  show(true);
  assert.equal(document.body.textContent, "可见");
  key("accept");
  assert.equal(actions, 1);
  await Promise.resolve();
  const before = dirty();
  show(true);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(dirty(), before);
});

test("offscreen focus moves once without native focusin or animation frames", t => {
  const {api, h, mount, buttons, key, document, dirty} = setup(t);
  const events = [];
  const offscreen = element => { if (element) element.focus = () => {}; };
  mount(h(api.PanelSection, null,
    h(api.ButtonItem, {ref: offscreen, onGamepadBlur: () => events.push("leave")}, "甲"),
    h(api.ButtonItem, {
      ref: offscreen, onGamepadFocus: () => events.push("enter"), onClick: () => events.push("activate"),
    }, "乙")));
  buttons()[1].position = [0, 50];
  const before = dirty();
  key("down");
  assert.equal(dirty(), before + 1);
  assert.equal(document.activeElement, document.body);
  assert.equal(document.querySelector("[data-decky-focus]").textContent, "乙");
  key("accept");
  assert.deepEqual(events, ["leave", "enter", "activate"]);
});

test("a delayed dropdown refresh cannot reopen a canceled menu", async t => {
  const {api, h, mount, key, active, document, cancel, useState, flushSync} = setup(t);
  let complete;
  function Picker() {
    const [options, setOptions] = useState([]);
    return h(api.Dropdown, {
      rgOptions: options,
      onMenuWillOpen: () => new Promise(resolve => {
        complete = () => { setOptions([{label: "新选项", data: 3}]); resolve(); };
      }),
    });
  }
  mount(h(Picker));
  const opener = active();
  key("accept");
  assert.match(document.body.textContent, /加载中/);
  assert.equal(cancel(), true);
  flushSync(complete);
  await Promise.resolve();
  assert.equal(document.querySelector("[role=dialog]"), null);
  assert.equal(active(), opener);
});

test("a destructive confirmation prefers cancel and never runs OK on B", async t => {
  const {api, h, mount, active, key, cancel, document} = setup(t);
  let confirmed = 0, closed = 0;
  const open = () => api.showModal(h(api.ConfirmModal, {
    strTitle: "删除项目", bDestructiveWarning: true, onOK: () => confirmed++,
  }), null, {fnOnClose: () => closed++});
  mount(h(api.DialogButton, {onClick: open}, "管理"));
  const opener = active();
  key("accept");
  assert.equal(active().textContent, "取消");
  assert.equal(cancel(), true);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(confirmed, 0);
  assert.equal(closed, 1);
  assert.equal(document.querySelector("[role=dialog]"), null);
  assert.equal(active(), opener);
});

test("changing locale selects translated shared captions with an English fallback", t => {
  for (const [language, caption] of [["es", "Seleccionar"], ["french", "Sélectionner"],
    ["ru", "Выбрать"], ["unknown", "Select"]]) {
    const {api, h, mount, active} = setup(t, {language});
    mount(h(api.Dropdown));
    assert.ok(active().textContent.startsWith(caption), language);
  }
});
