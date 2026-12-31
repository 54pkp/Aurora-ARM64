// node --test host.test.mjs
// Verify host.jsx fetchNoCors Response wrapper and storage_sync dual-key payloads.
import {test} from "node:test";
import assert from "node:assert/strict";
import {fileURLToPath} from "node:url";
import {Script} from "node:vm";
import {createRequire} from "node:module";
import {delimiter} from "node:path";

// Isolated worktrees may share an existing locked node_modules via NODE_PATH.
const esbuild = createRequire(import.meta.url)("esbuild");
const nodePaths = process.env.NODE_PATH?.split(delimiter).filter(Boolean);
const build = options => esbuild.build({...options, nodePaths});
const buildSync = options => esbuild.buildSync({...options, nodePaths});

const decky = fileURLToPath(new URL(".", import.meta.url));
const hostScript = new Script(buildSync({
  absWorkingDir: decky, entryPoints: ["host.jsx"], bundle: true, write: false,
  platform: "browser", jsx: "automatic", loader: {".css": "text"}, target: "safari17",
  supported: {"dynamic-import": false}, define: {"process.env.NODE_ENV": '"production"'},
}).outputFiles[0].text, {filename: "host-bridge-fixture.js"});

const settle = () => new Promise(resolve => setImmediate(resolve));

class FakeElement {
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
    this.children.splice(this.children.indexOf(child), 1);
    child.parentNode = null;
  }
  remove() {
    this.parentNode?.removeChild(this);
  }
  get id() { return this.getAttribute("id") ?? ""; }
  set id(v) { this.setAttribute("id", v); }
  get className() { return this.getAttribute("class") ?? ""; }
  set className(v) { this.setAttribute("class", v); }
  get tabIndex() { return Number(this.getAttribute("tabindex") ?? -1); }
  set tabIndex(i) { this.setAttribute("tabindex", i); }
  setAttribute(k, v) { this.attrs.set(k, String(v)); }
  removeAttribute(k) { this.attrs.delete(k); }
  getAttribute(k) { return this.attrs.get(k) ?? null; }
  hasAttribute(k) { return this.attrs.has(k); }
  matches(sel) {
    if (!sel) return false;
    return sel.split(",").some(part => {
      const s = part.trim();
      if (s.startsWith("#")) return this.id === s.slice(1);
      const [tagPart, ...classes] = s.split(".");
      if (tagPart && this.tagName.toLowerCase() !== tagPart.toLowerCase()) return false;
      const own = this.className.split(/\s+/);
      return classes.every(c => own.includes(c));
    });
  }
  closest(sel) {
    for (let el = this; el; el = el.parentNode) {
      if (el.nodeType === 1 && el.matches?.(sel)) return el;
    }
    return null;
  }
  querySelectorAll(sel) {
    const out = [];
    const visit = node => {
      for (const child of node.children) {
        if (child.nodeType === 1) {
          if (child.matches(sel)) out.push(child);
          visit(child);
        }
      }
    };
    visit(this);
    return out;
  }
  querySelector(sel) { return this.querySelectorAll(sel)[0] ?? null; }
  getClientRects() { return this.isConnected ? [{left: 0, top: 0, right: 100, bottom: 32, width: 100, height: 32}] : []; }
  scrollIntoView() {}
  addEventListener(type, cb) {
    if (!this.listeners.has(type)) this.listeners.set(type, new Set());
    this.listeners.get(type).add(cb);
  }
  removeEventListener(type, cb) {
    this.listeners.get(type)?.delete(cb);
  }
  dispatchEvent(event) {
    const evt = event && typeof event === "object" ? event : {type: String(event)};
    evt.target ??= this;
    evt.currentTarget = this;
    evt.preventDefault ??= () => { evt.defaultPrevented = true; };
    for (const cb of [...(this.listeners.get(evt.type) ?? [])]) cb.call(this, evt);
    if (evt.bubbles && this.parentNode) this.parentNode.dispatchEvent(evt);
    return !evt.defaultPrevented;
  }
  click() {
    this.dispatchEvent({type: "click", bubbles: true, cancelable: true});
  }
  focus() {}
}

