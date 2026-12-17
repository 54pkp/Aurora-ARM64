// node --test host.test.mjs
// Verify host.jsx fetchNoCors Response wrapper and storage_sync dual-key payloads.
import {test} from "node:test";
import assert from "node:assert/strict";
import {fileURLToPath} from "node:url";
import {Script} from "node:vm";
import {buildSync} from "esbuild";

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
  get tabIndex() { return Number(this.getAttribute("tabindex") ?? -1); }
  set tabIndex(i) { this.setAttribute("tabindex", i); }
  setAttribute(k, v) { this.attrs.set(k, String(v)); }
  removeAttribute(k) { this.attrs.delete(k); }
  getAttribute(k) { return this.attrs.get(k) ?? null; }
  hasAttribute(k) { return this.attrs.has(k); }
  matches() { return false; }
  closest() { return null; }
  querySelectorAll() { return []; }
  querySelector() { return null; }
  getClientRects() { return this.isConnected ? [{left: 0, top: 0, right: 100, bottom: 32, width: 100, height: 32}] : []; }
  scrollIntoView() {}
  addEventListener() {}
  removeEventListener() {}
  dispatchEvent() { return true; }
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

async function bootHost(t, {storage = null, exposeHeaders = true} = {}) {
  const document = new FakeElement("#document");
  document.nodeType = 9;
  document.createElement = name => new FakeElement(name, document);
  document.createTextNode = value => Object.assign(document.createElement("#text"), {nodeValue: value});
  document.head = document.createElement("head");
  document.body = document.activeElement = document.createElement("body");
  document.appendChild(document.body);
  const rootEl = document.body.appendChild(document.createElement("main"));
  document.getElementById = id => id === "root" ? rootEl : null;

  const localStorage = new FakeStorage();
  const packets = [];
  const URLCtor = class extends URL {
    static createObjectURL() { return "fixture:host"; }
    static revokeObjectURL() {}
  };
  const env = {
    console, queueMicrotask, setTimeout, clearTimeout, setImmediate, performance,
    AbortController, EventTarget, URL: URLCtor, Blob: class {},
    CustomEvent: class {}, FocusEvent: class {}, Event: class {}, PointerEvent: class {}, MouseEvent: class {},
    HTMLInputElement: class {}, HTMLTextAreaElement: class {}, HTMLIFrameElement: class {},
    getComputedStyle: () => ({visibility: "visible"}),
    addEventListener() {}, removeEventListener() {},
    localStorage,
    MutationObserver: class { observe() {} disconnect() {} takeRecords() { return []; } },
    require(id) {
      assert.equal(id, "fixture:host");
      return () => ({content: "ok"});
    },
    webkit: {messageHandlers: {aurora: {postMessage: raw => packets.push(JSON.parse(raw))}}},
  };
  if (exposeHeaders) env.Headers = Headers;
  env.window = env;
  env.document = document;
  env.navigator = {userAgent: "Host fixture"};
  document.defaultView = env;

  hostScript.runInNewContext(env);
  const bridge = env.AuroraDecky;
  t.after(() => bridge.dispose());
  await bridge.boot({name: "fixture", source: "", language: "english", storage});
  await settle();
  const api = env.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit.connect(2, "fixture");
  return {
    bridge, api, localStorage, packets,
    sent: type => packets.filter(p => p.type === type),
  };
}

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
