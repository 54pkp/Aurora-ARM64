// node --test ui/ui.test.mjs
// Exercise the bundled UI and React's real client renderer with synthetic content.
// The small DOM below supplies only the selectors, events and geometry used here.
// It does not try to reproduce browser layout or native WebKit input.
import {readFileSync} from "node:fs";
import {test} from "node:test";
import assert from "node:assert/strict";
import {fileURLToPath} from "node:url";
import {Script} from "node:vm";
import {createRequire} from "node:module";
import {delimiter} from "node:path";
// Isolated worktrees may share an existing locked node_modules via NODE_PATH.
const esbuild = createRequire(import.meta.url)("esbuild");
const buildSync = options => esbuild.buildSync({...options, nodePaths: process.env.NODE_PATH?.split(delimiter).filter(Boolean)});

const decky = fileURLToPath(new URL("..", import.meta.url));
const bundle = buildSync({
  absWorkingDir: decky,
  stdin: {
    resolveDir: decky,
    contents: `
      export * from "./ui.jsx";
      export {setQaFocusReporter,reportQaFocus,scheduleFocus} from "./ui/focus.js";
      export {updateLocale,useText} from "./ui/runtime.js";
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
      const compound = /^(button|input)\[(role|type)=([a-z]+)\]$/.exec(part);
      if (compound) return this.tagName === compound[1].toUpperCase() &&
        (this.getAttribute(compound[2]) ?? this[compound[2]]) === compound[3];
      if (part === ":disabled") return this.hasAttribute("disabled");
      if (part === "[inert]") return this.inert || this.hasAttribute("inert");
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
    return {left, top, right: left + 100, bottom: top + 32, width: 100, height: 32};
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

// Model browser normalization separately from React's controlled value tracker.
class Input extends Element {
  get tabIndex() { return Number(this.getAttribute("tabindex") ?? 0); }
  get min() { return this.getAttribute("min") ?? ""; }
  get max() { return this.getAttribute("max") ?? ""; }
  get step() { return this.getAttribute("step") ?? ""; }
  get value() { return this.currentValue ?? ""; }
  get valueAsNumber() { return Number(this.value); }
  set value(next) {
    if (this.type === "range") {
      const min = Number(this.min || 0), max = Number(this.max || 100);
      const step = Number(this.step || 1);
      const snapped = step > 0 ? min + Math.round((Number(next) - min) / step) * step : Number(next);
      this.currentValue = String(Number(Math.max(min, Math.min(max, snapped)).toFixed(8)));
    } else {
      this.currentValue = String(next ?? "");
    }
  }
  stepUp(direction = 1) {
    if (this.step === "any") throw new Error("continuous sliders have no native step");
    Object.getOwnPropertyDescriptor(Input.prototype, "value").set.call(
      this, this.valueAsNumber + Number(this.step || 1) * direction);
  }
  stepDown() { this.stepUp(-1); }
}

function createDOM() {
  const document = new Element("#document");
  document.nodeType = 9;
  document.createElement = name => name === "input" ? new Input(name, document) : new Element(name, document);
  document.createElementNS = (ns, name) => Object.assign(document.createElement(name), {namespaceURI:ns});
  document.createTextNode = value => Object.assign(document.createElement("#text"), {nodeValue: value});
  document.body = document.activeElement = document.createElement("body");
  document.appendChild(document.body);
  const host = document.body.appendChild(document.createElement("main"));
  const env = {
    console, queueMicrotask, setTimeout, clearTimeout, setImmediate, performance,
    CustomEvent: UIEvent, FocusEvent: UIEvent, HTMLIFrameElement: class {},
    Event: UIEvent, PointerEvent: UIEvent, MouseEvent: UIEvent,
    HTMLInputElement: Input, HTMLTextAreaElement: class {},
    getComputedStyle: node => ({visibility: "visible", ...node.style}),
  };
  env.window = env;
  env.document = document;
  env.navigator = {userAgent: "UI fixture"};
  document.defaultView = env;
  document.oninput = null;
  return {env, document, host};
}

function setup(t, context = {}) {
  const {env, document, host} = createDOM();
  script.runInNewContext(env);
  const {components, createRoot, flushSync, h, move, back, setView, focusFirst} = env.fixture;
  const root = createRoot(host);
  let dirty = 0;
  const router = {currentPath: "/pages/two", Navigate(path) { this.currentPath = path; }};
  env.Router = router;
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
  assert.equal(api.findModuleExport(() => false), undefined);
  assert.equal(api.findModuleExport(exp => exp === api.ModalPosition), api.ModalPosition);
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

test("a delayed tab acknowledgement cannot steal focus from a different settings group", t => {
  const {api, h, mount, document, active, pointer, key} = setup(t);
  const requested = [];
  const render = id => mount(h(api.PanelSection, null,
    h(api.Tabs, {activeTab: id, onShowTab: next => requested.push(next),
      tabs: ["一", "二"].map(id => ({id, title: id, content: id + "的内容"}))}),
    h(api.DialogButton, {id: "outside"}, "其他设置")));
  render("一");
  key("rb");
  assert.deepEqual(requested, ["二"]);
  const outside = document.querySelector("[id=outside]");
  document.elementFromPoint = () => outside;
  pointer({kind: "tap", x: 8, y: 8});
  assert.ok(active() === outside);
  render("二");
  assert.equal(document.querySelector("[role=tabpanel]").textContent, "二的内容");
  assert.ok(active() === outside);
});

test("touching an inactive controlled tab does not arm the unconfirmed tab for A", t => {
  const {api, h, mount, document, active, pointer, key} = setup(t);
  const requests = [];
  const render = activeTab => mount(h(api.Tabs, {activeTab, onShowTab: id => requests.push(id),
    tabs: ["常规", "显示"].map(id => ({id, title: id, content: h(api.DialogButton, null, id + "选项")}))}));
  render("常规");
  document.elementFromPoint = () => document.querySelectorAll("[role=tab]")[1];
  pointer({kind: "tap", x: 150, y: 10});
  assert.equal(active().textContent, "常规");
  key("accept");
  assert.deepEqual(requests, ["显示"]);
  assert.equal(active().textContent, "常规选项");
  render("显示");
  assert.equal(active().textContent, "显示");
});

test("auto-focused tab content follows a loading placeholder without overriding manual focus", async t => {
  const {api, h, mount, active, useState, flushSync} = setup(t);
  let ready;
  function Content() {
    const [loaded, setLoaded] = useState(false);
    ready = () => setLoaded(true);
    return loaded ? h(api.DialogButton, null, "已加载") : h(api.Spinner);
  }
  mount(h(api.Tabs, {autoFocusContents: true, tabs: [{id: "a", title: "常规", content: h(Content)}]}));
  await Promise.resolve();
  flushSync(ready);
  await Promise.resolve();
  assert.equal(active().tagName, "BUTTON");
  assert.equal(active().textContent, "已加载");
});

test("a clipped slider is revealed before a direction can edit its value", t => {
  const {api, h, mount, active, key, document} = setup(t);
  const changes = [];
  mount(h(api.Focusable, {style: {overflowY: "auto"}},
    h(api.SliderField, {value: 5, onChange: value => changes.push(value)})));
  const box = document.querySelector(".dfl-focus");
  box.getBoundingClientRect = () => ({top: 200, bottom: 400, left: 0, right: 160});
  const slider = active();
  slider.position = [0, 50];
  slider.scrollIntoView = () => { slider.position = [0, 240]; };
  key("right");
  assert.deepEqual(changes, []);
  key("right");
  assert.deepEqual(changes, [6]);
});

test("rapid shoulder input tracks requested tabs without activating stale controlled content", t => {
  const {api, h, mount, key, document, cancel} = setup(t);
  const actions = [];
  mount(h(api.Tabs, {activeTab: "a", autoFocusContents: true, onShowTab: id => actions.push(id),
    tabs: ["a", "skip", "b", "c"].map(id => ({id, disabled: id === "skip", title: id,
      content: h(api.DialogButton, {onClick: () => actions.push("old action")}, id)}))}));
  key("rb");
  key("rb");
  key("lb");
  key("lb");
  key("accept");
  assert.equal(cancel(), false);
  assert.equal(document.querySelector("[role=tabpanel]").textContent, "a");
  assert.deepEqual(actions, ["b", "c", "b", "a"]);
});

test("uncontrolled insertion preserves the selection, and re-enabling restores automatic content focus", t => {
  const {api, h, mount, active} = setup(t);
  const render = ids => mount(h(api.Tabs, {autoFocusContents: true, tabs: ids.map(id => ({
    id, title: id, content: h(api.DialogButton, null, "内容" + id),
  }))}));
  render(["甲", "乙"]);
  render(["新", "甲", "乙"]);
  assert.equal(active().textContent, "内容甲");
  render([]);
  render(["甲"]);
  assert.equal(active().textContent, "内容甲");
});

test("vertical navigation reaches staggered settings rows in both directions", t => {
  const {api, h, mount, buttons, active, key} = setup(t);
  mount(h(api.PanelSection, null, [0, 1, 2, 3].map(i =>
    h(api.ButtonItem, {key: i, disabled: i === 2}, "设置" + i))));
  buttons().forEach((node, i) => { node.position = [i === 1 ? 0 : 360, i * 40]; });
  for (const [direction, index] of [["down", 1], ["down", 3], ["up", 1], ["up", 0]]) {
    key(direction);
    assert.equal(active().textContent, "设置" + index);
  }
});

test("a native field enabled after Down takes focus only while its panel is still focused", async t => {
  const {api, h, mount, active, document, pointer, key, useState, flushSync} = setup(t);
  let enable;
  function Page() {
    const [locked, setLocked] = useState(true);
    enable = () => setLocked(false);
    return h(api.PanelSection, null,
      h(api.Tabs, {tabs: [{id: 0, title: "设置", content: h("button", {disabled: locked}, "编辑")}]}),
      h(api.DialogButton, {id: "other"}, "其他"));
  }
  for (const leave of [false, true]) {
    mount(h(Page, {key: String(leave)}));
    await Promise.resolve();
    key("down");
    await Promise.resolve();
    if (leave) {
      document.elementFromPoint = () => document.querySelector("[id=other]");
      pointer({kind: "tap", x: 4, y: 4});
    }
    flushSync(enable);
    await Promise.resolve();
    assert.equal(active().tagName, "BUTTON");
    assert.equal(active().textContent, leave ? "其他" : "编辑");
  }
});

test("disabled tabs skip touch and shoulders, then restore controlled content without extra requests", t => {
  const {api, h, mount, document, active, pointer, key} = setup(t);
  const requests = [];
  const render = disabled => mount(h(api.Tabs, {activeTab: 0, autoFocusContents: true,
    onShowTab: id => requests.push(id), tabs: [0, 1].map(id => ({
      id, disabled: disabled.includes(id), title: String(id), content: h(api.DialogButton, null, "内容" + id),
    }))}));
  render([0]);
  document.elementFromPoint = () => document.querySelector("[role=tab]");
  pointer({kind: "tap", x: 5, y: 5});
  key("rb");
  key("lb");
  assert.equal(active().textContent, "内容1");
  render([0, 1]);
  assert.equal(document.querySelector("[role=tab]"), null);
  render([0]);
  assert.equal(active().textContent, "内容1");
  render([]);
  assert.equal(active().textContent, "内容0");
  assert.deepEqual(requests, []);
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

for (const [group, flag] of [
  ["PanelSection", "hidden"], ["PanelSectionRow", "aria-hidden"],
  ["PanelSectionRow", "aria-disabled"], ["Focusable", "inert"], ["Field", "display"],
]) {
  test(group + " returns focus after a child folds its group with " + flag, async t => {
    const {api, h, mount, key, buttons, active, useState, document} = setup(t);
    const actions = [];
    function Panel() {
      const [folded, fold] = useState(false);
      const props = flag === "display" ? {style: {display: folded ? "none" : "block"}} : {[flag]: folded};
      return h(api.PanelSection, null,
        h(api.DialogButton, {onClick: () => { actions.push("expand"); fold(false); }}, "展开"),
        h(api[group], props, h(api.DialogButton, {
          onClick: () => { actions.push("fold"); fold(true); },
        }, "收起")));
    }
    mount(h(Panel));
    await Promise.resolve();
    const [opener, item] = buttons();
    item.position = [0, 60];
    if (flag === "display") {
      const field = item.closest(".dfl-field");
      item.getClientRects = () => field.style.display === "none" ? [] : [item.getBoundingClientRect()];
    }
    key("down");
    assert.ok(active() === item);
    key("accept");
    await Promise.resolve();
    assert.ok(active() === opener);
    assert.equal(document.querySelectorAll("[data-decky-focus]").length, 1);
    key("accept");
    await Promise.resolve();
    assert.deepEqual(actions, ["fold", "expand"]);
    assert.ok(active() === opener);
  });
}

test("revealing a section with the only available action restores focus without a spare press", async t => {
  const {api, h, mount, active, useState, flushSync} = setup(t);
  let expand;
  function Panel() {
    const [hidden, hide] = useState(true);
    expand = () => hide(false);
    return h(api.PanelSection, {hidden}, h(api.DialogButton, null, "操作"));
  }
  mount(h(Panel));
  await Promise.resolve();
  flushSync(expand);
  await Promise.resolve();
  assert.equal(active().tagName, "BUTTON");
  assert.ok(active().revealed);
});

test("an inert section in a modal is skipped by gamepad and sequential keyboard focus", async t => {
  const {api, h, mount, active, key, cancel, document} = setup(t);
  const actions = [];
  mount(h(api.DialogButton, {onClick: () => api.showModal(h(api.ModalRoot, null,
    h(api.PanelSection, {inert: true},
      h(api.DialogButton, {onClick: () => actions.push("inactive")}, "折叠内容")),
    h(api.DialogButton, {onClick: () => actions.push("save")}, "保存"),
    h(api.DialogButton, null, "下一项")))}, "入口"));
  const opener = active();
  key("accept");
  assert.equal(active().textContent, "保存");
  // Model native Tab and Shift-Tab eligibility, without a browser layout engine.
  const stops = document.querySelectorAll("button").filter(button =>
    button.tabIndex >= 0 && !button.closest("[inert],[hidden],:disabled"));
  assert.deepEqual(stops.map(button => button.textContent), ["保存", "下一项"]);
  stops[stops.indexOf(active()) + 1].focus();
  stops[stops.indexOf(active()) - 1].focus();
  key("accept");
  assert.deepEqual(actions, ["save"]);
  assert.equal(cancel(), true);
  await new Promise(resolve => setImmediate(resolve));
  assert.ok(active() === opener);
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
  const menu = api.showContextMenu(h(api.Menu, null));
  assert.equal(menu.Close(), false);
  assert.doesNotThrow(() => menu.Update(h(api.Menu, null)));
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

test("offscreen no-ring DialogButtons publish horizontal focus before the next bridge call", t => {
  const {api, h, mount, move, buttons, useState, document} = setup(t);
  const events = [];
  const offscreen = node => { if (node) node.focus = () => {}; };
  function Tabs() {
    const [chosen, choose] = useState("first");
    return h(api.Focusable, {"flow-children": "horizontal", onButtonDown: event => {
      if (["lb", "rb"].includes(event.detail.key)) events.push(event.detail.button);
    }}, ["first", "second", "third"].map(id => h(api.DialogButton, {
      key: id, id, role: "tab", noFocusRing: true, ref: offscreen, focusClassName: "highlight",
      "aria-selected": chosen === id, onClick: () => { events.push("accept:" + id); choose(id); },
      onGamepadFocus: () => events.push("in:" + id), onGamepadBlur: () => events.push("out:" + id),
    }, id)));
  }
  mount(h(Tabs));
  const row = buttons();
  // Synthetic post-layout rectangles for margin-left:-4px and translateY(-1px).
  row.forEach((node, i) => { node.position = [96 * i, i === 1 ? 19 : 20]; });
  const assertFocus = id => {
    assert.equal(document.activeElement, document.body);
    assert.deepEqual(row.filter(n => n.hasAttribute("data-decky-focus")).map(n => n.textContent), [id]);
    assert.deepEqual(row.filter(n => n.matches(".highlight") && n.matches(".gpfocus")).map(n => n.textContent), [id]);
  };
  assertFocus("first");
  // Call move directly: an extra flushSync in the test would hide stale React state.
  move("right"); assertFocus("second");
  move("right"); assertFocus("third");
  move("right"); assertFocus("third");
  move("left"); assertFocus("second");
  move("accept");
  assert.equal(row[1].getAttribute("aria-selected"), "true");
  move("lb"); move("rb"); assertFocus("second");
  assert.deepEqual(events, ["in:first", "out:first", "in:second", "out:second", "in:third",
    "out:third", "in:second", "accept:second", api.GamepadButton.BUMPER_LEFT, api.GamepadButton.BUMPER_RIGHT]);
});

for (const nativeOut of [false, true]) {
  test("native-marked to offscreen transition supplies exactly the missing blur, nativeOut=" + nativeOut, t => {
    const {api, h, mount, buttons, move, active, flushSync} = setup(t);
    const events = [];
    const ref = node => {
      if (node) node.focus = () => {
        if (nativeOut) active().dispatchEvent(new UIEvent("focusout", {relatedTarget: node}));
      };
    };
    mount(h("div", {role: "tablist"},
      h(api.DialogButton, {noFocusRing: true, onGamepadBlur: () => events.push("lost")}, "native"),
      h(api.DialogButton, {noFocusRing: true, ref, onGamepadFocus: () => events.push("gained")}, "offscreen")));
    const [first, second] = buttons();
    flushSync(() => {}); // settle the initial, real focusin
    assert.equal(active(), first);
    second.position = [96, -1];
    first.addEventListener("aurora-blur", () => events.push("synthetic"));
    move("right");
    assert.ok(!first.matches(".gpfocus") && second.matches(".gpfocus"));
    assert.equal(events.filter(e => e === "synthetic").length, nativeOut ? 0 : 1);
    assert.deepEqual(events.filter(e => e !== "synthetic"), ["lost", "gained"]);
  });
}

test("focusFirst adopts a preselected offscreen element with synchronous React focus", t => {
  const {api, h, mount, buttons} = setup(t);
  let entered = 0;
  mount(h(api.DialogButton, {noFocusRing: true, ref: node => {
    if (node) node.ownerDocument.activeElement = node; // no native focusin
  }, onGamepadFocus: () => entered++}, "preselected"));
  assert.ok(buttons()[0].matches(".gpfocus"));
  assert.equal(entered, 1);
});

test("visually ordered fallback skips disabled, wrapped and opposite-direction flex siblings", t => {
  const {api, h, mount, move, buttons, active} = setup(t);
  mount(h("div", {style: {display: "flex", flexDirection: "row-reverse"}},
    ["right", "left", "middle", "disabled", "wrapped"].map(id =>
      h(api.DialogButton, {key: id, disabled: id === "disabled"}, id))));
  const row = buttons();
  [[84, 20], [0, 20], [42, 19], [62, 20], [65, 53]].forEach((pos, i) => { row[i].position = pos; });
  move("left"); assert.equal(active(), row[2]);
  move("left"); assert.equal(active(), row[1]);
  move("left"); assert.equal(active(), row[1]);
  move("right"); assert.equal(active(), row[2]);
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

function touchPanel(t, {readOnly = false, disabled = false, range = false} = {}) {
  const {api, h, mount, document, buttons, pointer, dirty, show} = setup(t, {readOnly});
  const events = [];
  mount(h(api.Focusable, null, h(api.DialogButton, {disabled, onClick: () => events.push("click")}, "操作")));
  const panel = document.querySelector(".plugin-content");
  const nested = document.querySelector(".dfl-focus");
  for (const node of [panel, nested]) {
    Object.assign(node, {clientHeight: 120, scrollHeight: 600});
    let top = 100;
    Object.defineProperty(node, "scrollTop", {
      get: () => top,
      set: value => { top = Math.min(node.scrollHeight - node.clientHeight, Math.max(0, value)); },
    });
    node.style.overflowY = "auto";
  }
  const hit = range ? nested.appendChild(new Input("input", document)) : buttons()[0];
  if (range) {
    Object.assign(hit, {type: "range", value: 50});
    hit.addEventListener("input", () => events.push(Number(hit.value)));
  }
  for (const type of ["pointerdown", "pointermove", "pointerup", "pointercancel"]) {
    hit.addEventListener(type, () => events.push(type));
  }
  document.elementFromPoint = () => hit;
  const send = (kind, x, y) => pointer({kind, x, y});
  return {panel, nested, hit, events, send, dirty, show};
}

test("up alone detects a 19px swipe on one button and cancels its click", t => {
  const {send, events, panel, nested, dirty} = touchPanel(t);
  const before = dirty();
  send("down", 25, 28);
  send("up", 25, 9);
  assert.deepEqual(events, ["pointerdown", "pointercancel"]);
  assert.equal(nested.scrollTop, 119);
  assert.equal(panel.scrollTop, 100);
  assert.equal(dirty(), before + 1);
});

test("swipe at the inner scroll boundary continues in its scrollable parent", t => {
  const {send, events, panel, nested} = touchPanel(t);
  nested.scrollTop = 0;
  send("down", 5, 4);
  send("up", 5, 24);
  assert.equal(nested.scrollTop, 0);
  assert.equal(panel.scrollTop, 80);
  assert.deepEqual(events, ["pointerdown", "pointercancel"]);
});

test("swipe uses finger deltas including release and never turns back into a tap", t => {
  const {send, events, nested} = touchPanel(t);
  send("down", 25, 30);
  send("move", 25, 26);
  assert.equal(nested.scrollTop, 100);
  send("move", 25, 18);
  assert.equal(nested.scrollTop, 112);
  send("move", 25, 10);
  assert.equal(nested.scrollTop, 120);
  send("up", 25, 29);
  assert.equal(nested.scrollTop, 101);
  assert.equal(events.filter(e => e === "pointercancel").length, 1);
  assert.ok(!events.includes("pointerup") && !events.includes("click"));
});

test("small jitter still taps but cancel and horizontal swipes cannot click", t => {
  const {send, events, nested} = touchPanel(t);
  send("down", 10, 10);
  send("up", 13, 12);
  assert.deepEqual(events, ["pointerdown", "pointerup", "click"]);
  events.length = 0;
  send("down", 20, 10);
  send("cancel", 20, 10);
  send("up", 20, 10);
  assert.deepEqual(events, ["pointerdown", "pointercancel"]);
  send("down", 25, 10);
  send("up", 44, 11);
  assert.ok(!events.includes("click"));
  assert.equal(nested.scrollTop, 100);
});

test("read-only and disabled targets still scroll without pointer callbacks or clicks", t => {
  for (const options of [{readOnly: true}, {disabled: true}]) {
    const {send, nested, events} = touchPanel(t, options);
    send("down", 20, 10);
    send("move", 19, 20);
    send("up", 19, 29);
    assert.equal(nested.scrollTop, 81);
    send("down", 25, 20);
    send("up", 25, 20);
    send("tap", 25, 20);
    assert.deepEqual(events, []);
  }
});

test("a vertical range swipe or canceled press never edits a slider", t => {
  const {send, nested, hit, events} = touchPanel(t, {range: true});
  send("down", 15, 26);
  send("move", 18, 23);
  send("move", 20, 13);
  send("up", 80, 6);
  assert.equal(hit.value, "50");
  assert.equal(nested.scrollTop, 120);
  send("down", 15, 10);
  send("cancel", 15, 10);
  assert.equal(hit.value, "50");
  assert.ok(!events.some(Number.isFinite));
});

test("range taps and horizontal drags include final x without scrolling or duplicate input", t => {
  const {send, nested, hit, events} = touchPanel(t, {range: true});
  send("down", 25, 10);
  send("up", 25, 10);
  send("down", 25, 10);
  send("move", 55, 11);
  send("up", 75, 27);
  send("down", 75, 10);
  send("up", 95, 10);
  send("down", 95, 10);
  send("move", 50, 10);
  send("up", 50, 10);
  assert.equal(hit.value, "50");
  assert.deepEqual(events.filter(Number.isFinite), [25, 55, 75, 95, 50]);
  assert.equal(nested.scrollTop, 100);
});


test("a consumed long press cannot also activate a click or OK action", t => {
  const {api, h, mount, document, pointer, active, cancel} = setup(t);
  for (const action of ["onClick", "onOKButton"]) {
    const events = [];
    let held = true;
    mount(h(api.DialogButton, {
      onPointerUp: event => {
        if (held) { events.push("hold"); event.preventDefault(); }
      },
      onPointerCancel: () => events.push("cancel"),
      [action]: () => events.push("tap"),
    }, "操作"));
    document.elementFromPoint = active;
    const touch = kind => pointer({kind, x: 10, y: 10});
    touch("move");
    touch("down");
    touch("up");
    touch("down");
    cancel();
    touch("up");
    held = false;
    touch("down");
    touch("up");
    assert.deepEqual(events, ["hold", "cancel", "tap"]);
  }
});

test("one A reveals and invokes a clipped action at either end of a scrolling form", t => {
  const {api, h, mount, active, key, document} = setup(t);
  const actions = [];
  mount(h(api.Focusable, {style: {overflowY: "auto"}},
    h(api.DialogButton, {onOKButton: () => actions.push("OK")}, "应用")));
  const list = document.querySelector(".dfl-focus");
  const button = active();
  Object.assign(list, {clientHeight: 180, scrollHeight: 600});
  let offset = 0;
  Object.defineProperty(list, "scrollTop", {
    get: () => offset, set: y => { offset = Math.min(420, Math.max(0, y)); },
  });
  list.getBoundingClientRect = () => ({top: 200, bottom: 380, left: 0, right: 100});
  let position = 10;
  button.getBoundingClientRect = () => ({
    top: 200 + position - offset, bottom: 230 + position - offset, left: 0, right: 100,
  });
  button.scrollIntoView = () => { list.scrollTop = position - 10; };
  for (const direction of ["down", "up"]) {
    position = direction === "down" ? 10 : 550;
    button.scrollIntoView();
    for (let i = 0; i < 4; i++) key(direction);
    assert.equal(offset, direction === "down" ? 420 : 0);
    key("accept");
    const {top, bottom} = button.getBoundingClientRect();
    assert.ok(top >= 200 && bottom <= 380);
    assert.deepEqual(actions.splice(0), ["OK"]);
  }
});

test("closing a modal restores a remounted opener after its nested menu and loading state", async t => {
  const {api, h, mount, active, buttons, key, cancel} = setup(t);
  const page = version => h(api.PanelSection, null,
    h(api.DialogButton, null, "首项"),
    h(api.DialogButton, {key: version, id: "edit", onClick: () => api.showModal(h(api.ModalRoot, null,
      h(api.Dropdown, {rgOptions: [{label: "默认", data: 0}]})))}, "编辑"));
  mount(page(1));
  buttons()[1].position = [0, 60];
  key("down");
  key("accept");
  const picker = active();
  key("accept");
  mount(h(api.Spinner));
  assert.equal(cancel(), true);
  await Promise.resolve();
  assert.ok(active() === picker);
  assert.equal(cancel(), true);
  await new Promise(resolve => setImmediate(resolve));
  mount(page(2));
  assert.equal(active().textContent, "编辑");
  assert.ok(active().revealed);
});

test("a pending confirmation blocks edits by touch, A and B until it settles", async t => {
  const {api, h, mount, document, pointer, key, active, cancel} = setup(t);
  const events = [];
  let finish;
  mount(h(api.DialogButton, {onClick: () => api.showModal(h(api.ConfirmModal, {
    onOK: () => { events.push("submit"); return new Promise(resolve => { finish = resolve; }); },
    onCancel: () => events.push("cancel"),
  }, h(api.ToggleField, {checked: false, onChange: () => events.push("toggle")})))}, "入口"));
  const opener = active();
  key("accept");
  const tap = selector => {
    document.elementFromPoint = () => document.querySelector(selector);
    pointer({kind: "tap", x: 5, y: 5});
  };
  tap(".dfl-primary");
  await Promise.resolve();
  key("accept");
  tap("[role=switch]");
  assert.equal(cancel(), true);
  finish(true);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(events, ["submit"]);
  assert.ok(active() === opener);
});

test("cancel without coordinates, replacement down and hiding release the pointer once", t => {
  const {send, events, show} = touchPanel(t);
  send("down", 40, 20);
  send("cancel");
  send("cancel");
  send("down", 40, 20);
  send("down", 40, 20);
  show(false);
  show(true);
  send("up", 40, 20);
  assert.deepEqual(events, [
    "pointerdown", "pointercancel", "pointerdown", "pointercancel", "pointerdown", "pointercancel",
  ]);
});

test("claimed vertical drag stays with the control and does not activate it", t => {
  const {hit, send, events, nested} = touchPanel(t);
  hit.style.touchAction = "none";
  send("down", 40, 29);
  send("move", 40, 16);
  send("up", 40, 4);
  assert.deepEqual(events, ["pointerdown", "pointermove", "pointerup"]);
  assert.equal(nested.scrollTop, 100);
});

test("read-only range never writes during an axis change, tap or horizontal drag", t => {
  const {send, hit, events, nested} = touchPanel(t, {readOnly: true, range: true});
  send("down", 10, 30);
  send("move", 10, 10);
  send("up", 80, 10);
  send("down", 10, 10);
  send("up", 60, 10);
  send("tap", 90, 10);
  assert.equal(hit.value, "50");
  assert.equal(nested.scrollTop, 120);
  assert.deepEqual(events, []);
});

test("controlled sliders snap once per drag step even if state acknowledgement is delayed", t => {
  const {api, h, mount, pointer, document} = setup(t);
  const values = [];
  mount(h(api.SliderField, {min: 0, max: 10, step: 1, value: 0, onChange: n => values.push(n)}));
  const range = document.querySelector("input");
  document.elementFromPoint = () => range;
  const send = (kind, x) => pointer({kind, x, y: 14});
  send("down", 0);
  send("move", 50);
  send("move", 51);
  send("up", 0);
  assert.deepEqual(values, [5, 0]);
});

test("step any, fractional steps and discrete slider values work with a controller", t => {
  const {api, h, mount, key, useState} = setup(t);
  const values = [];
  function Slider({initial, ...props}) {
    const [value, setValue] = useState(initial);
    return h(api.SliderField, {...props, value, onChange: next => { values.push(next); setValue(next); }});
  }
  mount(h(Slider, {key: "any", initial: 1, step: "any", max: 10}));
  key("right");
  mount(h(Slider, {key: "decimal", initial: 0.25, min: 0, max: 0.5, step: 0.25}));
  key("right");
  key("right");
  key("left");
  mount(h(Slider, {key: "list", initial: 10, validValues: [5, 10, 25]}));
  key("right");
  key("left");
  assert.deepEqual(values, [1.1, 0.5, 0.25, 25, 10]);
});

function picker(t) {
  const ui = setup(t);
  const {mount, api, h, document, pointer} = ui;
  const events = [];
  const render = (ids, props = {}) => mount(h(api.Dropdown, {
    selectedOption: "a", rgOptions: ids.map(data => ({data, label: data})),
    onMenuClosed: () => events.push("close"), onChange: option => events.push(option.data),
    ...props,
  }));
  const items = () => document.querySelectorAll("[role=menuitemradio]");
  const touch = (kind, node) => {
    document.elementFromPoint = () => node;
    pointer({kind, x: 10, y: 50});
  };
  return {...ui, events, render, items, touch};
}

test("dropdown refresh preserves the focused option across reorder and async completion", async t => {
  const {render, key, items, active, events} = picker(t);
  let ready;
  render(["a", "b", "c"], {onMenuWillOpen: () => new Promise(resolve => { ready = resolve; })});
  key("accept");
  items()[1].position = [0, 40];
  key("down");
  render(["a", "c", "b", "d"]);
  ready();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(active(), items()[2]);
  key("accept");
  assert.deepEqual(events, ["close", "b"]);
});

test("a pressed option cannot turn into another option before touch release", t => {
  const {render, key, items, touch, events} = picker(t);
  render(["a", "b", "c"]);
  key("accept");
  touch("down", items()[1]);
  render(["a", "c", "b"]);
  touch("up", items()[1]);
  assert.deepEqual(events, []);
});

test("a repeated tap or a reentrant close callback cannot commit twice", async t => {
  const {render, active, touch, items, events} = picker(t);
  render(["a", "b"], {
    onMenuWillOpen: () => events.push("open"),
    onMenuClosed: () => { events.push("close"); if (events.length === 2) items()[0].click(); },
  });
  const opener = active();
  touch("tap", opener);
  touch("tap", opener);
  await new Promise(resolve => setImmediate(resolve));
  const option = items()[1];
  touch("tap", option);
  touch("tap", option);
  assert.deepEqual(events, ["open", "close", "b"]);
});

test("cancel is not stolen by refreshed options and consumes pending selection", t => {
  const {render, key, document, active, events, back, move} = picker(t);
  render(["a", "b"]);
  key("accept");
  const cancel = document.querySelector(".dfl-cancel");
  cancel.focus();
  render(["a", "b", "c"]);
  assert.equal(active(), cancel);
  back();
  move("accept");
  assert.deepEqual(events, ["close"]);
});

test("a transient empty dropdown refresh cannot turn Cancel into a selection", t => {
  const {render, key, document, active, events, items} = picker(t);
  render([]);
  key("accept");
  render(["a", "b"]);
  assert.ok(active() === items()[0]);
  const cancel = document.querySelector(".dfl-cancel");
  cancel.position = [0, 80];
  key("down");
  assert.ok(active() === cancel);
  render([]);
  render(["a", "b"]);
  key("accept");
  assert.deepEqual(events, ["close"]);
  key("accept");
  assert.ok(active() === items()[0]);
});

for (const [attr, value] of [["aria-disabled", true], ["aria-disabled", "true"], ["hidden", true], ["aria-hidden", true]]) {
  test("a pending dropdown closes once when its opener becomes " + attr + " (" + typeof value + ")", async t => {
    const {api, h, mount, document, key, pointer, active, cancel} = setup(t);
    const log = [];
    let resolve;
    const render = props => mount(h(api.PanelSection, null,
      h(api.DropdownItem, {...props, label: "设备", rgOptions: [{label: "选项", data: 1}],
        onMenuWillOpen: () => new Promise(done => { resolve = done; }),
        onMenuClosed: () => log.push("close"), onChange: () => log.push("change")}),
      h(api.DialogButton, null, "返回")));
    render({});
    key("accept");
    const option = document.querySelector("[role=menuitemradio]");
    assert.ok(option);
    document.elementFromPoint = () => option;
    pointer({kind: "down", x: 5, y: 5});
    render({[attr]: value});
    pointer({kind: "up", x: 5, y: 5});
    resolve();
    await new Promise(done => setImmediate(done));
    assert.deepEqual(log, ["close"]);
    assert.equal(document.querySelector("[role=dialog]"), null);
    assert.equal(active().textContent, "返回");
    assert.equal(cancel(), false);
  });
}

test("dropdown focus follows the exact selected option when duplicate data is reordered", t => {
  const {render, key, active, touch} = picker(t);
  const a = {label: "启用", data: 1}, b = {label: "应用", data: 1};
  const changes = [];
  const show = rgOptions => render([], {rgOptions, selectedOption: b, onChange: item => changes.push(item)});
  show([a, b]);
  key("accept");
  const pressed = active();
  touch("down", pressed);
  show([b, a]);
  key("accept");
  touch("up", pressed);
  assert.equal(changes.length, 1);
  assert.ok(changes[0] === b);
});

test("a dropdown can reuse its last onChange object across refreshed options", t => {
  const {render, key, active} = picker(t);
  let selected;
  render([], {rgOptions: [{label: "原名称", data: 0}], onChange: item => { selected = item; }});
  key("accept");
  key("accept");
  const current = {label: "新名称", data: 0};
  render([], {rgOptions: [current], selectedOption: selected});
  assert.match(active().textContent, /新名称/);
  const wrapper = {label: "原对象", data: selected};
  render([], {rgOptions: [current, wrapper], selectedOption: selected});
  assert.match(active().textContent, /原对象/);
  render([], {rgOptions: [wrapper, selected], selectedOption: selected});
  assert.match(active().textContent, /原名称/);
});

test("a button becoming nonfocusable yields pad focus but remains touchable", async t => {
  const {api, h, mount, buttons, active, pointer, document, key, flushSync, useState} = setup(t);
  const actions = [];
  const navRef = {current: null};
  let retire;
  function Panel() {
    const [focusable, setFocusable] = useState(true);
    retire = () => setFocusable(false);
    return h(api.PanelSection, null,
      h(api.DialogButton, {navRef, focusable, onClick: () => actions.push("tap")}, "仅触摸"),
      h(api.DialogButton, {onClick: () => actions.push("pad")}, "下一项"));
  }
  mount(h(Panel));
  await Promise.resolve();
  const [first, second] = buttons();
  assert.ok(active() === first);
  flushSync(retire);
  await Promise.resolve();
  key("accept");
  assert.deepEqual(actions, ["pad"]);
  assert.ok(active() === second);
  assert.equal(navRef.current.TakeFocus(), false);
  document.elementFromPoint = () => first;
  pointer({kind: "tap", x: 5, y: 5});
  assert.deepEqual(actions, ["pad", "tap"]);
  assert.ok(active() === second);
});

test("passive focusable groups yield to children, and nested actions run once", t => {
  const {api, h, mount, active, key, document, pointer} = setup(t);
  const actions = [];
  const child = h(api.DialogButton, {onClick: () => actions.push("child")}, "执行");
  mount(h(api.Focusable, {tabIndex: 0}, child));
  assert.equal(active().tagName, "BUTTON");
  mount(h(api.Focusable, {onActivate: () => actions.push("outer"), onOKButton: () => actions.push("outer OK")}, child));
  key("accept");
  document.elementFromPoint = () => document.querySelector("button");
  pointer({kind: "tap", x: 2, y: 2});
  assert.deepEqual(actions, ["child", "child"]);
});

test("an unavailable text field never leaves a gamepad stop on its clear button", async t => {
  const {api, h, mount, active, key, useState, flushSync, document, pointer} = setup(t);
  let setFlags, saves = 0, edits = 0;
  function Form() {
    const [flags, update] = useState({});
    setFlags = update;
    return h(api.PanelSection, null,
      h(api.TextField, {...flags, value: "5", label: "名称", bShowClearAction: true, onChange: () => edits++}),
      h(api.DialogButton, {onClick: () => saves++}, "保存"));
  }
  mount(h(Form));
  await Promise.resolve();
  const field = document.querySelector("input"), clear = document.querySelector(".dfl-compact");
  for (const flags of [{"aria-disabled": true}, {hidden: true}, {inert: true}, {"aria-hidden": "true"}]) {
    field.focus();
    flushSync(() => setFlags(flags));
    await Promise.resolve();
    assert.equal(active().textContent, "保存");
    document.elementFromPoint = () => clear;
    pointer({kind: "tap", x: 4, y: 4});
    key("accept");
    flushSync(() => setFlags({}));
  }
  assert.equal(edits, 0);
  assert.equal(saves, 4);
});

test("clear_rechecks_focus_owner", t => {
  const {api, h, mount, router, document} = setup(t);
  let action, inputs = 0;
  mount(h(api.PanelSection, null,
    h(api.TextField, {defaultValue: "5", label: "Field", bShowClearAction: true,
      onFocus: () => action?.(), onChange: () => inputs++}),
    h(api.DialogButton, null, "Other")));
  const field = document.querySelector("input");
  const clear = document.querySelector(".dfl-compact");
  const other = document.querySelectorAll("button").at(-1);
  for (const revoke of ["readonly", "route", "focus"]) {
    other.focus();
    action = () => {
      if (revoke === "readonly") field.readOnly = true;
      if (revoke === "route") router.Navigate("/replacement");
      if (revoke === "focus") other.focus();
    };
    clear.click();
    assert.equal(field.value, "5", revoke);
    assert.equal(inputs, 0, revoke);
    field.readOnly = false;
  }
  action = null;
  other.focus();
  clear.click();
  assert.equal(field.value, "");
  assert.equal(inputs, 1);
});

test("long lists skip native disabled rows in both directions and activate each end once", t => {
  const {api, h, mount, document, buttons, active, key} = setup(t);
  const actions = [];
  const rows = Array.from({length: 21}, (_, i) => i);
  const locked = i => i % 5 === 2 || i % 5 === 3;
  mount(h(api.Focusable, {style: {overflowY: "auto"}},
    rows.map(i => h("button", {key: i, disabled: locked(i), onClick: () => actions.push(i)}, "设置" + i))));
  const list = document.querySelector(".dfl-focus");
  const items = buttons();
  const height = 112, limit = (rows.length - 1) * 40 + 32 - height;
  let offset = 0;
  Object.assign(list, {clientHeight: height, scrollHeight: height + limit});
  Object.defineProperty(list, "scrollTop", {
    get: () => offset, set: y => { offset = Math.min(limit, Math.max(0, y)); },
  });
  list.getBoundingClientRect = () => ({top: 0, bottom: height, left: 0, right: 100});
  items.forEach((item, i) => {
    const y = i * 40;
    item.getBoundingClientRect = () => ({top: y - offset, bottom: y + 32 - offset, left: 0, right: 100});
    item.scrollIntoView = () => { list.scrollTop = Math.max(y + 32 - height, Math.min(offset, y)); };
  });
  const enabled = rows.filter(i => !locked(i));
  assert.ok(active() === items[0]);
  for (const [direction, order, end] of [["down", enabled, limit], ["up", [...enabled].reverse(), 0]]) {
    for (const index of order.slice(1)) {
      key(direction);
      assert.ok(active() === items[index]);
      const {top, bottom} = active().getBoundingClientRect();
      assert.ok(top >= 0 && bottom <= height);
    }
    key(direction);
    assert.equal(offset, end);
    assert.ok(active() === items[order.at(-1)]);
    assert.deepEqual(actions, []);
    key("accept");
    assert.deepEqual(actions.splice(0), [order.at(-1)]);
  }
});

test("disabled controls cannot steal B, and becoming disabled on focus cancels touch", t => {
  const {api, h, mount, active, cancel, pointer, buttons, document} = setup(t);
  const events = [];
  mount(h(api.PanelSection, null,
    h(api.DialogButton, {onCancelButton: () => events.push("back")}, "开始"),
    h(api.DialogButton, {onClick: () => events.push("click")}, "操作")));
  active().setAttribute("aria-disabled", "true");
  assert.equal(cancel(), false);
  const target = buttons()[1];
  target.addEventListener("focusin", () => target.setAttribute("aria-disabled", "true"));
  document.elementFromPoint = () => target;
  pointer({kind: "tap", x: 1, y: 1});
  assert.deepEqual(events, []);
});

test("a nested menu restores a late modal opener unless the player moved focus", async t => {
  for (const moved of [false, true]) await t.test(moved ? "keep the new selection" : "restore the opener", async t => {
    const {api, h, mount, active, key, cancel, document, flushSync, useState} = setup(t);
    let setReady;
    function Form() {
      const [ready, update] = useState(true);
      setReady = update;
      return h(api.ModalRoot, null,
        h(api.DialogButton, null, "首项"),
        ready && h(api.DialogButton, {id: "edit", onClick: () =>
          api.showContextMenu(h(api.Menu, null, h(api.MenuItem, null, "选择")))}, "编辑"),
        h(api.DialogButton, null, "其他"));
    }
    mount(h(api.DialogButton, {onClick: () => api.showModal(h(Form))}, "打开"));
    key("accept");
    const modal = document.querySelector(".dfl-modal");
    const [first, edit, other] = modal.querySelectorAll("button");
    edit.position = [0, 60];
    other.position = [0, 120];
    key("down");
    assert.ok(active() === edit);
    key("accept");
    flushSync(() => setReady(false));
    assert.equal(edit.isConnected, false);
    assert.equal(active().textContent, "选择");
    assert.equal(cancel(), true);
    await new Promise(resolve => setImmediate(resolve));
    assert.ok(active() === first);
    if (moved) {
      key("down");
      assert.ok(active() === other);
    }
    flushSync(() => setReady(true));
    await new Promise(resolve => setImmediate(resolve));
    const replacement = modal.querySelector("[id=edit]");
    assert.ok(replacement && replacement !== edit);
    assert.equal(active().textContent, moved ? "其他" : "编辑");
    assert.ok(active() === (moved ? other : replacement));
    assert.ok(active().revealed);
    assert.equal(cancel(), true);
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(active().textContent, "打开");
  });
});

test("asynchronous modal content supersedes the empty fallback and B pops a single menu", async t => {
  const {api, h, mount, active, key, cancel, document, flushSync, useState} = setup(t);
  const events = [];
  let load;
  function Content() {
    const [loaded, setLoaded] = useState(false);
    load = () => setLoaded(true);
    return h(api.ModalRoot, {onOK: () => events.push("fallback")},
      loaded && h(api.DialogButton, {
        preferredFocus: true,
        onClick: () => api.showContextMenu(h(api.Menu, null, h(api.MenuItem, null, "选择"))),
      }, "更多"));
  }
  mount(h(api.DialogButton, {onClick: () => api.showModal(h(Content))}, "打开"));
  const opener = active();
  key("accept");
  flushSync(load);
  await Promise.resolve();
  assert.equal(active().textContent, "更多");
  key("accept");
  assert.equal(document.querySelectorAll("[role=dialog]").length, 2);
  assert.equal(cancel(), true);
  await Promise.resolve();
  assert.equal(active().textContent, "更多");
  assert.equal(cancel(), true);
  await Promise.resolve();
  assert.equal(active(), opener);
  assert.equal(cancel(), false);
  assert.deepEqual(events, []);
});

test("returning from a remounted route restores and reveals the quick-panel opener", t => {
  const {api, h, mount, active, key, buttons, router} = setup(t);
  const panel = disabled => h(api.PanelSection, {key: "quick"},
    h(api.ButtonItem, null, "第一项"), h(api.ButtonItem, {disabled}, "打开详细设置"));
  router.currentPath = null;
  mount(panel(false));
  buttons()[1].position = [0, 1200];
  key("down");
  assert.equal(active().textContent, "打开详细设置");
  for (const disabled of [false, true]) {
    router.currentPath = "/detail";
    mount(h(api.ButtonItem, {key: "detail"}, "子页"));
    router.currentPath = null;
    mount(panel(disabled));
    assert.equal(active().textContent, disabled ? "第一项" : "打开详细设置");
    assert.equal(active().revealed, true);
  }
});


test("a synchronous submenu keeps its parent for B and rejects input through the child", async t => {
  const {api, h, mount, active, key, cancel, document, pointer} = setup(t);
  const actions = [];
  const submenu = () => {
    actions.push("submenu");
    api.showContextMenu(h(api.Menu, null, h(api.MenuItem, {onSelected: () => actions.push("leaf")}, "子项")));
  };
  mount(h(api.DialogButton, {onClick: () => api.showContextMenu(h(api.Menu, null,
    h(api.MenuItem, {onSelected: submenu}, "更多")))}, "菜单"));
  const opener = active();
  key("accept");
  const parent = active();
  document.elementFromPoint = () => parent;
  pointer({kind: "tap", x: 3, y: 4});
  pointer({kind: "tap", x: 3, y: 4});
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(active().textContent, "子项");
  assert.equal(cancel(), true);
  await Promise.resolve();
  assert.equal(active().textContent, "更多");
  assert.equal(cancel(), true);
  await Promise.resolve();
  assert.ok(active() === opener);
  assert.equal(cancel(), false);
  assert.deepEqual(actions, ["submenu"]);

  key("accept");
  key("accept");
  const leaf = active();
  document.elementFromPoint = () => leaf;
  pointer({kind: "tap", x: 3, y: 4});
  key("accept");
  await Promise.resolve();
  assert.deepEqual(actions, ["submenu", "submenu", "leaf"]);
  assert.equal(active().textContent, "更多");
  assert.equal(cancel(), true);
  await Promise.resolve();
  assert.ok(active() === opener);
});

test("touch honors React disabling a control on focus and maps a bare OK action once", t => {
  const {api, h, mount, document, pointer, useState} = setup(t);
  const events = [];
  function Panel() {
    const [disabled, disable] = useState(false);
    return h(api.PanelSection, null,
      h(api.Focusable, {onOKButton: () => events.push("ok")}, "切换"),
      h(api.DialogButton, {disabled, onFocus: () => disable(true), onClick: () => events.push("blocked")}, "操作"));
  }
  mount(h(Panel));
  for (const selector of ["button", "[data-decky-ok]"]) {
    document.elementFromPoint = () => document.querySelector(selector);
    for (const kind of ["down", "up"]) pointer({kind, x: 4, y: 4});
  }
  assert.deepEqual(events, ["ok"]);
});

test("revealing the panel after hiding a menu scrolls its opener into view again", async t => {
  const {api, h, mount, key, active, buttons, show, document} = setup(t);
  mount(h(api.PanelSection, null,
    h(api.DialogButton, null, "常规"), h(api.Dropdown, {rgOptions: [{label: "开", data: true}]})));
  const opener = buttons()[1];
  opener.position = [0, 1200];
  key("down");
  key("accept");
  show(false);
  opener.revealed = false;
  show(true);
  await Promise.resolve();
  assert.equal(document.querySelectorAll("[role=dialog]").length, 0);
  assert.ok(active() === opener);
  assert.ok(opener.revealed);
});

test("panel restoration waits for async controls and follows an opener ID across insertions", async t => {
  const {api, h, mount, active, key, buttons, router, useState, flushSync} = setup(t);
  let finish;
  function Panel({loading}) {
    const [ready, setReady] = useState(!loading);
    finish = () => setReady(true);
    if (!ready) return h(api.Spinner);
    return h(api.PanelSection, null,
      loading && h(api.ButtonItem, {id: "new"}, "新增项"),
      h(api.ButtonItem, {id: "main"}, "常规"),
      h(api.ButtonItem, {id: "detail"}, "详细设置"));
  }
  router.currentPath = null;
  mount(h(Panel));
  buttons()[1].position = [0, 1200];
  key("down");
  router.currentPath = "/detail";
  mount(h(api.ButtonItem, null, "子页"));
  router.currentPath = null;
  mount(h(Panel, {loading: true}));
  await Promise.resolve();
  flushSync(finish);
  await Promise.resolve();
  assert.equal(active().textContent, "详细设置");
  assert.ok(active().revealed);
});

function modalForm(t) {
  const ui = setup(t);
  const {api, h, mount, key, document, pointer} = ui;
  const events = [];
  const event = name => () => events.push(name);
  const listeners = {
    onPointerDown: event("down"), onPointerCancel: event("cancel"), onPointerUp: event("up"),
  };
  const open = () => api.showModal(h(api.ModalRoot, {onCancel: event("back"), onOK: event("submit")},
    h(api.DialogHeader, null, "编辑设置"),
    h(api.DialogBody, null,
      h(api.DropdownItem, {...listeners, label: "选择", rgOptions: [{label: "默认", data: 0}],
        onMenuWillOpen: event("open"), onMenuClosed: event("close")}),
      h(api.TextField, {...listeners, label: "名称", onClick: event("edit")}),
      h(api.DialogButton, {...listeners, onClick: event("apply")}, "应用"))));
  mount(h(api.DialogButton, {onClick: open}, "设置"));
  key("accept");
  const modal = document.querySelector(".dfl-modal");
  const [picker, input, apply] = modal.querySelectorAll("button,input");
  [picker, input, apply].forEach((node, i) => { node.position = [0, i * 60]; });
  const touch = (kind, node) => {
    document.elementFromPoint = () => node;
    pointer({kind, x: 20, y: 12});
  };
  return {...ui, events, touch, modal, picker, input, apply};
}

test("B cancels a pending form touch before invoking a modal's own back handler", t => {
  const {picker, input, apply, events, touch, active, cancel, key} = modalForm(t);
  key("down");
  assert.ok(active() === input);
  for (const target of [apply, input, picker]) {
    touch("down", target);
    assert.equal(cancel(), true);
    touch("up", target);
    touch("cancel", target);
    assert.deepEqual(events.splice(0), ["down", "cancel", "back"]);
    assert.ok(active() === input);
  }
  key("down");
  key("accept");
  assert.deepEqual(events, ["apply"]);
});

test("a held touch cannot activate a form button twice when A takes over", t => {
  const {apply, events, touch, key} = modalForm(t);
  key("down");
  key("down");
  touch("down", apply);
  key("accept");
  touch("up", apply);
  assert.deepEqual(events, ["down", "cancel", "apply"]);
});

test("touching a passive modal title does not divert A from the selected field to submit", t => {
  const {picker, modal, events, touch, key, active, cancel} = modalForm(t);
  touch("tap", modal.querySelector(".dfl-header"));
  key("accept");
  assert.deepEqual(events, ["open"]);
  assert.equal(cancel(), true);
  assert.ok(active() === picker);
  assert.deepEqual(events, ["open", "close"]);
});

test("passive nested field labels never activate a parent action, and Up returns to that action", t => {
  const {api, h, mount, active, key, pointer, document, cancel} = setup(t);
  const events = [];
  for (const handler of ["onClick", "onOKButton"]) {
    mount(h(api.Field, {key: handler, label: "编辑", [handler]: () => events.push("edit")},
      h(api.DropdownItem, {label: "选项", description: "切换选项", rgOptions: [{data: 1, label: "一"}]}),
      h(api.TextField, {label: "名称", description: "自定义名称"})));
    const [row, picker, text] = document.querySelectorAll(".dfl-field");
    for (const field of [picker, text]) {
      for (const label of field.querySelectorAll(".dfl-label,.dfl-description")) {
        document.elementFromPoint = () => label;
        pointer({kind: "tap", x: 12, y: 5});
      }
    }
    assert.deepEqual(events, []);
    assert.ok(active() === row);
    key("down");
    key("accept");
    assert.equal(cancel(), true);
    assert.ok(active() === picker.querySelector("button"));
    key("up");
    assert.ok(active() === row);
    key("accept");
    assert.deepEqual(events.splice(0), ["edit"]);
  }
});

// Use the real host, including the router wrappers installed by services.js.
// Lower import(url) to a require call so only the synthetic entry below can load.
const hostScript = new Script(buildSync({
  absWorkingDir: decky, entryPoints: ["host.jsx"], bundle: true, write: false,
  platform: "browser", jsx: "automatic", loader: {".css": "text"}, target: "safari17",
  supported: {"dynamic-import": false}, define: {"process.env.NODE_ENV": '"production"'},
}).outputFiles[0].text, {filename: "host-fixture.js"});

const settle = () => new Promise(resolve => setImmediate(resolve));

async function routePanel(t, factory, {failed = false, beforeBoot, qaFocusExport} = {}) {
  const {env, document, host} = createDOM();
  const packets = [];
  let notify;
  document.head = document.createElement("head");
  document.getElementById = id => id === "root" ? host : null;
  Object.assign(env, {
    AbortController, EventTarget, addEventListener() {},
    Blob: class {}, URL: {createObjectURL: () => "fixture:entry", revokeObjectURL() {}},
    require(id) {
      assert.equal(id, "fixture:entry");
      return () => factory(env.React.createElement, env.DFL, env.Router, env.DeckyPluginLoader.routerHook, env.AuroraDecky);
    },
    MutationObserver: class {
      constructor(callback) { this.callback = callback; }
      observe(node, options) { if (options.characterData) notify = this.callback; }
      disconnect() {}
      takeRecords() { return []; }
    },
    webkit: {messageHandlers: {aurora: {postMessage: value => packets.push(JSON.parse(value))}}},
  });
  hostScript.runInNewContext(env);
  const bridge = env.AuroraDecky;
  t.after(() => bridge.dispose());
  beforeBoot?.(bridge);
  await bridge.boot({name: "fixture", source: "", language: "schinese", ...(qaFocusExport === true ? {qaFocusExport:true} : {})});
  await settle();
  const sent = type => packets.filter(packet => packet.type === type);
  if (!failed) {
    assert.deepEqual(sent("error"), []);
    assert.equal(sent("mounted").length, 1);
  }
  return {
    bridge, document, sent, router: env.Router, routes: env.DeckyPluginLoader.routerHook,
    connect: () => env.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit.connect(2, "fixture"),
    active: () => document.querySelector("[data-decky-focus]"),
    exits: () => packets.map(p => p.type).filter(type => type === "close" || type === "back"),
    tap(node) { document.elementFromPoint = () => node; bridge.pointer({kind: "tap", x: 5, y: 5}); },
    inserted: node => notify([{type: "childList", target: node.parentElement, addedNodes: [node]}]),
  };
}

test("shared dropdown captions follow Steam names and regional language codes", t => {
  for (const [language, select, empty, dismiss] of [
    [undefined, "Select", "No options", "Cancel"],
    ["schinese", "请选择", "暂无选项", "取消"],
    ["zh_CN", "请选择", "暂无选项", "取消"],
    ["zh-Hans-CN", "请选择", "暂无选项", "取消"],
    ["es_MX", "Seleccionar", "Sin opciones", "Cancelar"],
    ["fr_CA", "Sélectionner", "Aucune option", "Annuler"],
    ["ru-RU", "Выбрать", "Нет вариантов", "Отмена"],
  ]) {
    const {api, h, mount, document, key, active, cancel} = setup(t, {language});
    mount(h(api.Dropdown, {rgOptions: []}));
    const opener = active();
    assert.ok(opener.textContent.startsWith(select), String(language));
    key("accept");
    assert.equal(document.querySelector(".dfl-message").textContent, empty, String(language));
    assert.equal(document.querySelector(".dfl-cancel").textContent, dismiss, String(language));
    assert.equal(cancel(), true);
    assert.ok(active() === opener);
  }
});

test("invalid message overrides fall back without suppressing valid translations", t => {
  for (const value of ["", "  ", false, 42, {}, [], null]) {
    const {api, h, mount, document, key} = setup(t, {messages: {Select: value, Cancel: "返回上级"}});
    mount(h(api.Dropdown, {renderButtonValue: caption => String(caption)}));
    assert.ok(document.querySelector(".dfl-dropdown").textContent.startsWith("请选择"));
    key("accept");
    assert.equal(document.querySelector(".dfl-cancel").textContent, "返回上级");
  }
});

test("shared translations leave plugin placeholders, cancel text and gamepad hints intact", t => {
  const {api, h, mount, document} = setup(t, {messages: {Cancel: "返回上级", Select: "选择一项"}});
  mount(h(api.PanelSection, null,
    h(api.TextField, {placeholder: "Select"}),
    h(api.Dropdown, {strDefaultLabel: "Select"}),
    h(api.Field, {label: "Device", onOKActionDescription: "Select", onCancelActionDescription: "Cancel",
      onSecondaryActionDescription: "Clear", onOptionsActionDescription: "Options"}),
    h(api.ConfirmModal, {strCancelButtonText: "Cancel"})));
  assert.equal(document.querySelector("input").getAttribute("placeholder"), "Select");
  assert.ok(document.querySelector(".dfl-dropdown").textContent.startsWith("Select"));
  assert.equal(document.querySelector(".dfl-hints").textContent.replace(/\s/g, ""), "ASelectBCancelXClearYOptions");
  assert.equal(document.querySelector(".dfl-footer").textContent, "确定Cancel");
});

test("host locale: open menu and modal follow language updates without losing the selection", async t => {
  const events = [];
  const {bridge, document, active, sent, exits} = await routePanel(t, (h, ui) => ({
    content: h(ui.DialogButton, {onClick: () => ui.showModal(h(ui.ConfirmModal, {
      strTitle: "Plugin title", onOK: () => events.push("ok"),
    }, h(ui.Dropdown, {
      rgOptions: [{label: "Alpha", data: 1}, {label: "Beta", data: 2}],
      onMenuClosed: () => events.push("closed"), onChange: item => events.push(item.data),
    })))}, "Open"),
  }));
  const {LocalizationManager: locale, SteamClient} = document.defaultView;
  const opener = active();
  bridge.key("accept");
  await settle();
  const picker = active();
  bridge.key("accept");
  await settle();
  const [first, second] = document.querySelectorAll("[role=menuitemradio]");
  assert.ok(active() === first);
  second.position = [0, 60];
  bridge.key("down");
  assert.ok(active() === second);
  async function check(language, tag, select, ok, cancel) {
    assert.equal(locale.GetLanguage(), language);
    assert.equal(locale.m_strLanguage, language);
    assert.equal(locale.m_rgLocalesToUse[0], tag);
    assert.equal(await SteamClient.Settings.GetCurrentLanguage(), language);
    assert.equal(document.querySelectorAll("[role=dialog]").length, 2);
    assert.equal(document.querySelector(".dfl-header").textContent, "Plugin title");
    assert.equal(document.querySelector(".dfl-footer").textContent, ok + cancel);
    assert.equal(document.querySelector(".dfl-cancel").textContent, cancel);
    assert.equal(picker.firstChild.textContent, select);
    assert.equal(picker.getAttribute("aria-expanded"), "true");
    assert.ok(active() === second && second.isConnected);
    assert.equal(active().textContent, "Beta");
    assert.deepEqual(events, []);
  }
  await check("schinese", "zh-CN", "请选择", "确定", "取消");
  bridge.update({language: "french"});
  await settle();
  await check("french", "fr", "Sélectionner", "Valider", "Annuler");
  bridge.update({language: "schinese"});
  await settle();
  await check("schinese", "zh-CN", "请选择", "确定", "取消");
  bridge.key("accept");
  await settle();
  assert.deepEqual(events, ["closed", 2]);
  assert.ok(active() === picker);
  bridge.key("back");
  await settle();
  assert.ok(active() === opener);
  assert.equal(sent("mounted").length, 1);
  assert.deepEqual(sent("error"), []);
  assert.deepEqual(exits(), []);
});

test("a failed dropdown differs from an empty result and never prints a rejection", async t => {
  const {api, h, mount, document, key, cancel} = setup(t, {language: "ru"});
  let attempts = 0;
  mount(h(api.Dropdown, {onMenuWillOpen: async () => {
    if (++attempts === 1) throw new Error("internal path");
  }}));
  key("accept");
  await settle();
  assert.equal(document.querySelector(".dfl-message").textContent, "Не удалось загрузить варианты");
  assert.doesNotMatch(document.body.textContent, /internal path/);
  assert.ok(cancel());
  key("accept");
  await settle();
  assert.equal(document.querySelector(".dfl-message").textContent, "Нет вариантов");
});

test("host locale: clearing and replacing translations never remounts a field", async t => {
  const {document, bridge} = await routePanel(t, (h, ui) => ({
    content: h(ui.PanelSection, null, h(ui.Spinner), h(ui.TextField, {
      defaultValue: "5", bShowClearAction: true, placeholder: "Plugin hint",
    })),
  }));
  const input = document.querySelector("input");
  for (const [patch, clear, loading] of [
    [{messages: {Clear: "移除"}}, "移除", "加载中"],
    [{language: "spanish"}, "Borrar", "Cargando"],
    [{language: "russian"}, "Очистить", "Загрузка"],
    [{language: null}, "Clear", "Loading"],
  ]) {
    bridge.update(patch);
    await settle();
    assert.ok(input === document.querySelector("input"));
    assert.equal(input.getAttribute("placeholder"), "Plugin hint");
    assert.equal(document.querySelector(".dfl-compact").getAttribute("aria-label"), clear);
    assert.equal(document.querySelector("[role=status]").getAttribute("aria-label"), loading);
  }
});

test("host routes: B dismisses the popup, retraces visits, then leaves the panel once", async t => {
  const {router, bridge, active, exits} = await routePanel(t, (h, ui, nav, routes) => {
    routes.addRoute("/settings", () => h(ui.DialogButton, null, "设置"));
    routes.addRoute("/list", () => h(ui.DialogButton, {
      onClick: () => ui.showModal(h(ui.ModalRoot, null, h(ui.DialogButton, null, "弹窗"))),
    }, "详情"));
    return {content: h(ui.DialogButton, null, "面板")};
  });
  router.CloseSideMenus();
  router.Navigate("/settings");
  router.Navigate("/list/2");
  await settle();
  const opener = active();
  router.Navigate("/list/2");
  assert.ok(active() === opener);
  bridge.key("accept");
  await settle();
  assert.equal(active().textContent, "弹窗");
  for (const [path, label] of [["/list/2", "详情"], ["/settings", "设置"], [null, "面板"]]) {
    bridge.key("back");
    await settle();
    assert.equal(router.currentPath, path);
    assert.equal(active().textContent, label);
    assert.deepEqual(exits(), []);
  }
  bridge.key("back");
  await settle();
  assert.deepEqual(exits(), ["back"]);
});

test("host routes: removing a registration invalidates its descendants, even after re-registration", async t => {
  const {router, routes, exits} = await routePanel(t, () => ({content: "面板"}));
  for (const path of ["/a", "/a/items", "/b"]) routes.addRoute(path, () => path);
  router.Navigate("/a");
  router.Navigate("/a/items/2");
  router.Navigate("/b/item");
  routes.removeRoute("/a/items");
  routes.addRoute("/a/items", () => "新页面");
  routes.removeRoute("/b");
  await settle();
  assert.equal(router.currentPath, "/a");
  router.GoBack();
  assert.equal(router.currentPath, null);
  assert.deepEqual(exits(), []);
});

test("host routes: removing a shadow or its mounted owner uses the actual visit", async t => {
  const {router, routes, exits} = await routePanel(t, () => ({content: "panel"}));
  routes.addRoute("/root", () => "parent");
  router.Navigate("/root/x");
  routes.addRoute("/root/x", () => "shadow");
  routes.removeRoute("/root/x");
  assert.equal(router.currentPath, "/root/x");
  routes.addRoute("/root/x", () => "new");
  router.CloseSideMenus();
  routes.removeRoute("/root");
  await settle();
  assert.equal(router.currentPath, null);
  assert.deepEqual(exits(), []);
});

test("host routes: replacing the active owner retires its visit once", async t => {
  const {router, routes, exits} = await routePanel(t, () => ({content: "panel"}));
  routes.addRoute("/parent", () => "parent");
  routes.addRoute("/leaf", () => "old");
  router.Navigate("/parent");
  router.Navigate("/leaf");
  routes.addRoute("/leaf", () => "replacement");
  assert.equal(router.currentPath, "/parent");
  router.Navigate("/leaf");
  assert.equal(router.currentPath, "/leaf");
  routes.removeRoute("/leaf");
  assert.equal(router.currentPath, "/parent");
  router.GoBack();
  await settle();
  assert.equal(router.currentPath, null);
  assert.deepEqual(exits(), []);
});

test("host routes: a late native opener restores focus unless the user has tapped elsewhere", async t => {
  const {router, bridge, document, active, tap, inserted} = await routePanel(t, (h, ui, nav, routes) => {
    routes.addRoute("/parent", () => h(ui.PanelSection, null,
      h(ui.DialogButton, null, "工具"), h(ui.DialogButton, null, "帮助")));
    routes.addRoute("/child", () => "详情");
    return {content: "面板"};
  });
  const insert = () => {
    const button = document.createElement("button");
    button.setAttribute("id", "opener");
    document.querySelector(".plugin-content").appendChild(button);
    inserted(button);
    return button;
  };
  router.Navigate("/parent");
  await settle();
  tap(insert());
  for (const intervene of [false, true]) {
    router.Navigate("/child");
    await settle();
    bridge.key("back");
    await settle();
    assert.equal(router.currentPath, "/parent");
    assert.equal(active().textContent, "工具");
    const help = document.querySelectorAll("button")[1];
    if (intervene) tap(help);
    const opener = insert();
    await settle();
    assert.ok(active() === (intervene ? help : opener));
    assert.ok(active().revealed);
    assert.equal(document.querySelectorAll("[data-decky-focus]").length, 1);
  }
});

test("host routes: a same-turn tap overrides queued quick-panel focus recovery", async t => {
  const {bridge, tap, document, active} = await routePanel(t, (h, ui, nav, routes) => {
    routes.addRoute("/page", () => "详情");
    return {content: h(ui.PanelSection, null, h(ui.DialogButton, null, "首项"),
      h(ui.DialogButton, {onClick: () => nav.Navigate("/page")}, "入口"))};
  });
  tap(document.querySelectorAll("button")[1]);
  await settle();
  bridge.key("back");
  tap(document.querySelector("button"));
  await settle();
  assert.equal(active().textContent, "首项");
});

test("host routes: B revokes the keyboard request and its late reply cannot edit a new field", async t => {
  const edits = [];
  const {bridge, router, sent} = await routePanel(t, (h, ui, nav, routes) => {
    routes.addRoute("/edit", () => h(ui.TextField, {
      type: "text", defaultValue: "3", onChange: event => edits.push(event.target.value),
      ref: el => { if (el) Object.assign(el, {selectionStart: 0, selectionEnd: 0, maxLength: 8, setSelectionRange() {}}); },
    }));
    return {content: "面板"};
  });
  const open = async () => {
    router.Navigate("/edit");
    await settle();
    bridge.key("accept");
    return sent("keyboard").at(-1).id;
  };
  const first = await open();
  bridge.key("back");
  assert.equal(sent("keyboard").length, 2);
  assert.deepEqual(sent("keyboard")[1], {type: "keyboard", id: first, cancel: true});
  const second = await open();
  assert.notEqual(second, first);
  bridge.input({id: first, value: "9", caret: 1});
  bridge.input({id: second, value: "4", caret: 1});
  assert.deepEqual(edits, ["4"]);
});

test("host identity: a changed snapshot revokes both events and cached RPC handles", async t => {
  for (const change of [{accountScope: "synthetic"}, {name: "replacement"}, {version: "2"}]) {
    const {bridge, connect, sent} = await routePanel(t, () => ({content: "panel"}));
    let seen = 0;
    const api = connect();
    const read = api.callable("synthetic_read");
    api.addEventListener("tick", () => seen++);
    bridge.update({name: "fixture", viewedAppId: 123});
    bridge.emit({name: "tick", args: []});
    assert.equal(seen, 1);
    bridge.update(change);
    bridge.update({name: "fixture"});
    bridge.emit({name: "tick", args: []});
    assert.equal(seen, 1);
    assert.equal(sent("error").length, 1);
    await assert.rejects(read(), /unavailable/);
    assert.equal(sent("call").length, 0);
    bridge.dispose();
    assert.equal(sent("disposed").length, 1);
  }
});

test("host routes: repeated menu close requests produce a single deferred close", async t => {
  const {router, exits} = await routePanel(t, () => ({content: "面板"}));
  router.CloseSideMenus();
  router.CloseSideMenus();
  assert.deepEqual(exits(), []);
  await settle();
  assert.deepEqual(exits(), ["close"]);
});

test("host routes: B cancels a queued side-menu close even if a popup consumes B", async t => {
  const {router, bridge, exits, active} = await routePanel(t, (h, ui) => ({
    content: h(ui.DialogButton, {
      onClick: () => ui.showModal(h(ui.ModalRoot, null, h(ui.DialogButton, null, "详情"))),
    }, "主面板"),
  }));
  bridge.key("accept");
  await settle();
  assert.equal(active().textContent, "详情");
  router.CloseSideMenus();
  bridge.key("back");
  await settle();
  assert.equal(active().textContent, "主面板");
  assert.deepEqual(exits(), []);
  router.CloseSideMenus();
  router.GoBack();
  await settle();
  assert.deepEqual(exits(), ["back"]);
});

test("host lifecycle: replace a pending factory with a fresh WebView before resolving it", async t => {
  let entered, finish, retired = 0;
  const started = new Promise(resolve => { entered = resolve; });
  const delayed = new Promise(resolve => { finish = resolve; });
  const previous = routePanel(t, async (h, ui, router, routes, bridge) => {
    routes.addRoute("/shared", () => "old");
    entered(bridge);
    await delayed;
    routes.removeRoute("/shared");
    return {content: "old", onDismount() { retired++; }};
  }, {failed: true});
  const old = await started;
  old.dispose();
  let current;
  try {
    current = await routePanel(t, (h, ui, router, routes) => {
      routes.addRoute("/shared", () => h(ui.DialogButton, null, "new"));
      return {content: "panel"};
    });
    current.router.Navigate("/shared");
  } finally {
    finish();
  }
  const stale = await previous;
  await settle();
  assert.equal(retired, 1);
  assert.equal(stale.sent("mounted").length, 0);
  assert.equal(stale.sent("disposed").length, 1);
  assert.equal(current.router.currentPath, "/shared");
  assert.equal(current.active().textContent, "new");
  assert.deepEqual(current.exits(), []);
});

test("host lifecycle: a late rejection after revocation stays in the retired WebView", async t => {
  const stale = await routePanel(t, async (h, ui, router, routes, bridge) => {
    bridge.dispose();
    await settle();
    throw new Error("late");
  }, {failed: true});
  assert.equal(stale.sent("disposed").length, 1);
  for (const type of ["error", "warning", "mounted", "dirty"]) assert.deepEqual(stale.sent(type), []);
  assert.deepEqual(stale.exits(), []);
});

test("host visibility: delayed B cannot leave a hidden view or pop its route", async t => {
  const {bridge, router, exits} = await routePanel(t, (h, ui, nav, routes) => {
    routes.addRoute("/view", () => h(ui.DialogButton, null, "下一页"));
    return {content: h(ui.DialogButton, null, "面板")};
  });
  bridge.visible(false);
  bridge.key("back");
  await settle();
  assert.deepEqual(exits(), []);
  bridge.visible(true);
  router.Navigate("/view");
  await settle();
  bridge.visible(false);
  bridge.key("back");
  router.GoBack();
  await settle();
  assert.equal(router.currentPath, "/view");
  assert.deepEqual(exits(), []);
  bridge.visible(true);
  await settle();
  bridge.key("back");
  await settle();
  assert.equal(router.currentPath, null);
  assert.deepEqual(exits(), []);
  bridge.key("back");
  await settle();
  assert.deepEqual(exits(), ["back"]);
});

test("host lifecycle: repeated sessions isolate route, event and call registrations", async t => {
  let exits = 0, events = 0;
  for (let i = 0; i < 10; i++) {
    const session = await routePanel(t, (h, ui, router, routes) => {
      if (i % 2 === 0) routes.addRoute("/optional", () => "item");
      return {content: "panel", onDismount() { exits++; }};
    });
    const api = session.connect();
    api.addEventListener("tick", () => events++);
    session.bridge.emit({name: "tick", args: []});
    session.bridge.visible(false);
    session.bridge.visible(true);
    session.bridge.dispose();
    session.bridge.dispose();
    session.bridge.emit({name: "tick", args: []});
    session.bridge.reply({id: 1, result: true});
    await assert.rejects(api.call("synthetic_read"), /unavailable/);
    assert.equal(session.sent("mounted")[0].routeCount, i % 2 === 0 ? 1 : 0);
    assert.equal(session.sent("disposed").length, 1);
    assert.equal(session.sent("call").length, 0);
    assert.equal(exits, i + 1);
    assert.equal(events, i + 1);
  }
});

test("host lifecycle: re-registering an event listener waits for the next dispatch", async t => {
  const {bridge, connect, sent} = await routePanel(t, (h, ui) => ({content: h(ui.DialogButton, null, "测试")}));
  const api = connect();
  const seen = [];
  const second = id => seen.push("b" + id);
  const first = id => {
    seen.push("a" + id);
    if (id === 1) {
      api.removeEventListener("changed", second);
      api.addEventListener("changed", second);
      api.removeEventListener("changed", first);
      api.addEventListener("changed", first);
    }
  };
  api.addEventListener("changed", first);
  api.addEventListener("changed", second);
  bridge.emit({name: "changed", args: [1]});
  assert.deepEqual(seen, ["a1"]);
  bridge.emit({name: "changed", args: [2]});
  assert.deepEqual(seen, ["a1", "b2", "a2"]);
  api.addEventListener("changed", async () => { throw new Error("fixture"); });
  bridge.emit({name: "changed", args: [3]});
  await settle();
  assert.equal(sent("warning").filter(p => p.message === "fixture").length, 1);
});

test("host lifecycle: disposal during an event revokes queued and late UI actions", async t => {
  const {bridge, connect, sent, exits} = await routePanel(t, (h, ui) => ({content: h(ui.DialogButton, null, "返回")}));
  let count = 0;
  const api = connect();
  api.addEventListener("close", () => bridge.dispose());
  api.addEventListener("close", () => count++);
  bridge.emit({name: "close", args: []});
  bridge.emit({name: "close", args: []});
  bridge.key("back");
  bridge.dispose();
  await settle();
  assert.equal(count, 0);
  assert.equal(sent("disposed").length, 1);
  assert.deepEqual(exits(), []);
});

test("host lifecycle: an initial React failure is never reported as a successful mount", async t => {
  const {bridge, sent, exits} = await routePanel(t, h => ({
    content: h(function Broken() { throw new Error("broken fixture"); }),
  }), {failed: true});
  bridge.key("back");
  bridge.visible(true);
  await settle();
  assert.equal(sent("error").length, 1);
  assert.equal(sent("mounted").length, 0);
  assert.equal(sent("dirty").length, 0);
  assert.deepEqual(exits(), []);
});

test("host lifecycle: a late factory cannot mount or close and dismounts exactly once", async t => {
  let handle, count = 0;
  const panel = await routePanel(t, async (h, ui, router, routes) => {
    handle.dispose();
    handle.dispose();
    await Promise.resolve();
    routes.addRoute("/late", () => "late");
    router.Navigate("/late");
    router.CloseQuickAccessMenu();
    return {content: "late", async onDismount() {
      count++;
      await Promise.resolve();
      router.CloseQuickAccessMenu();
      throw new Error("late cleanup");
    }};
  }, {failed: true, beforeBoot: bridge => { handle = bridge; }});
  await settle();
  assert.equal(count, 1);
  assert.equal(panel.sent("disposed").length, 1);
  for (const type of ["mounted", "dirty", "error", "warning"]) assert.equal(panel.sent(type).length, 0);
  assert.deepEqual(panel.exits(), []);
});

test("host identity: an early release preserves the original drain receipt", async t => {
  let exits = 0;
  const {bridge, sent} = await routePanel(t, (h, ui) => ({
    content: h(ui.TextField, {
      type: "text", defaultValue: "x",
      ref: el => { if (el) Object.assign(el, {selectionStart: 0, selectionEnd: 0, maxLength: 8, setSelectionRange() {}}); },
    }),
    onDismount() { exits++; },
  }));
  bridge.key("accept");
  const id = sent("keyboard").at(-1).id;
  bridge.update({accountScope: "synthetic", language: "french"});
  await settle();
  assert.equal(exits, 1);
  assert.equal(sent("disposed").length, 0);
  bridge.dispose();
  bridge.dispose();
  assert.deepEqual(sent("disposed"), [{type: "disposed", dismounted: true, revoked: id}]);
  assert.equal(exits, 1);
});

test("host locale: a queued refresh preserves editing but identity loss revokes it once", async t => {
  for (const [identity, deferred] of [
    [{accountScope: "next"}, true], [{version: "2"}, false], [{name: "other"}, true],
  ]) {
    const edits = [];
    let stops = 0;
    const {bridge, active, document, sent} = await routePanel(t, (h, ui) => ({
      content: h(ui.TextField, {
        type: "text", defaultValue: "3", placeholder: "Plugin hint", bShowClearAction: true,
        ref: el => { if (el) Object.assign(el, {selectionStart: 0, selectionEnd: 0, maxLength: 8, setSelectionRange() {}}); },
        onChange: event => edits.push(event.target.value),
      }),
      onDismount() { stops++; },
    }));
    const input = document.querySelector("input");
    assert.ok(active() === input);
    bridge.key("accept");
    const first = sent("keyboard").at(-1).id;
    // This update may already be queued before the native editor becomes visible.
    bridge.update({language: "french"});
    await settle();
    assert.equal(document.querySelector(".dfl-compact").getAttribute("aria-label"), "Effacer");
    assert.equal(input.getAttribute("placeholder"), "Plugin hint");
    assert.ok(input.isConnected && active() === input);
    assert.equal(sent("keyboard").length, 1);
    bridge.input({id: first, value: "4", caret: 1});
    bridge.input({id: first, value: "9", caret: 1});
    assert.deepEqual(edits, ["4"]);
    bridge.key("accept");
    const second = sent("keyboard").at(-1).id;
    assert.notEqual(second, first);
    bridge.input({id: first, value: "9", caret: 1});
    bridge.update({...identity, language: "spanish"});
    bridge.input({id: second, value: "9", caret: 1});
    if (deferred) await settle();
    bridge.dispose();
    bridge.dispose();
    await settle();
    assert.deepEqual(edits, ["4"]);
    assert.equal(sent("mounted").length, 1);
    assert.equal(sent("error").length, 1);
    assert.equal(stops, 1);
    assert.deepEqual(sent("keyboard").filter(p => p.cancel), [{type: "keyboard", id: second, cancel: true}]);
    assert.deepEqual(sent("disposed"), [{type: "disposed", dismounted: true, revoked: second}]);
    assert.equal(sent("call").length + sent("service").length, 0);
  }
});

test("host lifecycle: the drain receipt represents synchronous cleanup and a detached field only", async t => {
  for (const [handler, done] of [
    [undefined, false], [() => { throw Error("synthetic"); }, false],
    [async () => {}, false], [() => "not a wire value", true],
  ]) {
    const {bridge, sent} = await routePanel(t, (h, ui) => ({
      content: h(ui.TextField, {
        type: "text", defaultValue: "x",
        ref: el => { if (el) Object.assign(el, {selectionStart: 0, selectionEnd: 0, maxLength: 8, setSelectionRange() {}}); },
      }),
      onDismount: handler,
    }));
    bridge.key("accept");
    const id = sent("keyboard").at(-1).id;
    bridge.dispose();
    bridge.dispose();
    await settle();
    assert.deepEqual(sent("disposed"), [{type: "disposed", dismounted: done, revoked: id}]);
    assert.equal(sent("keyboard").filter(event => event.cancel).length, 1);
  }
});

test("host lifecycle: rejected cleanup and stale handles cannot re-open a disposed session", async t => {
  let count = 0;
  const {bridge, router, exits, sent} = await routePanel(t, () => ({
    content: "panel", async onDismount() { count++; throw new Error("cleanup"); },
  }));
  router.CloseSideMenus();
  bridge.dispose();
  bridge.dispose();
  router.CloseQuickAccessMenu();
  router.GoBack();
  await bridge.boot({name: "fixture", source: ""});
  await settle();
  assert.equal(count, 1);
  assert.equal(sent("mounted").length, 1);
  assert.equal(sent("disposed").length, 1);
  assert.deepEqual(exits(), []);
});

test("host lifecycle: a throwing error getter cannot suppress failure or queue a close", async t => {
  const {bridge, router, sent, exits} = await routePanel(t, (h, ui, nav) => {
    nav.CloseSideMenus();
    throw {get message() { throw new Error("getter"); }};
  }, {failed: true});
  router.CloseQuickAccessMenu();
  bridge.key("back");
  await settle();
  assert.equal(sent("mounted").length, 0);
  assert.equal(sent("error").length, 1);
  assert.deepEqual(exits(), []);
  bridge.dispose();
  assert.equal(sent("disposed").length, 1);
});

test("host lifecycle: a failed React panel is released before native disposal", async t => {
  let count = 0;
  const {bridge, sent, exits} = await routePanel(t, h => ({
    content: h(function Broken() { throw new Error("render"); }),
    onDismount() { count++; throw new Error("cleanup"); },
  }), {failed: true});
  assert.equal(count, 1);
  bridge.dispose();
  assert.equal(count, 1);
  assert.equal(sent("error").length, 1);
  assert.equal(sent("disposed").length, 1);
  assert.deepEqual(exits(), []);
});

test("host keyboard: masked password TextField sends empty secret request and commits verified reply", async t => {
  const edits = [];
  const {bridge, active, document, sent} = await routePanel(t, (h, ui) => ({
    content: h(ui.TextField, {
      bIsPassword: true, defaultValue: "preexisting", maxLength: 32,
      ref: el => { if (el) Object.assign(el, {selectionStart: 0, selectionEnd: 0, maxLength: 32, setSelectionRange() {}}); },
      onChange: event => edits.push(event.target.value),
    }),
  }));
  const input = document.querySelector("input");
  assert.equal(input.type, "password");
  assert.ok(input.hasAttribute("data-decky-secret"));
  assert.ok(active() === input);

  bridge.key("accept");
  const openPacket = sent("keyboard").at(-1);
  assert.deepEqual(openPacket, {
    type: "keyboard", id: openPacket.id, secret: true, value: "",
    selectionStart: 0, selectionEnd: 0, maxLength: 32, inputType: "password",
    domAckVersion: 1,
  });
  const original = input.value;
  assert.equal(original, "preexisting");

  // Cancel does not write, including a later reply to the retired ID.
  bridge.input({id: openPacket.id, cancel: true});
  bridge.input({id: openPacket.id, value: "other", caret: 5});
  assert.deepEqual(edits, []);
  assert.equal(input.value, original);

  // Version 1 is advertised on every request, but the compound DOM-ACK
  // path must reject a secret field. Its negative ACK contains no value.
  bridge.key("accept");
  const second = sent("keyboard").at(-1);
  assert.notEqual(second.id, openPacket.id);
  assert.deepEqual(second, {...openPacket, id: second.id});
  bridge.input({id: second.id, domAckAttempt: 1, value: "not-written", caret: 11, submit: false});
  assert.deepEqual(sent("keyboard").at(-1), {
    type: "keyboard", id: second.id, domAckAttempt: 1, domAccepted: false,
  });
  // A duplicate compound ticket or legacy scalar cannot bypass rejection.
  const ackCount = sent("keyboard").length;
  bridge.input({id: second.id, domAckAttempt: 1, value: "other", caret: 5, submit: false});
  bridge.input({id: second.id, value: "other", caret: 5});
  assert.equal(sent("keyboard").length, ackCount);
  assert.deepEqual(edits, []);
  assert.equal(input.value, original);
  bridge.input({id: second.id, cancel: true});

  // A fresh verified masked reply uses the existing scalar contract.
  bridge.key("accept");
  const third = sent("keyboard").at(-1);
  assert.notEqual(third.id, second.id);
  assert.deepEqual(third, {...openPacket, id: third.id});
  bridge.input({id: third.id, value: "s3cr3t!", caret: 7});
  // Replay of the same ID is ignored.
  bridge.input({id: third.id, value: "other", caret: 5});
  assert.deepEqual(edits, ["s3cr3t!"]);
  assert.equal(input.value, "s3cr3t!");
  assert.equal(input.type, "password");
  assert.ok(input.hasAttribute("data-decky-secret"));
});

test("QuickAccessTab exposes @decky/ui 4.16.4 Soundtrack, Soundtracks alias and VRBatteries", t => {
  const {api} = setup(t);
  assert.equal(Object.isFrozen(api.QuickAccessTab), true);
  assert.equal(api.QuickAccessTab.Notifications, 0);
  assert.equal(api.QuickAccessTab.Help, 6);
  assert.equal(api.QuickAccessTab.Soundtrack, 7);
  assert.equal(api.QuickAccessTab.Soundtracks, 7);
  assert.equal(api.QuickAccessTab.VRBatteries, 8);
  assert.equal(api.QuickAccessTab.Decky, 999);
});

test("SidebarNavigation filters hidden/separator pages and syncs router.Navigate without remount", t => {
  const {api, h, router, mount, document, key, flushSync, useState} = setup(t);
  const navigated = [];
  const origNavigate = router.Navigate.bind(router);
  router.Navigate = next => { navigated.push(next); origNavigate(next); };
  let mounts = 0;
  function TrackedSidebar({pages}) {
    // Runs only on initial mount; switching tabs must not remount the sidebar shell.
    useState(() => ++mounts);
    return h(api.SidebarNavigation, {title: "Decky Clash", showTitle: true, pages});
  }
  const pages = [
    "separator",
    null,
    {route: "/pages/hidden", title: "Hidden", content: "Hidden body", visible: false},
    {route: "/pages/one", title: "One", content: "Page one"},
    {route: "/pages/two", title: "Two", content: "Page two"},
    {id: "local-only", title: "Local", content: "Local body"},
  ];
  mount(h(TrackedSidebar, {pages}));
  const tabs = document.querySelectorAll("[role=tab]");
  assert.deepEqual(tabs.map(n => n.textContent), ["One", "Two", "Local"]);
  assert.equal(document.querySelector("[role=tabpanel]").textContent, "Page two");
  assert.deepEqual(navigated, []);

  // Clicking a slash-prefixed route tab updates local state and syncs router.Navigate.
  flushSync(() => tabs[0].click());
  assert.equal(document.querySelector("[role=tabpanel]").textContent, "Page one");
  assert.equal(router.currentPath, "/pages/one");
  assert.deepEqual(navigated, ["/pages/one"]);

  // Re-clicking the same active route does not redundantly call router.Navigate.
  flushSync(() => tabs[0].click());
  assert.deepEqual(navigated, ["/pages/one"]);

  // Stepping via shoulder bumper syncs router.Navigate for slash routes.
  key("rb");
  assert.equal(document.querySelector("[role=tabpanel]").textContent, "Page two");
  assert.equal(router.currentPath, "/pages/two");
  assert.deepEqual(navigated, ["/pages/one", "/pages/two"]);

  // Stepping to a non-slash tab id updates local state without calling router.Navigate.
  key("rb");
  assert.equal(document.querySelector("[role=tabpanel]").textContent, "Local body");
  assert.equal(router.currentPath, "/pages/two");
  assert.deepEqual(navigated, ["/pages/one", "/pages/two"]);
  assert.equal(mounts, 1);
});

test("Field forwards object and callback refs to its outer container and preserves FullWidthFieldScope", t => {
  const {api, h, mount, document} = setup(t);
  const objRef = {current: null};
  const cbCalls = [];
  mount(h("div", {className: "FullWidthFieldScope"},
    h(api.Field, {
      ref: objRef,
      label: "Mode",
      description: "Full width test",
      childrenContainerWidth: "max",
      className: "custom-field",
    }, h(api.DialogButton, null, "Switch")),
    h(api.Field, {
      ref: el => cbCalls.push(el),
      label: "Callback",
      className: "FullWidthFieldScope",
    }, h(api.DialogButton, null, "Action")),
  ));

  assert.ok(objRef.current, "object ref must attach to Field outer container");
  assert.equal(objRef.current.tagName, "DIV");
  assert.equal(objRef.current.matches(".dfl-field"), true);
  assert.equal(objRef.current.matches(".dfl-full-width"), true);
  assert.equal(objRef.current.matches(".custom-field"), true);
  assert.ok(objRef.current.closest(".FullWidthFieldScope"));
  assert.equal(objRef.current.querySelector(".dfl-control").getAttribute("data-width"), "max");

  const cbNode = cbCalls.at(-1);
  assert.ok(cbNode, "callback ref must attach to Field outer container");
  assert.equal(cbNode.tagName, "DIV");
  assert.equal(cbNode.matches(".dfl-field"), true);
  assert.equal(cbNode.matches(".FullWidthFieldScope"), true);

  // Unmounting clears both refs cleanly.
  mount(null);
  assert.equal(objRef.current, null);
  assert.equal(cbCalls.at(-1), null);
  assert.equal(document.querySelector(".dfl-field"), null);
});

test("style.css binds theme tokens on zero-specificity :where(:root) and styles accessible toasts", () => {
  const css = readFileSync(new URL("../style.css", import.meta.url), "utf8");
  let depth = 0;
  for (const ch of css) {
    if (ch === "{") depth++;
    else if (ch === "}") depth--;
    assert.ok(depth >= 0, "unbalanced closing brace in style.css");
  }
  assert.equal(depth, 0, "unbalanced braces in style.css");
  assert.match(css, /:where\(:root\)\s*\{/);
  for (const token of [
    "--gpSystemDarkestGrey", "--gpSystemDarkerGrey", "--gpColor-Blue",
    "--gpFocus-Ring", "--decky-bg", "--decky-surface", "--decky-accent",
    "--dfl-base", "--dfl-raised", "--dfl-accent", "--dfl-line", "--dfl-focus",
  ]) {
    assert.ok(css.includes(token), "style.css missing token " + token);
  }
  assert.match(css, /\.aurora-toast\b/);
  assert.match(css, /\.aurora-toast-clickable\b[\s\S]*min-height:\s*44px/);
  assert.match(css, /\.FullWidthFieldScope[\s\S]*max-width:\s*none/);
});

test("sticky tabs pin to the host scrollport while the plugin body supplies the inset", async t => {
  const {document} = await routePanel(t, h => ({
    title: "Fixture title",
    content: h("button", {className: "sticky-fixture-control"}, "control"),
  }));
  const body = document.querySelector(".plugin-content-body");
  assert.ok(body);
  assert.equal(body.parentElement, document.querySelector(".plugin-content"));
  assert.equal(document.querySelector(".plugin-title-view").parentElement, body);
  assert.equal(document.querySelector(".sticky-fixture-control").parentElement, body);

  const css = readFileSync(new URL("../style.css", import.meta.url), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
  const rules = new Map([...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map(([, head, props]) =>
    [head.trim(), new Map(props.split(";").map(d => d.trim().split(/:\s*/, 2)))]));
  const wrapped = ".plugin-content:has(> .plugin-content-body)";
  assert.equal(rules.get(".plugin-content")?.get("padding"), "16px 16px 24px");
  assert.equal(rules.get(wrapped)?.get("padding"), "0");
  assert.equal(rules.get(".plugin-content-body")?.get("padding"), "16px 16px 24px");
  assert.equal(rules.get(".plugin-content-body")?.get("min-height"), "100%");
  assert.equal(rules.get(".plugin-content-body")?.get("box-sizing"), "border-box");
  assert.equal(rules.get(wrapped + " :where(.dfl-tab-row)")?.get("top"), "0");
  assert.equal(rules.get(":is(.plugin-content, .dfl-layer) :where(.dfl-tab-row)")?.get("position"), "sticky");
});

test("Decky row, switch, tab and neutral button focus change paint only", () => {
  const css = readFileSync(new URL("../style.css", import.meta.url), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
  const scope = ":is(.plugin-content, .dfl-layer) ";
  const focus = ":is(:focus, [data-decky-focus], .gpfocus)";
  const field = ".dfl-field:has(:focus, [data-decky-focus], .gpfocus)";
  const toggle = ".dfl-toggle:not([aria-checked=true])" + focus;
  const hover = "background-color: var(--aurora-surface-hover, #2d323d)";
  const buttonPaint = [hover, "color: #ffffff", "border-color: var(--dfl-focus, var(--gpFocus-Ring, #1a9fff))"];
  const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)];
  for (const [selector, paint] of [
    [field, [hover]],
    [field + " .dfl-label", ["color: #ffffff"]],
    [field + " .dfl-description", ["color: var(--decky-text, #dcdedf)"]],
    [toggle, [hover, "border-color: var(--dfl-focus, #1a9fff)"]],
    [toggle + " > span", ["background-color: #ffffff"]],
    [".dfl-tab-row > .dfl-button" + focus, buttonPaint],
    [".dfl-button:not(.dfl-primary):not(.dfl-danger):not(.dfl-toggle):not(.dfl-checkbox)" + focus, buttonPaint],
  ]) {
    // Only split the top-level rule list, not commas inside :is() or :has().
    const rule = rules.find(([, head]) => head.trim().split(/,\s*(?=:is\(\.plugin-content,)/).includes(scope + selector));
    assert.ok(rule, "missing scoped selector " + selector);
    assert.deepEqual(rule[2].split(";").map(d => d.trim()).filter(Boolean).sort(), [...paint].sort(), selector);
  }
});

test("B2 synthetic webpack module finder, findSP, ModalResult.Update and new @decky/ui components", async t => {
  const ui = setup(t);
  const {api, h, mount, document} = ui;

  // findSP returns window/globalThis
  assert.equal(typeof api.findSP, "function");
  assert.ok(api.findSP());

  // New Steam class-name maps exist on DFL and are discoverable via findModule/findAllModules
  for (const mapName of [
    "quickAccessControlsClasses", "quickAccessMenuClasses", "gamepadTabbedPageClasses",
    "appDetailsClasses", "libraryAssetImageClasses", "playSectionClasses",
  ]) {
    assert.ok(api[mapName] && typeof api[mapName] === "object", mapName);
    assert.equal(api.findModule(m => m === api[mapName]), api[mapName], "findModule " + mapName);
  }
  assert.ok(api.findAllModules(m => m && typeof m.PanelSection === "string").length >= 2);
  assert.equal(api.findModuleChild(m => typeof m?.ModalPosition === "function" && m.ModalPosition), api.ModalPosition);
  assert.equal(api.findModuleChild(m => m?.SimpleModal), api.SimpleModal);
  assert.equal(api.findModuleChild(m => m?.Router), api.Router);
  assert.equal(api.findModuleExport(exp => exp === api.ControlsList), api.ControlsList);
  assert.ok(api.findModuleByExport(exp => exp === api.SimpleModal));

  // New components render cleanly
  mount(h(api.ModalPosition, {className: "pos-test"},
    h(api.SimpleModal, null,
      h(api.DialogSubHeader, null, "Sub"),
      h(api.DialogLabel, null, "Lbl"),
      h(api.DialogBodyText, null, "BodyText"),
      h(api.ControlsList, {spacing: "standard"},
        h(api.DialogButton, null, "Go"),
      ),
    ),
  ));
  const posEl = document.querySelector(".dfl-modal-position");
  assert.ok(posEl && posEl.matches(".pos-test"));
  assert.ok(document.querySelector(".dfl-simple-modal"));
  assert.equal(document.querySelector(".dfl-subheader")?.textContent, "Sub");
  assert.equal(document.querySelector(".dfl-label")?.textContent, "Lbl");
  assert.equal(document.querySelector(".dfl-body-text")?.textContent, "BodyText");
  assert.ok(document.querySelector(".dfl-controls"));

  // ModalResult.Update(newEl) swaps modal content in place
  ui.setView(true);
  const modal = api.showModal(h(api.ModalRoot, null, h(api.DialogBody, null, "Step 1")));
  await new Promise(resolve => setTimeout(resolve, 25));
  assert.ok(document.body.textContent.includes("Step 1"));
  assert.equal(typeof modal.Update, "function");
  modal.Update(h(api.ModalRoot, null, h(api.DialogBody, null, "Step 2")));
  await new Promise(resolve => setTimeout(resolve, 25));
  assert.ok(document.body.textContent.includes("Step 2"));
  assert.ok(!document.body.textContent.includes("Step 1"));
  modal.Close();
  await new Promise(resolve => setTimeout(resolve, 25));
});


test("Vela grid moves on the same row/column then reaches precision, pause and reset", t => {
  const {api, h, mount, move, active, document, buttons, useState} = setup(t);
  const changes = [], actions = [];
  function Page() {
    const [value, setValue] = useState(0.5);
    return h("section", null,
      h(api.Focusable, {flowChildren: "grid"}, ["m0", "m1", "m2", "m3"].map(id =>
        h(api.DialogButton, {id, key: id, onClick: () => actions.push(id)}, id))),
      h(api.SliderField, {label: "Precision", min: 0.25, max: 0.75, step: 0.125, value,
        onChange: n => { changes.push(n); setValue(n); }}),
      h(api.Focusable, {"flow-children": "row"}, ["Pause", "Reset"].map(id =>
        h(api.DialogButton, {id, key: id, onClick: () => actions.push(id)}, id))));
  }
  mount(h(Page));
  const [a,b,c,d,pause,reset] = buttons();
  [a,b,c,d,pause,reset].forEach((node,i) => { node.position = [[0,0],[96,0],[0,44],[96,44],[0,142],[110,142]][i]; });
  const range = document.querySelector("input");
  range.getBoundingClientRect = () => ({left: 0, right: 196, top: 90, bottom: 122, width: 196, height: 32});
  assert.equal(a.closest("[data-decky-flow=grid]")?.getAttribute("data-decky-flow"), "grid");
  for (const [key,next] of [["left",a],["up",a],["right",b],["right",b],["down",d],["left",c],
    ["up",a],["right",b],["down",d],["down",range]]) {
    move(key); assert.equal(active(), next, key);
  }
  for (const key of ["right","right","right","left","left","left","left","left"]) move(key);
  assert.deepEqual(changes, [0.625,0.75,0.625,0.5,0.375,0.25]);
  assert.equal(active(), range);
  move("down"); assert.equal(active(), pause);
  move("right"); assert.equal(active(), reset);
  assert.deepEqual(actions, []);
  move("accept"); assert.deepEqual(actions, ["Reset"]);
});

test("an uneven CSS grid does not wrap, skip a hidden card, or activate an offscreen action", t => {
  const {api,h,mount,move,active,buttons,document} = setup(t);
  const actions = [];
  mount(h("div", {id: "grid", style: {display: "grid", overflowX: "auto"}},
    ...["first","hidden","last","lower"].map(id => h(api.DialogButton, {
      key:id, id, hidden:id==="hidden", onClick:()=>actions.push(id),
    }, id))));
  const [first,hidden,last,lower] = buttons();
  first.position=[0,0]; hidden.position=[108,0]; last.position=[216,0]; lower.position=[0,44];
  const grid=document.querySelector("[id=grid]");
  Object.assign(grid,{clientWidth:100,scrollWidth:316});
  grid.getBoundingClientRect=()=>({left:0,right:100,top:0,bottom:88,width:100,height:88});
  let offset=0;
  Object.defineProperty(grid,"scrollLeft",{get:()=>offset,set:x=>{offset=Math.max(0,Math.min(216,x));}});
  last.getBoundingClientRect=()=>({left:216-offset,right:316-offset,top:0,bottom:32,width:100,height:32});
  last.scrollIntoView=()=>{grid.scrollLeft=216;};
  move("down"); assert.equal(active(),lower);
  move("right"); assert.equal(active(),lower); assert.equal(offset,140);
  move("right"); assert.equal(active(),lower); assert.equal(offset,216);
  grid.scrollLeft=0;
  move("up"); assert.equal(active(),first);
  move("right"); assert.equal(active(),last); assert.equal(offset,216);
  grid.scrollLeft=0; move("accept"); assert.equal(offset,216); assert.deepEqual(actions,["last"]);
});

test("blank capsules are not focus targets; icon, zero, label action and binary controls survive", t => {
  const {h, api, mount, buttons, active, move} = setup(t);
  let actions = 0;
  mount(h("section", null,
    h(api.ButtonItem, null, [null, false, "   "]),
    h(api.DialogButton, {id: "blank"}, h("span", null, "  ")),
    h(api.DialogButton, {id: "broken-icon"}, h("img", {src: ""})),
    h(api.DialogButton, {id: "zero"}, 0),
    h(api.ButtonItem, {id: "label", label: "Long game profile name", onClick: () => actions++}),
    h(api.DialogButton, {id: "icon"}, h("svg", null, h("path", {d:"M0 0h10"}))),
    h(api.Toggle, {checked:false}), h(api.DialogCheckbox, {checked:false})));
  const rows = buttons();
  assert.equal(rows.length, 5);
  assert.deepEqual(rows.slice(0,3).map(n => n.getAttribute("id")), ["zero","label","icon"]);
  assert.equal(rows[1].textContent,"Long game profile name");
  rows.forEach((node, i) => { node.position = [0, 42*i]; });
  assert.equal(active(), rows[0]); move("down"); move("accept");
  assert.equal(actions, 1);
});

test("wrapped grid chooses a nearby ragged row before a farther aligned card and reveals nearest edges", t => {
  const {h, api, mount, buttons, active, move} = setup(t);
  mount(h("div", {style:{display:"flex", flexWrap:"wrap", flexDirection:"row"}},
    ...["a","b","c","d"].map(id=>h(api.DialogButton,{key:id,id},id))));
  const [a,b,c,d] = buttons();
  a.position=[0,0]; b.position=[108,0]; c.position=[0,48]; d.position=[108,96];
  let reveal; c.scrollIntoView=options=>{reveal=options;};
  move("right"); assert.equal(active(),b); move("down"); assert.equal(active(),c);
  assert.equal(reveal.block,"nearest"); assert.equal(reveal.inline,"nearest"); assert.equal(reveal.behavior,"instant");
  move("right"); assert.equal(active(),c); move("down"); assert.equal(active(),d);
});

// Post-layout rectangles: exercise the production React fields and move()
// without relying on the synthetic DOM to lay out CSS or inherit styles.
function re5Box(el, left, top, width, height) {
  el.getBoundingClientRect = () => ({left, top, right:left + width, bottom:top + height, width, height});
}

test("mixed-width fields step one row at a time and horizontal focus cannot leave its row", t => {
  const {api, h, mount, document, active, move} = setup(t);
  const button = id => h("span", {key:id}, h(api.DialogButton, {id}, id));
  mount(h(api.DialogBody, null,
    h(api.PanelSectionRow, {id:"r1"}, h(api.Field, {label:"Row one"},
      h("div", {style:{display:"inline-flex", flexDirection:"row-reverse", flexWrap:"nowrap"}},
        button("firstIcon"), button("firstText")))),
    h(api.Field, {id:"r2", label:"Row two"}, button("onlyIcon")),
    h("div", {id:"r3", className:"dfl-reorderable-item"}, h(api.Field, {label:"Row three"},
      button("lastText"), button("lastIcon"))),
    h("button", {id:"unrelated"}, "Outside this list")));
  const el = id => document.querySelector("[id=" + id + "]");
  for (const [id, x, y, w, h] of [
    ["r1",0,0,340,56], ["firstText",20,0,140,20], ["firstIcon",285,27,30,26],
    ["r2",0,64,340,34], ["onlyIcon",286,65,30,29],
    ["r3",0,112,340,59], ["lastText",18,113,130,24], ["lastIcon",285,143,30,25],
    ["unrelated",350,64,40,30],
  ]) re5Box(el(id),x,y,w,h);
  el("firstText").focus();
  const at = (key, id) => { move(key); assert.equal(active().getAttribute("id"), id, key); };
  at("right","firstIcon"); at("right","firstIcon"); at("left","firstText");
  at("down","onlyIcon"); at("left","onlyIcon"); at("right","onlyIcon");
  at("down","lastIcon"); at("left","lastText"); at("left","lastText"); at("right","lastIcon");
  at("up","onlyIcon"); at("up","firstIcon");
});

test("an inner row keeps its horizontal edge inside a surrounding two-dimensional grid", t => {
  const {api, h, mount, document, move, active} = setup(t);
  mount(h("div", {role:"grid"},
    h(api.Field, {label:"Paired"},
      h("span", {style:{display:"inline-flex",flexDirection:"row",flexWrap:"nowrap"}},
        h(api.DialogButton, {id:"g1"}, "First"), h(api.DialogButton, {id:"g2"}, "Second"))),
    h(api.Field, {label:"Single"}, h(api.DialogButton, {id:"g3"}, "Other"))));
  const [a,b,c] = document.querySelectorAll("button");
  [a,b,c].forEach((n,i)=>re5Box(n,120*i,0,100,32));
  a.focus(); move("right"); assert.equal(active(),b); move("right"); assert.equal(active(),b);
  c.focus(); move("left"); assert.equal(active(),c);
});

test("vertical field navigation crosses a full-width wrapper without skipping an offset row", t => {
  const {api, h, mount, document, active, move} = setup(t);
  mount(h(api.DialogBody, null,
    h("div", null, h(api.ToggleField, {label:"Wide toggle", value:true})),
    h(api.Field, {label:"Next row"}, h(api.DialogButton, {id:"near"}, "Near")),
    h(api.PanelSectionRow, null, h(api.Field, {label:"Last row"}, h(api.DialogButton, {id:"far"}, "Far")))));
  const [toggle, near, far] = document.querySelectorAll("button");
  for (const [index,n] of [toggle,near,far].entries()) {
    const y=index*45;
    re5Box(n.closest(".dfl-row") ?? n.closest(".dfl-field"),0,y,400,36);
    re5Box(n,index===1?0:340,y+2,48,30);
  }
  assert.equal(active(),toggle); move("down"); assert.equal(active(),near);
  move("down"); assert.equal(active(),far); move("up"); assert.equal(active(),near);
  move("up"); assert.equal(active(),toggle);
});

test("QA focus identifies only the current field, its usable control slot, and permitted visible labels", async t => {
  const {api, h, mount, document, setQaFocusReporter, reportQaFocus} = setup(t);
  const icon = id => h(api.DialogButton, {id}, h("svg",null,h("path",{d:"M0 0h10"})));
  mount(h("section", null,
    h(api.Field, {id:"sort", focusable:true, label:"Row A", description:"https://private.invalid/a"},
      h(api.DialogButton, {id:"edit"}, "更新"), icon("more")),
    h(api.Field, {label:"Row B"}, h("button", {disabled:true}, "Ignored"), icon("single")),
    h(api.ButtonItem, {id:"btn", label:"Quality"}, "High"),
    h(api.ToggleField, {label:"Night mode", value:true}),
    h(api.DropdownItem, {id:"pick", label:"Theme", selectedOption:1, rgOptions:[{label:"Moon",data:1}]}),
    h(api.Field, {label:"Outer"}, h(api.Field, {label:"Inner"}, icon("nested"))),
    h(api.Field, {label:"https://private.invalid/no"}, h("button",{id:"badRow"},"Apply")),
    h(api.Field, {label:"Nominal"}, h("button",{id:"badButton","aria-label":"secret passcode"},"Apply")),
    h(api.Field, {label:"Hidden input"}, h("input",{type:"password",readOnly:true}), icon("privateIcon")),
    h(api.Field, {label:"Hidden marker"}, h("span",{"data-decky-secret":true},"invisible"), icon("marked")),
    h("button",{id:"outside"},"Standalone")));
  const byId = id => document.querySelector("[id=" + id + "]");
  const desc = document.querySelector(".dfl-description").firstChild;
  const saved = Object.getOwnPropertyDescriptor(desc,"nodeValue");
  Object.defineProperty(desc,"nodeValue",{configurable:true,get(){throw Error("description must not be read");}});
  t.after(()=>Object.defineProperty(desc,"nodeValue",saved));
  // Mount and focus are silent while local QA is off, even if reading a
  // field label would throw. No hidden or private value is ever serialized.
  const label = document.querySelector(".dfl-label").firstChild;
  const original = Object.getOwnPropertyDescriptor(label,"nodeValue");
  Object.defineProperty(label,"nodeValue",{configurable:true,get(){throw Error("QA is off");}});
  byId("more").focus(); reportQaFocus(); await settle();
  Object.defineProperty(label,"nodeValue",original);
  const packets=[]; setQaFocusReporter(p=>packets.push({...p}));
  const check = async (node, expected) => {
    node.focus(); reportQaFocus(); await settle(); assert.equal(packets.at(-1).activeText,expected);
  };
  await check(byId("edit"),"Row A · 更新"); await check(byId("more"),"Row A · #2");
  await check(byId("single"),"Row B · #1"); await check(byId("sort"),"Row A");
  await check(byId("btn"),"Quality · High"); await check(document.querySelector("[role=switch]"),"Night mode");
  assert.equal(byId("pick").getAttribute("aria-label"),"Theme · Moon");
  await check(byId("pick"),"Theme · Moon"); await check(byId("nested"),"Inner · #1");
  await check(byId("badRow"),null); await check(byId("badButton"),null);
  await check(byId("privateIcon"),null); await check(byId("marked"),null);
  await check(byId("outside"),"Standalone");
});

test("opt-in QA focus is deduplicated, bounded and never reads editable or hidden text", async t => {
  const {h,mount,document,setQaFocusReporter,reportQaFocus}=setup(t);
  const received=[];
  mount(h("button",{"aria-label":"Safe Control"},"fallback"));
  reportQaFocus(); await settle(); assert.deepEqual(received,[]);
  setQaFocusReporter(data=>received.push({...data}));
  reportQaFocus();reportQaFocus();await settle();
  assert.deepEqual(received,[{activeText:"Safe Control",activeTab:null}]);
  reportQaFocus();await settle();assert.equal(received.length,1);
  const long="可见".repeat(110);
  mount(h("button",{role:"tab","aria-selected":"true","aria-label":long},"short"));
  reportQaFocus();await settle();
  assert.deepEqual(received.at(-1),{activeText:[...long].slice(0,120).join(""),activeTab:[...long].slice(0,64).join("")});
  mount(h("input",{type:"password",value:"synthetic-only",readOnly:true}));
  const field=document.querySelector("input");
  Object.defineProperty(field,"value",{configurable:true,get(){throw Error("QA must not inspect editable values")}});
  reportQaFocus();await settle();assert.deepEqual(received.at(-1),{activeText:null,activeTab:null});
  delete field.value;
  mount(h("button",null,"Apply",h("span",{hidden:true},"synthetic-private")));
  reportQaFocus();await settle();assert.equal(received.at(-1).activeText,"Apply");
  const n=received.length;reportQaFocus();setQaFocusReporter(null);await settle();
  assert.equal(received.length,n);
});

test("host forwards opt-in QA focus only until disposal; normal boot is silent", async t => {
  const sample=(h,ui)=>({content:h(ui.DialogButton,{"aria-label":"Synthetic action"},"Synthetic action")});
  const normal=await routePanel(t,sample);
  const qa=p=>p.sent("warning").filter(m=>m.code==="qa_focus");
  assert.deepEqual(qa(normal),[]);
  const active=await routePanel(t,sample,{qaFocusExport:true});
  const actual=qa(active);
  assert.ok(actual.some(m=>m.activeText==="Synthetic action"));
  assert.ok(actual.every(m=>Object.keys(m).sort().join(",")==="activeTab,activeText,code,type"));
  const count=actual.length;
  await settle();assert.equal(qa(active).length,count);
  active.bridge.dispose();await settle();assert.equal(qa(active).length,count);
});

test("ToggleField puts pad focus on its switch and each A/click toggles once", t => {
  const {api, h, mount, active, key, document} = setup(t);
  const events = [];
  mount(h(api.ToggleField, {label: "Night mode", value: true, focusable: true,
    onClick: () => events.push("click"), onOKButton: () => events.push("OK"),
    onChange: next => events.push(next)}));
  const toggle = document.querySelector("[role=switch]");
  assert.equal(active(), toggle);
  assert.equal(toggle.getAttribute("aria-checked"), "true");
  key("accept"); assert.deepEqual(events.splice(0), ["OK", "click", false]);
  document.querySelector(".dfl-label").click();
  assert.deepEqual(events.splice(0), ["click", false]);
  toggle.click(); assert.deepEqual(events.splice(0), ["click", false]);
  document.querySelector(".dfl-field").dispatchEvent(new UIEvent("aurora-gamepad", {detail:{key:"accept"}}));
  assert.deepEqual(events.splice(0), ["click", false]);
  mount(h(api.DialogCheckbox, {checked: false, value: true,
    onActivate: () => events.push("activate"), onChange: next => events.push(next)}));
  key("accept"); assert.deepEqual(events, ["activate", true]);
});

test("clipped ToggleField accepts after one reveal, and never toggles if still hidden", t => {
  const {api, h, mount, active, key, document} = setup(t);
  const changes = [];
  mount(h("div", {style: {overflowY: "hidden"}}, h(api.ToggleField,
    {label: "Mode", checked: false, onChange: next => changes.push(next)})));
  const control = active();
  const viewport = document.querySelector(".dfl-field").parentElement;
  viewport.getBoundingClientRect = () => ({left: 0, right: 100, top: 0, bottom: 80});
  control.position = [0, 180];
  let reveal = null;
  control.scrollIntoView = options => { reveal = options; };
  key("accept"); assert.deepEqual(changes, []); assert.equal(reveal.block, "center");
  control.scrollIntoView = options => { reveal = options; control.position = [0, 15]; };
  key("accept"); assert.deepEqual(changes, [true]);
  assert.deepEqual({...reveal}, {behavior: "instant", block: "center", inline: "nearest"});
});

test("role-only switch can take A; explicit tab opt-out and disabled remain excluded", t => {
  const {h, mount, key, active} = setup(t);
  const calls = [];
  mount(h("section", null,
    h("div", {role:"switch", tabIndex:-1, onClick: () => calls.push("no")}),
    h("div", {role:"checkbox", "aria-disabled":true, onClick: () => calls.push("no")}),
    h("div", {role:"switch", onClick: () => calls.push("custom")})));
  assert.equal(active().getAttribute("role"), "switch");
  key("accept"); assert.deepEqual(calls, ["custom"]);
});

test("legacy focused field proxies A to its enabled checkbox rather than the wrapper", t => {
  const {api,h,mount,key,active,document} = setup(t);
  const calls = [];
  mount(h(api.Field, {label:"Old plugin", focusable:true, onClick:()=>calls.push("row")},
    h(api.DialogCheckbox, {checked:true, onChange: next => calls.push(next)})));
  assert.equal(active(), document.querySelector(".dfl-field"));
  key("accept"); assert.deepEqual(calls, [false]);
  assert.equal(active(), document.querySelector("[role=checkbox]"));
});

test("W95-A6 idle locale/telemetry renders cause 0 redundant re-renders, 0 listener churn, 0 scrollIntoView, and 0 dirty calls while keeping instant burst", async t => {
  const {api, h, mount, key, active, document, dirty, show, updateLocale, useText, scheduleFocus, flushSync, useState} = setup(t);
  let textRenders = 0, visRenders = 0, setTick, setExtra;
  function LocaleLeaf() {
    textRenders++;
    const translate = useText();
    return h("span", {className: "locale-leaf"}, translate("Loading"));
  }
  function VisLeaf() {
    visRenders++;
    return h("span", {className: "vis-leaf"}, api.useQuickAccessVisible() ? "on" : "off");
  }
  function ArmadaSettingsIdleFixture() {
    const [tick, _setTick] = useState(0);
    const [extra, _setExtra] = useState(false);
    setTick = _setTick;
    setExtra = _setExtra;
    return h(api.PanelSection, {title: "系统"},
      h(api.Field, {label: "日志目录", description: "/var/log/armada", focusable: true}),
      h(api.ToggleField, {label: "睡眠日志", checked: true, onChange: () => {}}),
      h(api.ButtonItem, {label: "刷新率", onClick: () => {}}, "校准控制器"),
      h(api.ProgressBar, {nProgress: 42}),
      h(LocaleLeaf),
      h(VisLeaf),
      extra ? h("div", {className: "extra-note", "data-tick": tick}, "idle") : null,
    );
  }

  mount(h(ArmadaSettingsIdleFixture));
  await Promise.resolve();
  // Focus lands on the childless ReadOnlyRow (data-decky-group).
  const readOnlyRow = document.querySelector("[data-decky-group]");
  assert.ok(readOnlyRow && readOnlyRow.matches(".dfl-field"), "ReadOnlyRow should carry data-decky-group");
  assert.equal(active(), readOnlyRow);

  // Instrument DOM listener churn and scrollIntoView calls on mounted controls.
  let listenerOps = 0;
  let scrollCalls = 0;
  const trackedNodes = document.querySelectorAll(".dfl-field, button");
  for (const node of trackedNodes) {
    const origAdd = node.addEventListener.bind(node);
    const origRem = node.removeEventListener.bind(node);
    node.addEventListener = (...args) => { listenerOps++; return origAdd(...args); };
    node.removeEventListener = (...args) => { listenerOps++; return origRem(...args); };
  }
  readOnlyRow.scrollIntoView = () => { scrollCalls++; };

  const dirtyBefore = dirty();
  const textBefore = textRenders;
  const visBefore = visRenders;

  // 1. Repeated identical locale + freshly cloned messages objects cause 0 re-renders and 0 dirty().
  flushSync(() => updateLocale({language: "schinese", messages: {Loading: "加载中"}}));
  const dirtyAfterFirstLocale = dirty();
  const textAfterFirstLocale = textRenders;
  assert.equal(dirtyAfterFirstLocale, dirtyBefore + 1);
  assert.equal(textAfterFirstLocale, textBefore + 1);
  assert.equal(visRenders, visBefore, "locale change must not wake useQuickAccessVisible subscribers");

  for (let i = 0; i < 10; i++) {
    flushSync(() => updateLocale({language: "zh_CN", messages: {Loading: "加载中"}}));
  }
  assert.equal(dirty(), dirtyAfterFirstLocale, "identical messages object must not trigger dirty()");
  assert.equal(textRenders, textAfterFirstLocale, "identical messages object must not re-render useText()");

  // 2. Repeated static parent re-renders + scheduleFocus() on childless data-decky-group cause
  //    0 listener churn, 0 redundant scrollIntoView(), and 0 dirty().
  for (let i = 1; i <= 10; i++) {
    flushSync(() => setTick(i));
    scheduleFocus();
    await Promise.resolve();
  }
  flushSync(() => setExtra(true));
  scheduleFocus();
  await Promise.resolve();
  flushSync(() => setExtra(false));
  scheduleFocus();
  await Promise.resolve();

  assert.equal(listenerOps, 0, "Pad must not detach/re-attach DOM listeners on static re-renders");
  assert.equal(scrollCalls, 0, "already-focused childless ReadOnlyRow must not call scrollIntoView while idle");
  assert.equal(dirty(), dirtyAfterFirstLocale, "static idle re-renders must emit 0 dirty() signals");

  // 3. Repeated visibility no-op emits 0 re-renders and 0 dirty(); real visibility change wakes only VisLeaf.
  const textBeforeVis = textRenders;
  const visBeforeVis = visRenders;
  show(true);
  assert.equal(dirty(), dirtyAfterFirstLocale);
  assert.equal(visRenders, visBeforeVis);
  show(false);
  show(true);
  await Promise.resolve();
  assert.equal(textRenders, textBeforeVis, "visibility toggle must not wake useText subscribers");
  assert.ok(visRenders > visBeforeVis);

  // 4. Instant 120Hz burst: rapid D-pad navigation fires dirty() immediately on every move.
  const actionBtn = document.querySelectorAll("button").find(b => b.getAttribute("role") !== "switch");
  const rows = [readOnlyRow, document.querySelector("[role=switch]"), actionBtn];
  rows[0].position = [0, 0];
  rows[1].position = [0, 50];
  rows[2].position = [0, 100];
  const offscreen = node => { node.focus = () => {}; };
  rows.forEach(offscreen);
  const burstDirtyBefore = dirty();
  key("down");
  assert.equal(document.querySelector("[data-decky-focus]"), rows[1]);
  key("down");
  assert.equal(document.querySelector("[data-decky-focus]"), rows[2]);
  key("up");
  assert.equal(document.querySelector("[data-decky-focus]"), rows[1]);
  assert.equal(dirty(), burstDirtyBefore + 3, "every real D-pad move must mark dirty immediately with 0 throttle");
});

test("suppressed showModal and showContextMenu in read-only or hidden state return safe no-op handles", t => {
  {
    const {api, h, document} = setup(t, {readOnly: true});
    const modal = api.showModal(h(api.ConfirmModal, {strTitle: "只读提示"}));
    assert.equal(typeof modal?.Close, "function");
    assert.equal(typeof modal?.Update, "function");
    assert.equal(modal.Close(), false);
    assert.doesNotThrow(() => modal.Update(h(api.ConfirmModal, {strTitle: "更新"})));
    assert.equal(document.querySelector("[role=dialog]"), null);
  }
  {
    const {api, h, document, show} = setup(t);
    show(false);
    const modal = api.showModal(h(api.ModalRoot, null, h(api.DialogBody, null, "隐藏弹窗")));
    const menu = api.showContextMenu(h(api.Menu, null, h(api.MenuItem, null, "菜单项")));
    const invalid = api.showModal(null);
    for (const handle of [modal, menu, invalid]) {
      assert.equal(typeof handle?.Close, "function");
      assert.equal(typeof handle?.Update, "function");
      assert.equal(handle.Close(), false);
      assert.doesNotThrow(() => handle.Update(h(api.ModalRoot, null)));
    }
    assert.equal(document.querySelector("[role=dialog]"), null);
  }
});

test("ConfirmModal with bAlertDialog renders a single OK button and closes safely on B without running onOK", async t => {
  const {api, h, mount, active, key, cancel, document} = setup(t);
  let okCount = 0, cancelCount = 0, closedCount = 0;
  const open = () => api.showModal(h(api.ConfirmModal, {
    strTitle: "配置已保存",
    strDescription: "将在下次启动生效",
    strOKButtonText: "知道了",
    bAlertDialog: true,
    onOK: () => { okCount++; },
    onCancel: () => { cancelCount++; },
  }), null, {fnOnClose: () => { closedCount++; }});
  mount(h(api.DialogButton, {onClick: open}, "入口"));
  const opener = active();

  // Open alert dialog: only the single OK button should be rendered.
  key("accept");
  const dialog = document.querySelector("[role=dialog]");
  assert.ok(dialog);
  const dialogButtons = dialog.querySelectorAll("button");
  assert.equal(dialogButtons.length, 1);
  assert.equal(dialogButtons[0].textContent, "知道了");
  assert.equal(active(), dialogButtons[0]);

  // Pressing B closes safely without invoking onOK.
  assert.equal(cancel(), true);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(okCount, 0);
  assert.equal(cancelCount, 1);
  assert.equal(closedCount, 1);
  assert.equal(document.querySelector("[role=dialog]"), null);
  assert.equal(active(), opener);

  // Reopen and confirm via OK button.
  key("accept");
  assert.equal(document.querySelector("[role=dialog]").querySelectorAll("button").length, 1);
  key("accept");
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(okCount, 1);
  assert.equal(cancelCount, 1);
  assert.equal(closedCount, 2);
  assert.equal(document.querySelector("[role=dialog]"), null);
  assert.equal(active(), opener);
});

test("ModalRoot falls back to custom closeModal on B when onCancel is omitted and prefers onCancel when provided", async t => {
  const {api, h, mount, active, key, cancel, document} = setup(t);
  const events = [];

  // 1. Wrapper passes custom closeModal without onCancel.
  function WrappedModal({closeModal}) {
    const customClose = () => {
      events.push("wrapped-close");
      closeModal();
    };
    return h(api.ModalRoot, {closeModal: customClose},
      h(api.DialogButton, null, "确定"));
  }
  mount(h(api.DialogButton, {onClick: () => api.showModal(h(WrappedModal))}, "打开包装"));
  const opener = active();
  key("accept");
  assert.ok(document.querySelector("[role=dialog]"));
  assert.equal(cancel(), true);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(events, ["wrapped-close"]);
  assert.equal(document.querySelector("[role=dialog]"), null);
  assert.equal(active(), opener);

  // 2. Direct ModalRoot with explicit closeModal and no onCancel preserves custom closeModal.
  let handle;
  const openDirect = () => {
    handle = api.showModal(h(api.ModalRoot, {
      closeModal: () => {
        events.push("direct-close");
        handle.Close();
      },
    }, h(api.DialogButton, null, "直接按钮")));
  };
  mount(h(api.DialogButton, {onClick: openDirect}, "打开直接"));
  key("accept");
  assert.equal(cancel(), true);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(events, ["wrapped-close", "direct-close"]);
  assert.equal(document.querySelector("[role=dialog]"), null);

  // 3. When both onCancel and closeModal are provided, onCancel wins.
  function WithBoth({closeModal}) {
    return h(api.ModalRoot, {
      onCancel: () => {
        events.push("explicit-cancel");
        closeModal();
      },
      closeModal: () => {
        events.push("fallback-close");
        closeModal();
      },
    }, h(api.DialogButton, null, "双回调"));
  }
  mount(h(api.DialogButton, {onClick: () => api.showModal(h(WithBoth))}, "打开双回调"));
  key("accept");
  assert.equal(cancel(), true);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(events, ["wrapped-close", "direct-close", "explicit-cancel"]);
  assert.equal(document.querySelector("[role=dialog]"), null);
});
