// Standalone Node regressions for the Emulation 0.1.2 shortcut removal fence,
// exercised against the real host service bridge without Loader or device.
import {test} from "node:test";
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {createHash} from "node:crypto";
import {Script} from "node:vm";
import {emulationShortcutFence} from "./emulation-shortcut-fence.js";
import {createBridge} from "./services/bridge.js";
import {createApps} from "./services/apps.js";

const one = 0xf0012345, two = 0xf0012346, app = "agy-test-emu";
function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return {promise, resolve, reject};
}
function setup({onAdd} = {}) {
  const fence = emulationShortcutFence(), native = deferred(), calls = [];
  const bridge = createBridge({context: {language: "en"}, request(method, args) {
    calls.push([method, args]);
    if (method === "remove_shortcut") return native.promise;
    if (method === "add_shortcut") return onAdd ? onAdd(args) : two;
    throw Error("unexpected native service");
  }});
  const rawApps = createApps(bridge);
  // Mirror the exact host-bridge wiring contract without depending on apps.js
  // already taking the optional emuShortcuts parameter.
  const Apps = Object.assign(Object.create(rawApps.Apps), {
    AddShortcut: (...args) => fence.add(() => rawApps.Apps.AddShortcut(...args)),
    RemoveShortcut: id => fence.remove(id, () => rawApps.Apps.RemoveShortcut(id)),
  });
  const apps = {
    Apps,
    update: data => rawApps.update(data),
    reset() {
      fence.dispose();
      rawApps.reset();
    },
  };
  apps.update({apps: [
    {appid: one, display_name: "Synthetic", app_type: 0x40000000},
    {appid: two, display_name: "Synthetic two", app_type: 0x40000000},
  ]});
  function call(method, ...args) {
    return fence.call(method, args, () => { calls.push([method, args]); return true; });
  }
  function observe(shortcuts) {
    return fence.call("get_status", [], () => Promise.resolve({shortcuts}));
  }
  const clear = (id = app, keep = false, expected = null) => call("clear_shortcut", id, keep, expected);
  return {fence, native, calls, bridge, apps, call, observe, clear};
}
const ledger = ctx => ctx.calls.filter(([name]) => name === "clear_shortcut");

test("native success must precede ordinary stock ledger clear; exact args retained", async () => {
  const c = setup(); await c.observe({[app]: one});
  const removal = c.apps.Apps.RemoveShortcut(one);
  const clear = c.clear();
  assert.deepEqual(c.calls, [["remove_shortcut", {appid: one}]]);
  c.native.resolve(true);
  assert.equal(await removal, true); assert.equal(await clear, true);
  assert.deepEqual(ledger(c), [["clear_shortcut", [app, false, null]]]);
  await assert.rejects(c.clear());
});

test("replacement keeps exact expected AppID and backend pending semantics", async () => {
  const c = setup(); await c.observe({[app]: one});
  c.apps.Apps.RemoveShortcut(one);
  await assert.rejects(c.clear(app, true, two));
  const ok = c.clear(app, true, one);
  assert.equal(ledger(c).length, 0);
  c.native.resolve(true);
  assert.equal(await ok, true);
  assert.deepEqual(ledger(c), [["clear_shortcut", [app, true, one]]]);
});

test("denial, invalid response, and failed native removal never clear", async () => {
  for (const outcome of [false, null, new Error("not approved")]) {
    const c = setup(); await c.observe({[app]: one});
    c.apps.Apps.RemoveShortcut(one); const clearing = c.clear();
    if (outcome instanceof Error) c.native.reject(outcome); else c.native.resolve(outcome);
    await assert.rejects(clearing); assert.equal(ledger(c).length, 0);
  }
});

test("no status, wrong plugin app, duplicate mapping, or unrelated ID is not a receipt", async () => {
  const c = setup(); assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  await c.observe({[app]: one, other: one});
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  await c.observe({[app]: one});
  assert.throws(() => c.apps.Apps.RemoveShortcut(two));
  c.apps.Apps.RemoveShortcut(one);
  await assert.rejects(c.clear("other")); await assert.rejects(c.clear(app, true, two));
  assert.equal(ledger(c).length, 0); c.native.resolve(true);
});