class FakeStorage {
  #map = new Map();
  getItem(k) { return this.#map.has(String(k)) ? this.#map.get(String(k)) : null; }
  setItem(k, v) { this.#map.set(String(k), String(v)); }
  removeItem(k) { this.#map.delete(String(k)); }
  clear() { this.#map.clear(); }
  get length() { return this.#map.size; }
}

async function bootHost(t, {
  storage = null,
  exposeHeaders = true,
  pluginFactory = null,
  bootExtra = {},
  script = hostScript,
  customSetTimeout = null,
  customClearTimeout = null,
  hostToken = null,
} = {}) {
  const document = new FakeElement("#document");
  document.nodeType = 9;
  document.createElement = name => new FakeElement(name, document);
  document.createElementNS = (ns, name) => Object.assign(new FakeElement(name, document), {namespaceURI: ns});
  document.createTextNode = value => Object.assign(document.createElement("#text"), {nodeValue: value});
  document.head = document.createElement("head");
  document.body = document.activeElement = document.createElement("body");
  document.appendChild(document.head);
  document.appendChild(document.body);
  const rootEl = document.body.appendChild(document.createElement("main"));
  rootEl.id = "root";
  document.getElementById = id => document.querySelector("#" + id);

  const localStorage = new FakeStorage();
  const packets = [];
  const URLCtor = class extends URL {
    static createObjectURL() { return "fixture:host"; }
    static revokeObjectURL() {}
  };
  const env = {
    console, queueMicrotask,
    setTimeout: customSetTimeout ?? setTimeout,
    clearTimeout: customClearTimeout ?? clearTimeout,
    setImmediate, performance,
    AbortController, EventTarget, URL: URLCtor, Blob: class {},
    CustomEvent: class { constructor(type, init = {}) { this.type = type; Object.assign(this, init); } },
    FocusEvent: class { constructor(type, init = {}) { this.type = type; Object.assign(this, init); } },
    Event: class { constructor(type, init = {}) { this.type = type; Object.assign(this, init); } },
    PointerEvent: class { constructor(type, init = {}) { this.type = type; Object.assign(this, init); } },
    MouseEvent: class { constructor(type, init = {}) { this.type = type; Object.assign(this, init); } },
    HTMLInputElement: class {}, HTMLTextAreaElement: class {}, HTMLIFrameElement: class {},
    getComputedStyle: () => ({visibility: "visible"}),
    addEventListener() {}, removeEventListener() {},
    localStorage,
    MutationObserver: class { observe() {} disconnect() {} takeRecords() { return []; } },
    require(id) {
      assert.equal(id, "fixture:host");
      return pluginFactory ? pluginFactory(env) : (() => ({content: "ok"}));
    },
    webkit: {messageHandlers: {aurora: {postMessage: raw => packets.push(JSON.parse(raw))}}},
  };
  if (exposeHeaders) env.Headers = Headers;
  env.window = env;
  env.document = document;
  env.navigator = {userAgent: "Host fixture"};
  document.defaultView = env;
  if (hostToken !== null) env.__AURORA_HOST_TOKEN = hostToken;

  script.runInNewContext(env);
  const bridge = env.AuroraDecky;
  t.after(() => bridge.dispose());
  await bridge.boot({name: "fixture", source: "", language: "english", storage, ...bootExtra});
  await settle();
  const api = env.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit.connect(2, bootExtra.name ?? "fixture");
  return {
    bridge, api, env, document, rootEl, localStorage, packets,
    sent: type => packets.filter(p => p.type === type),
  };
}

// The archived Turnip page attempts API 2, then API 1 with the Armada
// identity. An installed target must not acquire a new identity via connect.
test("Turnip foreign connect stays bound to the active Decky plugin", async t => {
  const source = "LSFG-VK + SGSR";
  const target = "Armada Control";
  const {env, sent} = await bootHost(t, {
    bootExtra: {name: source, plugins: [{name: source}, {name: target}]},
  });
  const loader = env.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit;
  for (const version of [2, 1]) {
    assert.equal(loader.connect(version, source)._version, version);
    assert.throws(() => loader.connect(version, target), {message: "Decky module identity mismatch"});
  }
  assert.deepEqual(sent("call"), []);
  assert.deepEqual(sent("service"), []);
});

test("fetchNoCors wraps host service JSON into a Web Response-compatible object", async t => {
  for (const exposeHeaders of [true, false]) {
    const {bridge, api, sent} = await bootHost(t, {exposeHeaders});
    const pending = api.fetchNoCors("https://example.test/api/v1", {
      method: "post",
      headers: exposeHeaders ? new Headers({"X-Test": "1"}) : {"X-Test": "1"},
      body: '{"hello":"world"}',
    });
    const req = sent("service").at(-1);
    assert.equal(req.method, "fetch_no_cors");
    assert.deepEqual(req.args, {
      url: "https://example.test/api/v1",
      method: "POST",
      headers: exposeHeaders ? {"x-test": "1"} : {"X-Test": "1"},
      body: '{"hello":"world"}',
    });
    bridge.reply({
      id: req.id,
      result: {
        status: 200,
        headers: {"Content-Type": "application/json", "X-Custom": "ok"},
        body: '{"ok":true,"n":42}',
      },
    });
    const resp = await pending;
    assert.equal(resp.ok, true);
    assert.equal(resp.status, 200);
    assert.equal(resp.url, "https://example.test/api/v1");
    assert.equal(resp.headers.get("content-type"), "application/json");
    assert.equal(resp.headers.get("X-Custom"), "ok");
    assert.equal(resp.headers.has("x-custom"), true);
    assert.equal(resp.headers.get("missing"), null);
    assert.equal(await resp.text(), '{"ok":true,"n":42}');
    assert.deepEqual({...await resp.json()}, {ok: true, n: 42});
    const cloned = resp.clone();
    assert.equal(cloned.status, 200);
    assert.deepEqual({...await cloned.json()}, {ok: true, n: 42});

    const errPending = api.fetchNoCors("https://example.test/missing");
    const errReq = sent("service").at(-1);
    bridge.reply({
      id: errReq.id,
      result: {status: 404, headers: {"Content-Type": "text/plain"}, body: "not found"},
    });
    const errResp = await errPending;
    assert.equal(errResp.ok, false);
    assert.equal(errResp.status, 404);
    assert.equal(await errResp.text(), "not found");
    await assert.rejects(() => errResp.json(), {name: "SyntaxError"});
  }
});

test("fetchNoCors rejects invalid URLs and unsupported protocols before messaging host", async t => {
  const {api, sent} = await bootHost(t);
  await assert.rejects(() => api.fetchNoCors("not a url"), /Invalid URL/);
  await assert.rejects(() => api.fetchNoCors("file:///etc/passwd"), /Unsupported protocol/);
  await assert.rejects(() => api.fetchNoCors("javascript:alert(1)"), /Unsupported protocol/);
  assert.equal(sent("service").length, 0);
});

test("storage_sync hydrates initial entries and emits identical val and value fields", async t => {
  const {bridge, localStorage, sent} = await bootHost(t, {
    storage: {bootKey: "bootVal", ignoredNonString: 123},
  });
  assert.equal(localStorage.getItem("bootKey"), "bootVal");
  assert.equal(localStorage.getItem("ignoredNonString"), null);
  assert.equal(sent("storage_sync").length, 0);

  localStorage.setItem("clash_profile", "alpha");
  const key512 = "k".repeat(512);
  localStorage.setItem(key512, "max-key");
  localStorage.setItem("k".repeat(513), "too-long-key");
  localStorage.removeItem("clash_profile");
  localStorage.clear();

  assert.deepEqual(sent("storage_sync"), [
    {type: "storage_sync", action: "storage_sync", op: "set", key: "clash_profile", val: "alpha", value: "alpha"},
    {type: "storage_sync", action: "storage_sync", op: "set", key: key512, val: "max-key", value: "max-key"},
    {type: "storage_sync", action: "storage_sync", op: "remove", key: "clash_profile", val: null, value: null},
    {type: "storage_sync", action: "storage_sync", op: "clear", key: null, val: null, value: null},
  ]);

  bridge.dispose();
  localStorage.setItem("after_dispose", "nope");
  assert.equal(sent("storage_sync").length, 4);
});

test("DKY-01 openFilePicker and openFilePickerV2 use exact 9-arg positional order and RegExp filter serialization", async t => {
  const {bridge, api, sent} = await bootHost(t);

  // 4-arg call: openFilePicker(0, "/home/deck", true, true) MUST set includeFolders: true
  const p1 = api.openFilePicker(0, "/home/deck", true, true);
  const req1 = sent("service").at(-1);
  assert.equal(req1.method, "open_file_picker");
  assert.deepEqual(req1.args, {
    selectionType: 0,
    startPath: "/home/deck",
    includeFiles: true,
    includeFolders: true,
    defaultHidden: false,
    allowAllFiles: true,
  });
  bridge.reply({id: req1.id, result: {path: "/home/deck/config.yaml", realpath: "/home/deck/config.yaml"}});
  assert.deepEqual({...await p1}, {path: "/home/deck/config.yaml", realpath: "/home/deck/config.yaml"});

  // Full 9-arg call with RegExp filter
  const p2 = api.openFilePicker(1, "/home/deck/docs", false, true, /\.ya?ml$/i, ["yaml", "yml", 42], true, false, 3);
  const req2 = sent("service").at(-1);
  assert.deepEqual(req2.args, {
    selectionType: 1,
    startPath: "/home/deck/docs",
    includeFiles: false,
    includeFolders: true,
    fileRegex: "\\.ya?ml$",
    validFileExtensions: ["yaml", "yml"],
    defaultHidden: true,
    allowAllFiles: false,
    max: 3,
  });
  bridge.reply({id: req2.id, result: {path: "/home/deck/docs"}});
  await p2;

  // openFilePickerV2 aligns identically with openFilePicker
  const p3 = api.openFilePickerV2(0, "/home/deck", true, true, "^clash.*", ["json"], true, false, 2);
  const req3 = sent("service").at(-1);
  assert.deepEqual(req3.args, {
    selectionType: 0,
    startPath: "/home/deck",
    includeFiles: true,
    includeFolders: true,
    fileRegex: "^clash.*",
    validFileExtensions: ["json"],
    defaultHidden: true,
    allowAllFiles: false,
    max: 2,
  });
  bridge.reply({id: req3.id, result: {path: "/home/deck/clash.json"}});
  await p3;
});

test("DKY-03 renders plugin.title fallback and prefers plugin.titleView when present", async t => {
  const first = await bootHost(t, {
    pluginFactory: env => () => ({
      title: env.React.createElement("span", {className: "legacy-title"}, "Legacy Title"),
      content: env.React.createElement("div", null, "Body"),
    }),
  });
  const titleEl1 = first.rootEl.querySelector(".plugin-title-view");
  assert.ok(titleEl1, "plugin.title should render in .plugin-title-view when titleView is absent");
  assert.equal(titleEl1.textContent, "Legacy Title");

  const second = await bootHost(t, {
    pluginFactory: env => () => ({
      title: "Fallback Title",
      titleView: env.React.createElement("span", {className: "custom-title"}, "TitleView Wins"),
      content: env.React.createElement("div", null, "Body"),
    }),
  });
  const titleEl2 = second.rootEl.querySelector(".plugin-title-view");
  assert.ok(titleEl2);
  assert.equal(titleEl2.textContent, "TitleView Wins");
});

test("DKY-03 sub-route navigation within same prefix preserves React state without remounting Boundary", async t => {
  let mounts = 0;
  let otherMounts = 0;
  const {env, rootEl} = await bootHost(t, {
    pluginFactory: env => api => {
      const {React} = env;
      function ClashPage() {
        const [count] = React.useState(() => ++mounts);
        return React.createElement("div", {className: "clash-page"}, `mount=${count} path=${env.Router.currentPath}`);
      }
      function OtherPage() {
        const [count] = React.useState(() => ++otherMounts);
        return React.createElement("div", {className: "other-page"}, `other=${count}`);
      }
      api.routerHook.addRoute("/decky-clash", ClashPage);
      api.routerHook.addRoute("/other", OtherPage);
      return {content: React.createElement("div", null, "Quick Panel")};
    },
  });

  env.Router.Navigate("/decky-clash/manage");
  assert.equal(mounts, 1);
  assert.equal(rootEl.querySelector(".clash-page")?.textContent, "mount=1 path=/decky-clash/manage");

  env.Router.Navigate("/decky-clash/upgrade");
  assert.equal(mounts, 1, "switching sub-routes under the same registered prefix must NOT remount Boundary");
  assert.equal(rootEl.querySelector(".clash-page")?.textContent, "mount=1 path=/decky-clash/upgrade");

  env.Router.Navigate("/other");
  assert.equal(otherMounts, 1, "switching to a different registered route mounts cleanly");
  assert.equal(rootEl.querySelector(".other-page")?.textContent, "other=1");
});

test("DKY-03 interactive JSX toaster.toast supports ReactNode title/body/icon, duration clamp, dismiss, click and gamepad accept", async t => {
  const scheduled = [];
  const {api, env, rootEl} = await bootHost(t, {
    customSetTimeout(fn, ms) {
      if (typeof ms === "number" && ms >= 500) {
        scheduled.push({fn, ms});
        return {unref() {}};
      }
      return setTimeout(fn, ms);
    },
    customClearTimeout(id) {
      if (id && typeof id.unref === "function") return;
      clearTimeout(id);
    },
  });

  // ReactNode title/body/icon + duration clamp below 1000ms
  const handle = api.toaster.toast({
    title: env.React.createElement("strong", null, "Update"),
    body: env.React.createElement("em", null, "Ready"),
    icon: env.React.createElement("span", {className: "toast-ico"}, "★"),
    duration: 250,
  });
  await settle();
  const toastEl = rootEl.querySelector(".aurora-toast");
  assert.ok(toastEl, "toast should render inside React tree");
  assert.equal(toastEl.tagName, "DIV");
  assert.equal(toastEl.querySelector(".toast-ico")?.textContent, "★");
  assert.equal(toastEl.querySelector(".aurora-toast-title")?.textContent, "Update");
  assert.equal(toastEl.querySelector(".aurora-toast-body")?.textContent, "Ready");
  assert.equal(scheduled.at(-1).ms, 1000, "duration below 1000ms must clamp to 1000ms");

  handle.dismiss();
  await settle();
  assert.equal(rootEl.querySelector(".aurora-toast"), null, "dismiss() must hide toast immediately");

  // Interactive onClick toast + duration clamp above 15000ms + gamepad accept
  let clicked = 0;
  api.toaster.toast({
    title: "Clickable",
    body: "Press A",
    duration: 90000,
    onClick: () => { clicked++; },
  });
  await settle();
  assert.equal(scheduled.at(-1).ms, 15000, "duration above 15000ms must clamp to 15000ms");
  const btn = rootEl.querySelector("button.aurora-toast-interactive");
  assert.ok(btn, "onClick toast must render as an interactive button");
  btn.dispatchEvent(new env.CustomEvent("aurora-gamepad", {detail: {key: "accept"}, cancelable: true}));
  await settle();
  assert.equal(clicked, 1, "gamepad accept must invoke toast onClick");
  assert.equal(rootEl.querySelector(".aurora-toast"), null, "activating toast must dismiss it");
});

test("DKY-04 exposes frozen DeckyPluginLoader.deckyState and allowlisted DeckyBackend.call routes", async t => {
  const {bridge, env, sent} = await bootHost(t, {
    bootExtra: {plugins: [{name: "fixture", version: "1.0.0"}, {name: "other", version: "2.0.0"}]},
  });

  const state = env.DeckyPluginLoader.deckyState;
  assert.ok(state, "DeckyPluginLoader.deckyState must exist");
  assert.ok(Object.isFrozen(state), "deckyState must be frozen/read-only");
  assert.equal(state.activePlugin, "fixture");
  assert.equal(state.plugins.length, 2);
  assert.equal(typeof state.setActivePlugin, "function");
  state.setActivePlugin("other");
  assert.equal(state.activePlugin, "fixture", "setActivePlugin is a safe read-only no-op");

  for (const route of [
    "loader/get_plugins",
    "utilities/get_user_info",
    "loader/reload_plugin",
  ]) {
    const pending = env.DeckyBackend.call(route, "arg1", 2);
    const req = sent("service").at(-1);
    assert.equal(req.method, "decky_backend_call");
    assert.deepEqual(req.args, {route, args: ["arg1", 2]});
    bridge.reply({id: req.id, result: {ok: true, route}});
    assert.deepEqual({...await pending}, {ok: true, route});
  }

  const beforeDenied = sent("service").length;
  for (const route of [
    "utilities/install_plugin",
    "utilities/install_plugins",
    "utilities/confirm_plugin_install",
    "utilities/cancel_plugin_install",
  ]) {
    await assert.rejects(() => env.DeckyBackend.call(route, "fixture"), /not available/);
  }
  await assert.rejects(() => env.DeckyBackend.call("utilities/execute_shell", "rm -rf /"), /not available/);
  await assert.rejects(() => env.DeckyBackend.call("loader/uninstall_plugin", "fixture"), /not available/);
  assert.equal(sent("service").length, beforeDenied, "non-allowlisted routes must never message host");
});

test("DKY-06 applies bounded themeCss into #aurora-theme on boot and live update", async t => {
  const {bridge, document} = await bootHost(t, {
    bootExtra: {themeCss: ":root{--decky-accent:#ff00aa;}"},
  });
  const styleEl = document.getElementById("aurora-theme");
  assert.ok(styleEl, "#aurora-theme style element must be created on boot");
  assert.equal(styleEl.tagName, "STYLE");
  assert.equal(styleEl.textContent, ":root{--decky-accent:#ff00aa;}");

  bridge.update({themeCss: ":root{--decky-accent:#00ffaa;}"});
  assert.equal(document.querySelectorAll("#aurora-theme").length, 1, "must reuse existing #aurora-theme element");
  assert.equal(styleEl.textContent, ":root{--decky-accent:#00ffaa;}");

  const huge = "a".repeat(40000);
  bridge.update({themeCss: huge});
  assert.equal(styleEl.textContent.length, 32768, "themeCss must be bounded to 32768 chars");

  bridge.update({themeCss: 12345});
  assert.equal(styleEl.textContent.length, 32768, "non-string themeCss must be ignored");
});

test("DKY-06 style.css uses rem font sizes and scales cleanly across 100%/125%/150%/100% in zh/en pages", async t => {
  const makeThemeCss = pct => {
    const scale = (pct / 100).toFixed(2);
    return `:root { --aurora-ui-scale-pct: ${pct}%; --aurora-ui-scale: ${scale}; }\n`
      + `html { font-size: ${pct}%; }\n`
      + "body { font-size: inherit; }\n";
  };

  const expectedRemRules = [
    {
      name: "root containers",
      selector: ".plugin-content, .dfl-layer, #toast, .aurora-toast, #root > [role=alert]",
      declPattern: /\bfont:\s*([0-9.]+)rem\/1\.42\b/,
      rem: 1,
    },
    {
      name: "hints",
      selector: ":is(.plugin-content, .dfl-layer) :where(.dfl-hints)",
      declPattern: /\bfont-size:\s*([0-9.]+)rem\b/,
      rem: 0.875,
    },
    {
      name: "section title",
      selector: ":is(.plugin-content, .dfl-layer) :where(.dfl-section-title)",
      declPattern: /\bfont-size:\s*([0-9.]+)rem\b/,
      rem: 1,
    },
    {
      name: "header",
      selector: ":is(.plugin-content, .dfl-layer) :where(.dfl-header)",
      declPattern: /\bfont-size:\s*([0-9.]+)rem\b/,
      rem: 1.3125,
    },
    {
      name: "description",
      selector: ":is(.plugin-content, .dfl-layer) :where(.dfl-description)",
      declPattern: /\bfont-size:\s*([0-9.]+)rem\b/,
      rem: 0.9375,
    },
    {
      name: "slider notches",
      selector: ":is(.plugin-content, .dfl-layer) :where(.dfl-notches)",
      declPattern: /\bfont-size:\s*([0-9.]+)rem\b/,
      rem: 0.875,
    },
    {
      name: "toast body",
      selector: ".aurora-toast :where(.aurora-toast-body)",
      declPattern: /\bfont-size:\s*([0-9.]+)rem\b/,
      rem: 0.9375,
    },
  ];

  const extractRuleBody = (css, selector) => {
    const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const match = css.match(new RegExp(`(?:^|\\n)${escaped}\\s*\\{([^}]*)\\}`));
    assert.ok(match, `missing CSS rule block for selector: ${selector}`);
    return match[1];
  };

  const locales = [
    {
      language: "schinese",
      sectionTitle: "显示与无障碍",
      label: "界面文字缩放",
      description: "调整全局字体缩放比例时，插件正文、描述、弹窗与提示应同步缩放并保持自动换行。",
      button: "打开校准弹窗",
      modalHeader: "缩放预览弹窗",
      toastTitle: "文字缩放已更新",
      toastBody: "当前插件面板与提示已同步缩放",
    },
    {
      language: "english",
      sectionTitle: "Display & Accessibility",
      label: "UI Text Scale",
      description: "Plugin body copy, descriptions, modals, and toasts must scale together with overflow wrapping.",
      button: "Open Preview Modal",
      modalHeader: "Scale Preview Modal",
      toastTitle: "Text Scale Updated",
      toastBody: "Active plugin panel and toast scaled together",
    },
  ];

  for (const locale of locales) {
    await t.test(`scale chain (${locale.language})`, async st => {
      const {bridge, api, document, rootEl} = await bootHost(st, {
        bootExtra: {
          language: locale.language,
          themeCss: makeThemeCss(100),
        },
        pluginFactory: env => () => ({
          content: env.SP_REACT.createElement(
            env.DFL.PanelSection,
            {title: locale.sectionTitle},
            env.SP_REACT.createElement(
              env.DFL.ButtonItem,
              {
                label: locale.label,
                description: locale.description,
                onClick: () => env.DFL.showModal(
                  env.SP_REACT.createElement(
                    env.DFL.ModalRoot,
                    null,
                    env.SP_REACT.createElement(env.DFL.DialogHeader, null, locale.modalHeader),
                    env.SP_REACT.createElement(env.DFL.DialogBody, null, locale.description),
                  ),
                ),
              },
              locale.button,
            ),
          ),
        }),
      });

      const styleNodes = document.head.querySelectorAll("style");
      assert.equal(styleNodes.length, 2, "head must contain base style.css followed by #aurora-theme");
      const baseCss = styleNodes[0].textContent;
      const themeStyle = styleNodes[1];
      assert.equal(themeStyle.id, "aurora-theme");

      // No hardcoded px font/font-size declarations anywhere in host style.css.
      assert.equal(
        /\bfont(?:-size)?\s*:[^;]*\b\d+(?:\.\d+)?px\b/i.test(baseCss),
        false,
        "style.css must not hardcode px font sizes",
      );

      // Verify all 7 typography rules use exact rem values and preserve wrap/scroll layout.
      const parsedRems = new Map();
      for (const rule of expectedRemRules) {
        const body = extractRuleBody(baseCss, rule.selector);
        assert.equal(/\bfont(?:-size)?\s*:[^;]*\b\d+(?:\.\d+)?px\b/i.test(body), false, `${rule.name} must not use px`);
        const match = body.match(rule.declPattern);
        assert.ok(match, `${rule.name} must declare rem font size`);
        const remValue = Number(match[1]);
        assert.equal(remValue, rule.rem, `${rule.name} rem value mismatch`);
        parsedRems.set(rule.name, remValue);
      }

      const rootRuleBody = extractRuleBody(baseCss, expectedRemRules[0].selector);
      assert.match(rootRuleBody, /\boverflow-wrap:\s*anywhere\b/);
      assert.match(extractRuleBody(baseCss, ":is(.plugin-content, .dfl-layer) :where(.dfl-button, .dfl-input)"), /\bfont:\s*inherit\b/);
      assert.match(extractRuleBody(baseCss, ".aurora-toast-clickable"), /\bfont:\s*inherit\b/);
      assert.match(extractRuleBody(baseCss, ".plugin-content"), /\boverflow:\s*hidden auto\b/);
      assert.match(extractRuleBody(baseCss, ".dfl-layer .dfl-card"), /\boverflow:\s*hidden auto\b/);

      // Render modal (.dfl-layer/.dfl-header) and toast (.aurora-toast/.aurora-toast-body) in active DOM.
      const openBtn = rootEl.querySelector("button.dfl-button");
      assert.ok(openBtn, "plugin button must render");
      openBtn.click();
      api.toaster.toast({title: locale.toastTitle, body: locale.toastBody, duration: 5000});
      await settle();

      assert.ok(rootEl.querySelector(".plugin-content"), "plugin container must be mounted");
      assert.ok(rootEl.querySelector(".dfl-section-title")?.textContent.includes(locale.sectionTitle));
      assert.ok(rootEl.querySelector(".dfl-description")?.textContent.includes(locale.description));
      assert.ok(document.querySelector(".dfl-layer")?.querySelector(".dfl-header")?.textContent.includes(locale.modalHeader));
      assert.ok(rootEl.querySelector(".aurora-toast")?.querySelector(".aurora-toast-body")?.textContent.includes(locale.toastBody));

      // Drive root html font-size across 100% -> 125% -> 150% -> 100% and check effective px sizes.
      for (const pct of [100, 125, 150, 100]) {
        bridge.update({themeCss: makeThemeCss(pct)});
        assert.equal(document.querySelectorAll("#aurora-theme").length, 1);
        const htmlFontMatch = themeStyle.textContent.match(/html\s*\{\s*font-size:\s*(\d+)%;\s*\}/);
        assert.ok(htmlFontMatch, `themeCss must set html font-size for ${pct}%`);
        const activePct = Number(htmlFontMatch[1]);
        assert.equal(activePct, pct);

        const rootPx = 16 * (activePct / 100);
        const expectedPx = {
          "root containers": 16 * (pct / 100),
          "hints": 14 * (pct / 100),
          "section title": 16 * (pct / 100),
          "header": 21 * (pct / 100),
          "description": 15 * (pct / 100),
          "slider notches": 14 * (pct / 100),
          "toast body": 15 * (pct / 100),
        };
        for (const [name, rem] of parsedRems.entries()) {
          assert.equal(rootPx * rem, expectedPx[name], `${name} computed px at ${pct}%`);
        }
      }
    });
  }
});

test("DKY-02 wires installLoopbackFetch, forwards http_chunk/http_close bridge frames, and disposes cleanly", async t => {
  const mockTransportPlugin = {
    name: "mock-loopback-transport",
    setup(build) {
      build.onResolve({filter: /^\.\/transport\.js$/}, () => ({path: "mock-transport", namespace: "mock"}));
      build.onLoad({filter: /.*/, namespace: "mock"}, () => ({
        contents: `
          export function installTransport(global, warn, localBridge) {
            global.__wsReceived = [];
            return {
              receive(data) { global.__wsReceived.push(data); },
              dispose() { global.__wsDisposed = true; },
            };
          }
          export function installLoopbackFetch(global, opts) {
            global.__loopbackOpts = opts;
            global.__httpFrames = [];
            global.__httpDisposed = false;
            return {
              handleBridge(data) { global.__httpFrames.push(data); },
              dispose() { global.__httpDisposed = true; },
            };
          }
        `,
        loader: "js",
      }));
    },
  };
  const mockedScript = new Script((await build({
    absWorkingDir: decky, entryPoints: ["host.jsx"], bundle: true, write: false,
    platform: "browser", jsx: "automatic", loader: {".css": "text"}, target: "safari17",
    supported: {"dynamic-import": false}, define: {"process.env.NODE_ENV": '"production"'},
    plugins: [mockTransportPlugin],
  })).outputFiles[0].text, {filename: "host-loopback-fixture.js"});

  const {bridge, env, sent} = await bootHost(t, {script: mockedScript});
  assert.equal(typeof env.__loopbackOpts?.request, "function");
  assert.equal(typeof env.__loopbackOpts?.warn, "function");

  bridge.bridge({kind: "http_chunk", id: 7, data: '{"ok":true}\n'});
  bridge.bridge({kind: "http_close", id: 7});
  bridge.bridge({id: 1, event: "message", data: "ws-msg"});

  assert.deepEqual([...env.__httpFrames], [
    {kind: "http_chunk", id: 7, data: '{"ok":true}\n'},
    {kind: "http_close", id: 7},
  ]);
  assert.deepEqual([...env.__wsReceived], [{id: 1, event: "message", data: "ws-msg"}]);

  env.__loopbackOpts.warn();
  assert.equal(sent("warning").at(-1)?.code, "loopback_fetch_unavailable");

  bridge.dispose();
  assert.equal(env.__httpDisposed, true, "dispose() must call httpFetch.dispose()");
  assert.equal(env.__wsDisposed, true, "dispose() must call transport.dispose()");
});

test("B2 legacy API v0 kwargs route with legacy:true while API v2 keeps positional arrays", async t => {
  let capturedServerApi = null;
  const {bridge, api, env, sent} = await bootHost(t, {
    pluginFactory: () => serverAPI => {
      capturedServerApi = serverAPI;
      return {content: "ok"};
    },
  });

  // Legacy v0 callPluginMethod / callServerMethod send legacy: true + object args
  const pLegacy1 = capturedServerApi.callPluginMethod("set_profile", {name: "balanced", tdp: 15});
  const reqLegacy1 = sent("call").at(-1);
  assert.equal(reqLegacy1.method, "set_profile");
  assert.equal(reqLegacy1.legacy, true);
  assert.deepEqual(reqLegacy1.args, {name: "balanced", tdp: 15});
  bridge.reply({id: reqLegacy1.id, result: {ok: true}});
  assert.deepEqual({...await pLegacy1}, {ok: true});

  const pLegacy2 = env.DeckyPluginLoader.callServerMethod("get_state", {verbose: true});
  const reqLegacy2 = sent("call").at(-1);
  assert.equal(reqLegacy2.method, "get_state");
  assert.equal(reqLegacy2.legacy, true);
  assert.deepEqual(reqLegacy2.args, {verbose: true});
  bridge.reply({id: reqLegacy2.id, result: {ready: true}});
  assert.deepEqual({...await pLegacy2}, {ready: true});

  // API v2 call keeps positional array args and omits legacy
  const pV2 = api.call("v2_method", "a", 2);
  const reqV2 = sent("call").at(-1);
  assert.equal(reqV2.method, "v2_method");
  assert.equal("legacy" in reqV2, false);
  assert.deepEqual(reqV2.args, ["a", 2]);
  bridge.reply({id: reqV2.id, result: 42});
  assert.equal(await pV2, 42);
});

test("B2 injectCssIntoTab and removeCssFromTab manage bounded style tags and clean up on dispose", async t => {
  const {bridge, api, document} = await bootHost(t);
  const id1 = await api.injectCssIntoTab("QuickAccess", ".a{color:red}");
  const id2 = await api.injectCssIntoTab("SP", ".b{color:blue}");
  assert.ok(typeof id1 === "string" && id1.startsWith("decky-css-"));
  assert.ok(typeof id2 === "string" && id2 !== id1);
  const styleNodes = document.head.querySelectorAll("style").filter(el => el.getAttribute("data-decky-css-id"));
  assert.equal(styleNodes.length, 2);
  assert.equal(styleNodes[0].getAttribute("data-decky-css-id"), id1);
  assert.equal(styleNodes[0].textContent, ".a{color:red}");

  // Wrong tab cannot remove another tab's style
  assert.equal(await api.removeCssFromTab("SP", id1), false);
  assert.equal(await api.removeCssFromTab("QuickAccess", id1), true);
  assert.equal(document.head.querySelectorAll("style").filter(el => el.getAttribute("data-decky-css-id")).length, 1);

  // Unsupported tab rejects
  await assert.rejects(() => api.injectCssIntoTab("OtherTab", "body{}"), /not available/);

  // Dispose removes remaining injected stylesheets
  bridge.dispose();
  assert.equal(document.head.querySelectorAll("style").filter(el => el.getAttribute("data-decky-css-id")).length, 0);
});

test("B2 ToastHost FIFO queue supports critical, logo, className and sequential advancement", async t => {
  const scheduled = [];
  const {api, env, rootEl} = await bootHost(t, {
    customSetTimeout(fn, ms) {
      if (typeof ms === "number" && ms >= 500) {
        scheduled.push({fn, ms});
        return {unref() {}};
      }
      return setTimeout(fn, ms);
    },
    customClearTimeout(id) {
      if (id && typeof id.unref === "function") return;
      clearTimeout(id);
    },
  });

  const h1 = api.toaster.toast({
    title: "First",
    body: "Normal",
    logo: env.React.createElement("span", {className: "logo-badge"}, "L"),
    className: "custom-toast",
    duration: 2000,
  });
  api.toaster.toast({
    title: "Second",
    body: "Critical alert",
    critical: true,
    duration: 3000,
  });
  await settle();

  const firstEl = rootEl.querySelector(".aurora-toast");
  assert.ok(firstEl);
  assert.equal(firstEl.querySelector(".aurora-toast-title")?.textContent, "First");
  assert.equal(firstEl.querySelector(".aurora-toast-logo")?.textContent, "L");
  assert.ok(firstEl.className.includes("custom-toast"));
  assert.equal(firstEl.getAttribute("role"), "status");

  h1.dismiss();
  await settle();
  const secondEl = rootEl.querySelector(".aurora-toast");
  assert.ok(secondEl, "second queued toast must appear after first dismisses");
  assert.equal(secondEl.querySelector(".aurora-toast-title")?.textContent, "Second");
  assert.ok(secondEl.className.includes("aurora-toast-critical"));
  assert.equal(secondEl.getAttribute("role"), "alert");
});

test("B2 routerHook supports :param matching, useParams() and addPatch/removePatch execution", async t => {
  const {api, env, rootEl} = await bootHost(t, {
    pluginFactory: env => api => {
      const {React, DFL} = env;
      function ItemPage() {
        const params = DFL.useParams();
        return React.createElement("div", {className: "item-view"}, `item=${params.id}`);
      }
      api.routerHook.addRoute("/item/:id", ItemPage);
      return {content: React.createElement("div", {className: "home-view"}, "Home")};
    },
  });

  env.Router.Navigate("/item/42");
  assert.equal(rootEl.querySelector(".item-view")?.textContent, "item=42");

  const patchFn = api.routerHook.addPatch("/item/:id", props => ({
    ...props,
    children: env.React.createElement("div", {className: "patched-wrap"}, props.children, env.React.createElement("span", {className: "patch-tag"}, "+patched")),
  }));
  assert.equal(rootEl.querySelector(".patch-tag")?.textContent, "+patched");
  assert.equal(rootEl.querySelector(".item-view")?.textContent, "item=42");

  env.Router.Navigate("/item/99");
  assert.equal(rootEl.querySelector(".item-view")?.textContent, "item=99");
  assert.equal(rootEl.querySelector(".patch-tag")?.textContent, "+patched");

  api.routerHook.removePatch("/item/:id", patchFn);
  assert.equal(rootEl.querySelector(".patch-tag"), null);
});

test("B2 fetchNoCors decodes bodyBase64 for arrayBuffer, blob, text and clone", async t => {
  const {bridge, api, sent} = await bootHost(t);
  const pending = api.fetchNoCors("https://example.test/icon.png");
  const req = sent("service").at(-1);
  // Base64 for bytes [0x89, 0x50, 0x4e, 0x47] ("‰PNG")
  bridge.reply({
    id: req.id,
    result: {
      status: 200,
      headers: {"Content-Type": "image/png"},
      body: "iVBORw==",
      bodyBase64: true,
    },
  });
  const resp = await pending;
  assert.equal(resp.ok, true);
  assert.equal(resp.bodyBase64, true);
  const buf = await resp.arrayBuffer();
  assert.deepEqual([...new Uint8Array(buf)], [0x89, 0x50, 0x4e, 0x47]);
  const cloned = resp.clone();
  const clonedBuf = await cloned.arrayBuffer();
  assert.deepEqual([...new Uint8Array(clonedBuf)], [0x89, 0x50, 0x4e, 0x47]);
  const blob = await resp.blob();
  assert.ok(blob);
});

test("host bridge packets carry the per-document token only when the bridge provides one", async t => {
  const {api, packets} = await bootHost(t, {hostToken: "document-token"});
  assert.ok(packets.length > 0);
  assert.ok(packets.every(p => p.__aurora_host === "document-token"));
  api.fetchNoCors("https://example.test/token-check").catch(() => {});
  const service = packets.find(p => p.type === "service");
  assert.equal(service.__aurora_host, "document-token");

  const plain = await bootHost(t);
  assert.ok(plain.packets.length > 0);
  assert.ok(plain.packets.every(p => !("__aurora_host" in p)));
});

test("native Armada Modal cannot reuse calibration readback after host pause", async t => {
  const calibration = {supported:true,live:{frame_len_60:2006,frame_len_120:56}};
  for (const scenario of ["settled", "in-flight", "started hidden"]) {
    await t.test(scenario, async st => {
      const {bridge, api, sent} = await bootHost(st, {
        hostToken:"panel-document-token",
        bootExtra:{name:"Armada Control", armadaPanelSupportGuard:true},
      });
      const read = () => {
        const result = api.call("get_panel_calibration");
        const {id} = sent("call").at(-1);
        return [result, () => bridge.reply({id,result:calibration})];
      };
      if (scenario === "started hidden") bridge.visible(false);
      const [old, replyOld] = read();
      if (scenario === "settled") {
        replyOld();
        assert.deepEqual(await old, calibration);
      }
      if (scenario !== "started hidden") bridge.visible(false);
      if (scenario === "started hidden") {
        replyOld();
        assert.deepEqual(await old, calibration); // The existing read still works.
      }
      bridge.visible(true);
      if (scenario === "in-flight") {
        replyOld();
        assert.deepEqual(await old, calibration);
      }
      const calls = sent("call").length;
      const refused = api.call("set_panel", "frame_len_60", 2007);
      // On old code settle the unexpected wire call so the test fails promptly.
      if (sent("call").length > calls) bridge.reply({id:sent("call").at(-1).id,result:null});
      await assert.rejects(refused, /no usable live readback/);
      assert.equal(sent("call").length, calls);

      const [fresh, replyFresh] = read();
      replyFresh();
      assert.deepEqual(await fresh, calibration);
      const restore = api.call("set_panel", "frame_len_60", 2007);
      const sentRestore = sent("call").at(-1);
      assert.equal(sentRestore.method, "set_panel");
      assert.deepEqual(sentRestore.args, ["frame_len_60", 2007]);
      bridge.reply({id:sentRestore.id,result:null});
      assert.equal(await restore, null);
    });
  }
});

// P02b.05: speculative DFL.findModule* scans and read-only sleep/lock state
// probes must not emit false SteamUI unavailable warnings, while direct
// accesses to unknown SteamUI APIs still warn.
test("Armada module discovery and lock-watcher probes emit zero false warnings", async t => {
  const {env, sent} = await bootHost(t, {
    bootExtra: {
      name: "Armada Control",
      strictConsent: false,
      plugins: [{name: "Armada Control"}],
    },
  });
  const found = env.DFL.findModuleExport(
    value => Number.isFinite(value?.LeftBumper) && Number.isFinite(value?.RightBumper),
  );
  assert.equal(found, undefined);
  assert.equal(env.DFL.findModuleExport(value => typeof value?.Init === "function"), undefined);
  assert.equal(env.DFL.findModuleChild(mod => mod?.NonExistentProbe), undefined);
  assert.equal(env.SuspendResumeStore.suspending, false);
  assert.equal(env.SuspendResumeStore.ShowConfirmSleepModal, false);
  assert.equal(env.securitystore.m_Settings.bLockOnWake, false);
  assert.throws(() => env.SuspendResumeStore.InitiateSleep());
  const nonSleepWarnings = sent("warning").filter(
    w => w.message !== "SteamUI unavailable: SuspendResumeStore.InitiateSleep",
  );
  assert.deepEqual(nonSleepWarnings, []);
  // Direct unknown SteamUI property access outside findModule* still warns.
  assert.equal(env.SteamClient.Apps.DirectUnknownMethod, undefined);
  assert.ok(
    sent("warning").some(w => w.message === "SteamUI unavailable: SteamClient.Apps.DirectUnknownMethod"),
  );
});

// P02b.05: ButtonItem and DropdownItem expose combined row label + value on
// their focusable DialogButton so QA / accessibility readout preserves rows
// such as "刷新率 · 校准控制器" and "Turnip 渲染路径 · ...".
test("ButtonItem and DropdownItem expose combined accessible row labels", async t => {
  const {document} = await bootHost(t, {
    bootExtra: {name: "Armada Control", strictConsent: false},
    pluginFactory: env => () => ({
      content: env.SP_REACT.createElement(
        env.DFL.PanelSection,
        {title: "Device"},
        env.SP_REACT.createElement(
          env.DFL.ButtonItem,
          {label: "刷新率", layout: "below", onClick: () => {}},
          "校准控制器",
        ),
        env.SP_REACT.createElement(env.DFL.DropdownItem, {
          label: "Turnip 渲染路径",
          rgOptions: [{data: "auto", label: "自动"}, {data: "sysmem", label: "强制 SYSMEM"}],
          selectedOption: "auto",
          onChange: () => {},
        }),
      ),
    }),
  });
  const buttons = document.querySelectorAll("button.dfl-button");
  const refresh = buttons.find(btn => btn.textContent.includes("校准控制器"));
  assert.equal(refresh?.getAttribute("aria-label"), "刷新率 · 校准控制器");
  const turnip = buttons.find(btn => btn.textContent.includes("自动"));
  assert.equal(turnip?.getAttribute("aria-label"), "Turnip 渲染路径 · 自动");
});

// P06b.02-.06: Steam-parity default mode (strictConsent === false) lets LSFG-VK
// connect to installed Armada Control and dispatch patch_tweaks through
// call_plugin_method, while strictConsent === true and uninstalled targets stay
// blocked fail-closed.
test("Steam-parity cross-plugin connect routes LSFG patch_tweaks while strict mode denies", async t => {
  const source = "LSFG-VK + SGSR";
  const target = "Armada Control";
  const {bridge, env, sent} = await bootHost(t, {
    bootExtra: {
      name: source,
      strictConsent: false,
      plugins: [{name: source}, {name: target}],
    },
  });
  const loader = env.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit;
  for (const version of [2, 1]) {
    const peer = loader.connect(version, target);
    assert.equal(peer._version, version);
    const readPromise = peer.call("patch_tweaks", []);
    const readReq = sent("service").at(-1);
    assert.equal(readReq.method, "call_plugin_method");
    assert.deepEqual(readReq.args, {
      plugin: target,
      method: "patch_tweaks",
      args: [[]],
      legacy: false,
    });
    const tweaks = {tweaks: {global: {env: {}}, games: {"553420": {enabled: true, env: {}}}}};
    bridge.reply({id: readReq.id, result: tweaks});
    assert.deepEqual(await readPromise, tweaks);

    const write = peer.callable("patch_tweaks");
    const ops = [{path: ["games", "553420", "env", "TU_DEBUG"], value: "sysmem"}];
    const writePromise = write(ops);
    const writeReq = sent("service").at(-1);
    assert.equal(writeReq.method, "call_plugin_method");
    assert.deepEqual(writeReq.args, {
      plugin: target,
      method: "patch_tweaks",
      args: [ops],
      legacy: false,
    });
    bridge.reply({id: writeReq.id, result: {tweaks: {global: {env: {}}, games: {"553420": {enabled: true, env: {TU_DEBUG: "sysmem"}}}}}});
    assert.equal((await writePromise).tweaks.games["553420"].env.TU_DEBUG, "sysmem");
  }
  // Uninstalled targets and invalid method names remain rejected even in default mode.
  assert.throws(() => loader.connect(2, "Not Installed"), {message: "Decky module identity mismatch"});
  assert.throws(() => loader.connect(2, "Bad\nPlugin"), {message: "Decky module identity mismatch"});
  await assert.rejects(loader.connect(2, target).call("bad\nmethod"), {message: "Invalid Decky method"});

  // Explicit strictConsent === true keeps foreign connect blocked.
  const strict = await bootHost(t, {
    bootExtra: {
      name: source,
      strictConsent: true,
      plugins: [{name: source}, {name: target}],
    },
  });
  const strictLoader = strict.env.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit;
  for (const version of [2, 1]) {
    assert.throws(() => strictLoader.connect(version, target), {message: "Decky module identity mismatch"});
  }
  assert.deepEqual(strict.sent("service"), []);
});

// W94-A4 (P02b.05): Armada Control Settings receives verified Odin 3
// panelCalibrationSupported via SystemDisplayManagerStore / get_device_config,
// emits zero false "Some plugin features are unavailable." warnings, renders
// the "刷新率 · 校准控制器" row, opens PanelCalibrationModal, reads
// get_panel_calibration + get_panel_rate, and cancels cleanly with 0 set_panel writes.
test("Armada Control Settings exposes Odin 3 panelCalibrationSupported, zero false warnings, and routes PanelCalibrationModal", async t => {
  const odinCalibration = {
    supported: true,
    saved: {frame_len_120: null, frame_len_60: null},
    live: {frame_len_120: 56, frame_len_60: 2006},
    defaults: {frame_len_120: 56, frame_len_60: 2006},
  };
  const odinRate = {hz: 120.08, attr: "frame_len_120"};

  const odin = await bootHost(t, {
    hostToken: "odin-panel-token",
    bootExtra: {
      name: "Armada Control",
      language: "schinese",
      strictConsent: false,
      armadaPanelSupportGuard: true,
      plugins: [{name: "Armada Control"}],
      displayState: {
        width: 1080,
        height: 1920,
        modes: [
          {width: 1080, height: 1920, refresh: 120000},
          {width: 1080, height: 1920, refresh: 60000},
        ],
        currentMode: {width: 1080, height: 1920, refresh: 120000},
        panelCalibration: odinCalibration,
      },
    },
    pluginFactory: env => () => {
      const api = env.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit.connect(2, "Armada Control");
      // Poll Armada Settings stores before settings snapshot arrives (must emit 0 warnings).
      env.settingsStore.GetClientSetting("system_enable_low_power_downloads");
      env.settingsStore.GetClientSetting("system_allow_battery_low_power_downloads");
      void env.downloadsStore.m_DownloadItems;
      void env.SystemPowerStore.m_BatteryState;

      function PanelCalibrationModal({closeModal}) {
        const [rateText, setRateText] = env.SP_REACT.useState("测量中...");
        const openedWith = env.SP_REACT.useRef(null);
        env.SP_REACT.useEffect(() => {
          Promise.all([api.call("get_panel_calibration"), api.call("get_panel_rate")]).then(([cal, rate]) => {
            openedWith.current = cal?.live ?? null;
            if (typeof rate?.hz === "number") setRateText(`${rate.hz.toFixed(2)} Hz`);
          });
        }, []);
        const cancel = async () => {
          const current = (await api.call("get_panel_calibration"))?.live;
          for (const [attr, value] of Object.entries(openedWith.current ?? {})) {
            if (value != null && current?.[attr] !== value) {
              await api.call("set_panel", attr, value);
            }
          }
          closeModal?.();
        };
        return env.SP_REACT.createElement(
          env.DFL.ModalRoot,
          {onCancel: () => { void cancel(); }},
          env.SP_REACT.createElement(env.DFL.DialogHeader, null, "刷新率"),
          env.SP_REACT.createElement(env.DFL.DialogBody, null, env.SP_REACT.createElement("span", {className: "armada-measured-rate"}, rateText)),
          env.SP_REACT.createElement(
            env.DFL.DialogFooter,
            null,
            env.SP_REACT.createElement(env.DFL.DialogButton, {onClick: () => { void cancel(); }}, "取消"),
          ),
        );
      }

      const supported = env.SystemDisplayManagerStore.panelCalibrationSupported === true;
      return {
        content: env.SP_REACT.createElement(
          env.DFL.PanelSection,
          {title: "显示"},
          supported
            ? env.SP_REACT.createElement(
              env.DFL.ButtonItem,
              {
                label: "刷新率",
                layout: "below",
                bottomSeparator: "none",
                onClick: () => env.DFL.showModal(env.SP_REACT.createElement(PanelCalibrationModal, {})),
              },
              "校准控制器",
            )
            : null,
        ),
      };
    },
  });

  // Zero false "Some plugin features are unavailable." warnings emitted!
  assert.deepEqual(odin.sent("warning"), []);
  assert.equal(odin.env.SystemDisplayManagerStore.panelCalibrationSupported, true);
  assert.deepEqual([...odin.env.SystemDisplayManagerStore.supportedRefreshRates], [60, 120]);
  assert.equal(odin.env.SystemDisplayManagerStore.currentRefreshRateHz, 120);

  // Refresh row is rendered with combined accessible label and opens PanelCalibrationModal.
  const refreshBtn = odin.document.querySelectorAll("button.dfl-button")
    .find(btn => btn.getAttribute("aria-label") === "刷新率 · 校准控制器");
  assert.ok(refreshBtn, "Armada Control refresh-rate row must render on Odin 3");
  refreshBtn.click();
  await settle();

  const callsAfterOpen = odin.sent("call");
  const calReq = callsAfterOpen.find(c => c.method === "get_panel_calibration");
  const rateReq = callsAfterOpen.find(c => c.method === "get_panel_rate");
  assert.ok(calReq, "PanelCalibrationModal must request get_panel_calibration");
  assert.ok(rateReq, "PanelCalibrationModal must request get_panel_rate");
  odin.bridge.reply({id: calReq.id, result: odinCalibration});
  odin.bridge.reply({id: rateReq.id, result: odinRate});
  await settle();

  const rateNode = odin.document.querySelector(".armada-measured-rate");
  assert.equal(rateNode?.textContent, "120.08 Hz");

  // Cancel re-reads get_panel_calibration and performs ZERO set_panel writes when unchanged.
  const cancelBtn = odin.document.querySelectorAll("button.dfl-button").find(btn => btn.textContent === "取消");
  assert.ok(cancelBtn, "Cancel button must be present in PanelCalibrationModal");
  cancelBtn.click();
  await settle();
  const recheckReq = odin.sent("call").at(-1);
  assert.equal(recheckReq.method, "get_panel_calibration");
  odin.bridge.reply({id: recheckReq.id, result: odinCalibration});
  await settle();
  assert.equal(odin.sent("call").filter(c => c.method === "set_panel").length, 0);
  assert.deepEqual(odin.sent("warning"), []);

  // Non-Odin host (generic 60/120Hz display, NO panelCalibration) MUST NOT render refresh row or fake support.
  const nonOdin = await bootHost(t, {
    hostToken: "non-odin-token",
    bootExtra: {
      name: "Armada Control",
      language: "schinese",
      strictConsent: false,
      displayState: {width: 1920, height: 1080, supportedRefreshRates: [60, 120], nRefreshRateHz: 120},
    },
    pluginFactory: env => () => ({
      content: env.SP_REACT.createElement(
        env.DFL.PanelSection,
        {title: "显示"},
        env.SystemDisplayManagerStore.panelCalibrationSupported === true
          ? env.SP_REACT.createElement(env.DFL.ButtonItem, {label: "刷新率", layout: "below", onClick: () => {}}, "校准控制器")
          : null,
      ),
    }),
  });
  assert.equal(nonOdin.env.SystemDisplayManagerStore.panelCalibrationSupported, false);
  assert.equal(
    nonOdin.document.querySelectorAll("button.dfl-button").find(btn => btn.getAttribute("aria-label") === "刷新率 · 校准控制器"),
    undefined,
  );
  assert.deepEqual(nonOdin.sent("warning"), []);
});

// W95-A1: Aurora's native 48px sticky header already displays the plugin title.
// Suppress duplicate plain-text .plugin-title-view headings while preserving
// custom interactive or rich titleView headers.
test("W95-A1 suppresses duplicate plain-text plugin.title and titleView matching plugin name", async t => {
  const cases = [
    {
      label: "plain string plugin.title matching context.name case-insensitively",
      bootExtra: {name: "Wine Cellar"},
      pluginFactory: env => () => ({
        title: "  wine cellar  ",
        content: env.React.createElement("div", {className: "body-only"}, "Manage"),
      }),
    },
    {
      label: "staticClasses.Title wrapper matching context.name (Wine Cellar pattern)",
      bootExtra: {name: "Wine Cellar"},
      pluginFactory: env => () => ({
        title: env.React.createElement("div", {className: env.DFL.staticClasses.Title}, "Wine Cellar"),
        content: env.React.createElement("div", {className: "body-only"}, "Manage"),
      }),
    },
    {
      label: "nested plain titleView wrapper matching context.name and plugin.name (Vela pattern)",
      bootExtra: {name: "Vela"},
      pluginFactory: env => () => ({
        name: "Vela",
        titleView: env.React.createElement(
          "div",
          {className: env.DFL.staticClasses.Title},
          env.React.createElement("span", null, "  VELA "),
        ),
        content: env.React.createElement("div", {className: "body-only"}, "Tabs"),
      }),
    },
    {
      label: "bare boilerplate staticClasses.Title localized heading (Odin3 NPU Power pattern)",
      bootExtra: {name: "Odin3 NPU Power"},
      pluginFactory: env => () => ({
        titleView: env.React.createElement("div", {className: env.DFL.staticClasses.Title}, "Odin3 NPU 性能调节"),
        content: env.React.createElement("div", {className: "body-only"}, "NPU Controls"),
      }),
    },
    {
      label: "plain string titleView matching plugin.name",
      bootExtra: {name: "Vela"},
      pluginFactory: env => () => ({
        name: "Vela",
        titleView: "Vela",
        content: env.React.createElement("div", {className: "body-only"}, "Tabs"),
      }),
    },
    {
      label: "fragment wrapper titleView matching plugin.name",
      bootExtra: {name: "fixture"},
      pluginFactory: env => () => ({
        name: "Custom Plugin",
        titleView: env.React.createElement(env.React.Fragment, null, "Custom", " ", "Plugin"),
        content: env.React.createElement("div", {className: "body-only"}, "Content"),
      }),
    },
    {
      label: "plain titleView duplicating plugin.title",
      bootExtra: {name: "fixture"},
      pluginFactory: env => () => ({
        title: "Decky Clash",
        titleView: env.React.createElement("div", null, "decky clash"),
        content: env.React.createElement("div", {className: "body-only"}, "Content"),
      }),
    },
  ];

  for (const tc of cases) {
    await t.test(tc.label, async st => {
      const {rootEl} = await bootHost(st, {
        bootExtra: tc.bootExtra,
        pluginFactory: tc.pluginFactory,
      });
      assert.equal(rootEl.querySelector(".plugin-title-view"), null, "duplicate plain title must be suppressed");
      assert.ok(rootEl.querySelector(".body-only"), "plugin body must still render");
    });
  }
});

test("W95-A1 preserves custom interactive and rich plugin.titleView headers", async t => {
  // 1. Interactive button alongside plugin name
  let gearClicks = 0;
  const withButton = await bootHost(t, {
    bootExtra: {name: "Vela"},
    pluginFactory: env => () => ({
      name: "Vela",
      titleView: env.React.createElement(
        "div",
        {className: "rich-title"},
        env.React.createElement("span", null, "Vela"),
        env.React.createElement("button", {type: "button", className: "title-gear", onClick: () => { gearClicks++; }}, "⚙"),
      ),
      content: env.React.createElement("div", null, "Body"),
    }),
  });
  const btnTitle = withButton.rootEl.querySelector(".plugin-title-view");
  assert.ok(btnTitle, "interactive titleView with button must render");
  const gearBtn = btnTitle.querySelector("button.title-gear");
  assert.ok(gearBtn);
  gearBtn.click();
  assert.equal(gearClicks, 1);

  // 2. Badge / non-duplicate status text (including styled badge inside dfl-header)
  const withBadge = await bootHost(t, {
    bootExtra: {name: "Vela"},
    pluginFactory: env => () => ({
      name: "Vela",
      titleView: env.React.createElement(
        "div",
        {className: env.DFL.staticClasses.Title},
        "Vela ",
        env.React.createElement("span", {className: "title-badge"}, "PRO"),
      ),
      content: env.React.createElement("div", null, "Body"),
    }),
  });
  const badgeTitle = withBadge.rootEl.querySelector(".plugin-title-view");
  assert.ok(badgeTitle, "titleView with badge/status text must render");
  assert.equal(badgeTitle.querySelector(".title-badge")?.textContent, "PRO");

  // 3. Visual icon (<svg>) or empty status indicator dot alongside plugin name
  const withIcon = await bootHost(t, {
    bootExtra: {name: "Wine Cellar"},
    pluginFactory: env => () => ({
      name: "Wine Cellar",
      titleView: env.React.createElement(
        "div",
        null,
        env.React.createElement("svg", {className: "title-icon"}, env.React.createElement("circle", {r: 4})),
        env.React.createElement("span", null, "Wine Cellar"),
      ),
      content: env.React.createElement("div", null, "Body"),
    }),
  });
  assert.ok(withIcon.rootEl.querySelector(".plugin-title-view")?.querySelector("svg.title-icon"), "titleView with SVG icon must render");

  const withStatusDot = await bootHost(t, {
    bootExtra: {name: "Vela"},
    pluginFactory: env => () => ({
      name: "Vela",
      titleView: env.React.createElement(
        "div",
        null,
        env.React.createElement("span", {className: "status-dot"}),
        env.React.createElement("span", null, "Vela"),
      ),
      content: env.React.createElement("div", null, "Body"),
    }),
  });
  assert.ok(withStatusDot.rootEl.querySelector(".plugin-title-view")?.querySelector(".status-dot"), "titleView with status dot must render");

  // 4. Custom function component & interactive wrapper handler
  const withComponent = await bootHost(t, {
    bootExtra: {name: "Vela"},
    pluginFactory: env => () => {
      function CustomHeader() {
        return env.React.createElement("div", {className: "custom-comp-header"}, "Vela");
      }
      return {
        name: "Vela",
        titleView: env.React.createElement(CustomHeader),
        content: env.React.createElement("div", null, "Body"),
      };
    },
  });
  assert.ok(withComponent.rootEl.querySelector(".plugin-title-view")?.querySelector(".custom-comp-header"), "custom component titleView must render");

  let headerClicks = 0;
  const withOnClick = await bootHost(t, {
    bootExtra: {name: "Vela"},
    pluginFactory: env => () => ({
      name: "Vela",
      titleView: env.React.createElement("div", {className: "clickable-title", onClick: () => { headerClicks++; }}, "Vela"),
      content: env.React.createElement("div", null, "Body"),
    }),
  });
  const clickTitle = withOnClick.rootEl.querySelector(".plugin-title-view")?.querySelector(".clickable-title");
  assert.ok(clickTitle, "clickable titleView wrapper must render");
  clickTitle.click();
  assert.equal(headerClicks, 1);

  // 5. Tab/input controls & different custom status text in titleView
  const withInput = await bootHost(t, {
    bootExtra: {name: "Vela"},
    pluginFactory: env => () => ({
      name: "Vela",
      titleView: env.React.createElement(
        "div",
        null,
        env.React.createElement("span", null, "Vela"),
        env.React.createElement("input", {className: "title-search", type: "text"}),
      ),
      content: env.React.createElement("div", null, "Body"),
    }),
  });
  assert.ok(withInput.rootEl.querySelector(".plugin-title-view")?.querySelector("input.title-search"), "titleView with input control must render");

  const withTab = await bootHost(t, {
    bootExtra: {name: "Vela"},
    pluginFactory: env => () => ({
      name: "Vela",
      titleView: env.React.createElement("div", {role: "tab", tabIndex: 0, className: "title-tab"}, "Vela"),
      content: env.React.createElement("div", null, "Body"),
    }),
  });
  assert.ok(withTab.rootEl.querySelector(".plugin-title-view")?.querySelector(".title-tab"), "titleView with interactive tab role must render");
});
