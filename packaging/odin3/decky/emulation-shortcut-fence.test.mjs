// Standalone Node regressions for the Emulation 0.1.2 shortcut removal fence,
// exercised against the real host service bridge without Loader or device.
import {test} from "node:test";
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {createHash} from "node:crypto";
import {Script} from "node:vm";
import {emulationShortcutFence} from "./emulation-shortcut-fence.js";
import {installServices} from "./services.js";
import {createBridge} from "./services/bridge.js";
import {createApps} from "./services/apps.js";

const one = 0xf0012345, two = 0xf0012346, app = "agy-test-emu";
function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return {promise, resolve, reject};
}
function setup({onAdd, strictConsent} = {}) {
  const fence = emulationShortcutFence(), native = deferred(), calls = [];
  const context = strictConsent === undefined ? {language: "en"} : {language: "en", strictConsent};
  const bridge = createBridge({context, request(method, args) {
    calls.push([method, args]);
    if (method === "remove_shortcut") return native.promise;
    if (method === "add_shortcut") return onAdd ? onAdd(args) : two;
    throw Error("unexpected native service");
  }});
  const apps = createApps(bridge, fence);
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

test("out-of-order, failed, or hidden get_status suppresses stale publication and never revives shortcuts", async () => {
  const c = setup();
  const stale = deferred(), fresh = deferred();
  const pStale = c.fence.call("get_status", [], () => stale.promise);
  const pFresh = c.fence.call("get_status", [], () => fresh.promise);
  fresh.resolve({shortcuts: {[app]: two}});
  await pFresh;
  // Competing stale read still in flight blocks mutation before dispatch.
  assert.throws(() => c.apps.Apps.RemoveShortcut(two));
  assert.equal(c.calls.filter(([k]) => k === "remove_shortcut").length, 0);
  stale.resolve({shortcuts: {[app]: one}});
  await assert.rejects(pStale);
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  assert.equal(c.calls.filter(([k]) => k === "remove_shortcut").length, 0);

  // record_shortcut bumps epoch/serial so an already in-flight get_status is rejected and cannot revive the mapping.
  const inflight = deferred();
  const pInflight = c.fence.call("get_status", [], () => inflight.promise);
  await c.call("record_shortcut", app, two);
  inflight.resolve({shortcuts: {[app]: two}});
  await assert.rejects(pInflight);
  assert.throws(() => c.apps.Apps.RemoveShortcut(two));
  assert.equal(c.calls.filter(([k]) => k === "remove_shortcut").length, 0);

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

  // Hidden view rejects get_status publication and never accepts shortcuts.
  c.fence.setVisible(false);
  await assert.rejects(c.observe({[app]: one}));
  c.fence.setVisible(true);
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  assert.equal(c.calls.filter(([k]) => k === "remove_shortcut").length, 1);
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

test("createApps(bridge, fence) normalizes string IDs, rejects Steam apps before fencing, and preserves %command% parity", async () => {
  const c = setup({strictConsent: false});
  c.apps.update({apps: [
    {appid: 11, display_name: "Steam Game", app_type: 1},
    {appid: one, display_name: "Synthetic", app_type: 0x40000000},
    {appid: two, display_name: "Synthetic two", app_type: 0x40000000},
  ]});
  await c.observe({[app]: one});
  assert.throws(() => c.apps.Apps.RemoveShortcut(11));
  assert.equal(c.calls.length, 0);

  const removal = c.apps.Apps.RemoveShortcut(String(one));
  const clearing = c.clear();
  assert.deepEqual(c.calls, [["remove_shortcut", {appid: one}]]);
  c.native.resolve(true);
  assert.equal(await removal, true);
  assert.equal(await clearing, true);
  assert.deepEqual(ledger(c), [["clear_shortcut", [app, false, null]]]);

  // Steam-parity mode allows standalone %command% in AddShortcut while still
  // routing through fence.add to retire any pending removal receipt.
  const c2 = setup({strictConsent: false});
  await c2.observe({[app]: one});
  c2.apps.Apps.RemoveShortcut(one);
  const retired = c2.clear();
  const added = await c2.apps.Apps.AddShortcut("Wrapper", "/usr/bin/flatpak", "/home/deck", "FOO=1 %command%");
  assert.equal(added, two);
  assert.deepEqual(c2.calls.at(-1), ["add_shortcut", {
    name: "Wrapper", exe: "/usr/bin/flatpak", start_dir: "/home/deck", launch_options: "FOO=1 %command%",
  }]);
  c2.native.resolve(true);
  await assert.rejects(retired);
  assert.equal(ledger(c2).length, 0);

  // Strict mode keeps %command% rejected before dispatching add_shortcut.
  const strict = setup({strictConsent: true});
  assert.throws(
    () => strict.apps.Apps.AddShortcut("Strict", "/usr/bin/flatpak", "/home/deck", "FOO=1 %command%"),
    {name: "TypeError", message: "Invalid shortcut launch options"},
  );
  assert.equal(strict.calls.length, 0);
});

function setupServices(t, {context = {}, useFence = true, onAdd} = {}) {
  const fence = useFence ? emulationShortcutFence() : null;
  const native = deferred(), calls = [], notices = [];
  const router = {Navigate: () => {}, CloseSideMenus: () => {}};
  globalThis.window = {Router: router};
  globalThis.document = {documentElement: {lang: "en"}};
  const fullContext = Object.freeze({
    language: "en",
    apps: [
      {appid: 11, display_name: "Steam Game", app_type: 1},
      {appid: one, display_name: "Synthetic", app_type: 0x40000000},
      {appid: two, display_name: "Synthetic two", app_type: 0x40000000},
    ],
    ...context,
  });
  const services = installServices({
    context: fullContext,
    router,
    send: msg => notices.push(msg),
    toasts: msg => notices.push(msg),
    emuShortcuts: fence ?? undefined,
    request(method, args) {
      calls.push([method, args]);
      if (method === "remove_shortcut") return native.promise;
      if (method === "add_shortcut") return onAdd ? onAdd(args) : two;
      throw Error("unexpected native service");
    },
  });
  t.after(() => {
    services.dispose();
    delete globalThis.window;
    delete globalThis.document;
  });
  const call = (method, ...args) => fence
    ? fence.call(method, args, () => { calls.push([method, args]); return true; })
    : (calls.push([method, args]), Promise.resolve(true));
  const observe = shortcuts => fence.call("get_status", [], () => Promise.resolve({shortcuts}));
  const clear = (id = app, keep = false, expected = null) => call("clear_shortcut", id, keep, expected);
  return {services, fence, native, calls, notices, Apps: window.SteamClient.Apps, call, observe, clear};
}

test("installServices enforces emuShortcuts in both Steam-parity and strict modes and disposes on lifecycle edges", async t => {
  for (const strictConsent of [false, true]) {
    const c = setupServices(t, {context: {strictConsent}});
    await c.observe({[app]: one});
    const removal = c.Apps.RemoveShortcut(one);
    const clearing = c.clear();
    assert.deepEqual(c.calls, [["remove_shortcut", {appid: one}]]);
    c.native.resolve(true);
    assert.equal(await removal, true);
    assert.equal(await clearing, true);
    assert.deepEqual(ledger(c), [["clear_shortcut", [app, false, null]]]);
    c.services.dispose();
  }

  // Lifecycle transitions: readOnly, accountScope change, account logout, dispose.
  for (const edge of ["readOnly", "accountScope", "logout", "dispose"]) {
    const c = setupServices(t, {
      context: {
        strictConsent: false,
        accountScope: "acct-a",
        account: {accountName: "player_a", steamId: "76561198000000001"},
      },
    });
    await c.observe({[app]: one});
    c.Apps.RemoveShortcut(one);
    const clearing = c.clear();
    if (edge === "readOnly") c.services.update({readOnly: true});
    if (edge === "accountScope") c.services.update({accountScope: "acct-b"});
    if (edge === "logout") c.services.update({account: null});
    if (edge === "dispose") c.services.dispose();
    c.native.resolve(true);
    await assert.rejects(clearing);
    assert.equal(ledger(c).length, 0, edge);
    assert.throws(() => c.Apps.RemoveShortcut(one));
    await assert.rejects(c.clear());
    c.services.dispose();
  }

  // Booting with readOnly: true immediately disposes emuShortcuts during initial update(context).
  const ro = setupServices(t, {context: {readOnly: true, strictConsent: false}});
  await ro.observe({[app]: one});
  assert.throws(() => ro.Apps.RemoveShortcut(one));
  await assert.rejects(ro.clear());
  assert.equal(ro.calls.length, 0);
  ro.services.dispose();

  // Unguarded plugins (no emuShortcuts) continue dispatching AddShortcut / RemoveShortcut directly.
  const plain = setupServices(t, {context: {strictConsent: false}, useFence: false});
  const added = await plain.Apps.AddShortcut("Plain", "/usr/bin/flatpak", "/home/deck", "FOO=1 %command%");
  assert.equal(added, two);
  const rem = plain.Apps.RemoveShortcut(one);
  plain.native.resolve(true);
  assert.equal(await rem, true);
  assert.deepEqual(plain.calls, [
    ["add_shortcut", {name: "Plain", exe: "/usr/bin/flatpak", start_dir: "/home/deck", launch_options: "FOO=1 %command%"}],
    ["remove_shortcut", {appid: one}],
  ]);
  plain.services.dispose();
});

test("pending status with recycled same ID blocks native remove before dispatch", async () => {
  const c = setup();
  await c.observe({[app]: one});
  const next = deferred();
  const pending = c.fence.call("get_status", [], () => next.promise);

  // While a newer status read is in flight (recycling the same numeric ID to another app),
  // RemoveShortcut must fail before touching native remove_shortcut.
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  await assert.rejects(c.clear(app, false, null));
  assert.equal(c.calls.filter(([k]) => k === "remove_shortcut").length, 0);
  assert.equal(ledger(c).length, 0);

  next.resolve({shortcuts: {other: one}});
  await pending;
  await assert.rejects(c.clear(app, false, null));
  assert.equal(c.calls.filter(([k]) => k === "remove_shortcut").length, 0);
  assert.equal(ledger(c).length, 0);
});

test("hide/reopen suppresses stale in-flight status publication and blocks remove without fresh status", async () => {
  const c = setup();
  const preHide = deferred();
  const pPreHide = c.fence.call("get_status", [], () => preHide.promise);
  c.fence.setVisible(false);
  c.fence.setVisible(true);
  preHide.resolve({shortcuts: {[app]: one}});
  await assert.rejects(pPreHide);
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  assert.equal(c.calls.filter(([k]) => k === "remove_shortcut").length, 0);

  // Accepted status before hide is also cleared across hide/reopen.
  await c.observe({[app]: one});
  c.fence.setVisible(false);
  c.fence.setVisible(true);
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  assert.equal(c.calls.filter(([k]) => k === "remove_shortcut").length, 0);
});

test("A-B-A status transitions and reassigned record_shortcut never reuse an obsolete receipt", async () => {
  // In-flight receipt invalidated by A -> B -> A status transition.
  const c = setup();
  await c.observe({[app]: one});
  c.apps.Apps.RemoveShortcut(one);
  await c.observe({[app]: two});
  await c.observe({[app]: one});
  const clearing = c.clear(app, false, null);
  c.native.resolve(true);
  await assert.rejects(clearing);
  assert.equal(ledger(c).length, 0);

  // record_shortcut for another app reusing the same numeric AppID invalidates the old mapping.
  const c2 = setup();
  await c2.observe({[app]: one});
  await c2.call("record_shortcut", "other-emu", one);
  assert.throws(() => c2.apps.Apps.RemoveShortcut(one));
  assert.equal(c2.calls.filter(([k]) => k === "remove_shortcut").length, 0);
});

test("delayed status failures: superseded failure preserves fresh read; latest failure stays read-only", async () => {
  // Superseded older get_status fails late without clearing the newer accepted status.
  const c = setup();
  const older = deferred(), newer = deferred();
  const pOlder = c.fence.call("get_status", [], () => older.promise);
  const pNewer = c.fence.call("get_status", [], () => newer.promise);
  newer.resolve({shortcuts: {[app]: one}});
  await pNewer;
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  assert.equal(c.calls.filter(([k]) => k === "remove_shortcut").length, 0);

  older.reject(new Error("delayed older failure"));
  await assert.rejects(pOlder, /delayed older failure/);
  const removal = c.apps.Apps.RemoveShortcut(one);
  const clearing = c.clear();
  c.native.resolve(true);
  assert.equal(await removal, true);
  assert.equal(await clearing, true);
  assert.deepEqual(ledger(c), [["clear_shortcut", [app, false, null]]]);

  // Latest get_status fails late: no remove while pending, and remains read-only after failure.
  const c2 = setup();
  await c2.observe({[app]: one});
  const latest = deferred();
  const pLatest = c2.fence.call("get_status", [], () => latest.promise);
  assert.throws(() => c2.apps.Apps.RemoveShortcut(one));
  assert.equal(c2.calls.filter(([k]) => k === "remove_shortcut").length, 0);
  latest.reject(new Error("delayed latest failure"));
  await assert.rejects(pLatest, /delayed latest failure/);
  assert.throws(() => c2.apps.Apps.RemoveShortcut(one));
  assert.equal(c2.calls.filter(([k]) => k === "remove_shortcut").length, 0);
});

test("local removal receipt stays separate from backend clear/readback with no auto-retry", async () => {
  // After backend clear succeeds, local mapping is dropped until a fresh get_status readback.
  const c = setup();
  await c.observe({[app]: one});
  const removal = c.apps.Apps.RemoveShortcut(one);
  const clearing = c.clear();
  c.native.resolve(true);
  assert.equal(await removal, true);
  assert.equal(await clearing, true);
  assert.throws(() => c.apps.Apps.RemoveShortcut(one));
  assert.equal(c.calls.filter(([k]) => k === "remove_shortcut").length, 1);

  // If backend clear fails after local native removal succeeds, do not auto-retry and require fresh readback.
  const c2 = setup();
  await c2.observe({[app]: one});
  const rem2 = c2.apps.Apps.RemoveShortcut(one);
  let clearAttempts = 0;
  const failingClear = c2.fence.call("clear_shortcut", [app, false, null], () => {
    clearAttempts++;
    return Promise.reject(new Error("backend clear failed"));
  });
  c2.native.resolve(true);
  assert.equal(await rem2, true);
  await assert.rejects(failingClear, /backend clear failed/);
  assert.equal(clearAttempts, 1);
  assert.throws(() => c2.apps.Apps.RemoveShortcut(one));
  await assert.rejects(c2.clear());
  assert.equal(c2.calls.filter(([k]) => k === "remove_shortcut").length, 1);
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