test("status drift, hide/disposal, record or add retires a pending receipt", async () => {
  for (const drift of ["status", "hide", "dispose", "record", "add"]) {
    const c = setup(); await c.observe({[app]: one});
    c.apps.Apps.RemoveShortcut(one); const clearing = c.clear();
    if (drift === "status") await c.observe({[app]: two});
    if (drift === "hide") { c.fence.setVisible(false); c.fence.setVisible(true); await c.observe({[app]: one}); }
    if (drift === "dispose") c.apps.reset();
    if (drift === "record") await c.call("record_shortcut", app, one);
    if (drift === "add") await c.apps.Apps.AddShortcut("Synthetic", "/usr/bin/synthetic", "");
    c.native.resolve(true); await assert.rejects(clearing); assert.equal(ledger(c).length, 0, drift);
  }
});

test("newer natural status in flight must settle before clear", async () => {
  const c = setup(); await c.observe({[app]: one});
  c.apps.Apps.RemoveShortcut(one);
  const next = deferred(); const pending = c.fence.call("get_status", [], () => next.promise);
  const clearing = c.clear(); c.native.resolve(true);
  await Promise.resolve(); await Promise.resolve();
  assert.equal(ledger(c).length, 0);
  next.resolve({shortcuts: {[app]: two}}); await pending;
  await assert.rejects(clearing); assert.equal(ledger(c).length, 0);
});

test("duplicate in-flight remove is not dispatched twice", async () => {
  const c = setup(); await c.observe({[app]: one});
  assert.equal(c.apps.Apps.RemoveShortcut(one), c.apps.Apps.RemoveShortcut(one));
  const clear = c.clear(); await assert.rejects(c.clear());
  c.native.resolve(true); await clear; assert.equal(c.calls.filter(([k]) => k === "remove_shortcut").length, 1);
});

test("out-of-order, failed, or hidden get_status never revives stale shortcuts or advances ledger", async () => {
  const c = setup();
  const stale = deferred(), fresh = deferred();
  const pStale = c.fence.call("get_status", [], () => stale.promise);
  const pFresh = c.fence.call("get_status", [], () => fresh.promise);
  fresh.resolve({shortcuts: {[app]: two}});
  await pFresh;
  stale.resolve({shortcuts: {[app]: one}});
  await pStale;
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));

  // record_shortcut bumps serial so an already in-flight get_status cannot revive the mapping.
  const inflight = deferred();
  const pInflight = c.fence.call("get_status", [], () => inflight.promise);
  await c.call("record_shortcut", app, two);
  inflight.resolve({shortcuts: {[app]: two}});
  await pInflight;
  assert.throws(() => c.apps.Apps.RemoveShortcut(two));

  // Rejected get_status clears cached mapping and rejects pending clear.
  await c.observe({[app]: one});
  c.apps.Apps.RemoveShortcut(one);
  const failing = deferred();
  const pFail = c.fence.call("get_status", [], () => failing.promise);
  const clearing = c.clear();
  c.native.resolve(true);
  failing.reject(new Error("status backend failed"));
  await assert.rejects(pFail, /status backend failed/);
  await assert.rejects(clearing);
  assert.equal(ledger(c).length, 0);

  // Hidden view ignores get_status observation.
  c.fence.setVisible(false);
  await c.observe({[app]: one});
  c.fence.setVisible(true);
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));
});

test("malformed get_status payloads and invalid clear_shortcut arguments fail closed", async () => {
  const oversized = Object.fromEntries(Array.from({length: 513}, (_, i) => ["emu" + i, i + 1]));
  for (const bad of [null, {}, {shortcuts: []}, {shortcuts: {[app]: 0}}, {shortcuts: {[app]: 0x100000000}},
    {shortcuts: {"bad name": one}}, {shortcuts: oversized}]) {
    const c = setup(); await c.observe({[app]: one});
    await c.fence.call("get_status", [], () => Promise.resolve(bad));
    assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  }
  const c = setup(); await c.observe({[app]: one});
  c.apps.Apps.RemoveShortcut(one);
  for (const args of [
    [app, false], [app, false, null, "extra"], ["bad id!", false, null],
    [app, "false", null], [app, false, one], [app, true, null], [app, true, 0],
  ]) {
    await assert.rejects(c.call("clear_shortcut", ...args));
  }
  assert.equal(ledger(c).length, 0);
  c.native.resolve(true);
});

test("synchronous dispatch failure and concurrent add clean up fence state without wedging", async () => {
  const pendingAdd = deferred();
  const c = setup({onAdd: () => pendingAdd.promise});
  await c.observe({[app]: one});

  // Synchronous throw inside add cleans up adding counter without wedging future removes.
  assert.throws(() => c.fence.add(() => { throw new Error("sync add fail"); }), /sync add fail/);

  // In-flight add blocks remove until add settles.
  const adding = c.apps.Apps.AddShortcut("Synthetic", "/usr/bin/synthetic", "");
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  pendingAdd.resolve(two);
  assert.equal(await adding, two);

  // Synchronous throw inside remove cleans up removals map cleanly.
  assert.throws(() => c.fence.remove(one, () => { throw new Error("sync remove fail"); }), /sync remove fail/);
  await assert.rejects(c.clear());

  // Fresh remove + clear now succeeds cleanly.
  const removal = c.apps.Apps.RemoveShortcut(one);
  const clearing = c.clear();
  c.native.resolve(true);
  assert.equal(await removal, true);
  assert.equal(await clearing, true);
  assert.deepEqual(ledger(c), [["clear_shortcut", [app, false, null]]]);
});

test("read-only bridge restriction paired with dispose retires pending clear and blocks retries", async () => {
  const c = setup(); await c.observe({[app]: one});
  c.apps.Apps.RemoveShortcut(one);
  const clearing = c.clear();
  // Mirror services.js update(data) when data.readOnly === true.
  c.bridge.restrict();
  c.fence.dispose();
  c.native.resolve(true);
  await assert.rejects(clearing);
  assert.equal(ledger(c).length, 0);
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  await assert.rejects(c.clear());
});

test("stock actual archive call sites against real compatibility API", {skip: !process.env.AURORA_EMULATION_ARCHIVE}, async () => {
  const raw = readFileSync(process.env.AURORA_EMULATION_ARCHIVE);
  assert.equal(createHash("sha256").update(raw).digest("hex"), "ee337d6054bc4cb627fd3cfc6e26fdd341d273af8234207aa2851b3801485f58");
  const src = raw.toString("utf8");
  function slice(start, end) {
    const from = src.indexOf(start), to = src.indexOf(end, from);
    assert.ok(from >= 0 && to > from);
    return src.slice(from, to);
  }
  // Execute only these original functions against the offline host bridge.
  // No other archive code, module factory, process, network or filesystem.
  const snippets = [
    slice("const clearShortcutRecord = ", "const clearReload = "),
    slice("function removeFromSteam(appid) {", "// Non-Steam shortcuts launch"),
    slice("const dropOldShortcut = async", "// The backend keeps the pending list"),
    slice("const removeFromSteamFlow = async", "const openMenu = (app)"),
  ].join("\n");
  const make = new Script("(env)=>{const {call,apps,createdShortcuts,removalInFlight,uninstallApp,t}=env;" + snippets + "\nreturn {dropOldShortcut,removeFromSteamFlow,uninstallFlow}}").runInNewContext();
  for (const scenario of ["replace", "ordinary", "uninstall-denied"]) {
    const c = setup(); await c.observe({[app]: one});
    const stock = make({call: (...args) => c.call(...args), apps: () => c.apps.Apps, createdShortcuts: new Map(), removalInFlight: new Set(), uninstallApp: id => c.call("uninstall_app", id), t: key => key});
    const work = scenario === "replace" ? stock.dropOldShortcut(app, one) : scenario === "ordinary" ? stock.removeFromSteamFlow({id: app}, one) : stock.uninstallFlow({id: app}, one);
    assert.equal(ledger(c).length, 0);
    c.native.resolve(scenario !== "uninstall-denied");
    await work;
    if (scenario === "uninstall-denied") {
      assert.equal(ledger(c).length, 0); assert.equal(c.calls.at(-1)[0], "uninstall_app");
    } else {
      assert.equal(ledger(c).length, 1);
      assert.deepEqual(ledger(c)[0][1], [app, scenario === "replace", scenario === "replace" ? one : null]);
    }
  }
});
