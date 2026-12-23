import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, statSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";

// Read only the exact pinned QA42 source; never import or execute the plugin
// bundle. No archived configuration, backend code, real API or transport.
const ARCHIVE_SHA = "4e4e29b1a30d0302e8d011577a8e6abb48d5d09f050ab444408fa5b6efc25e35";
const ARCHIVE_BYTES = 132168;
const archive = process.env.AURORA_P06B_LSFG_ARCHIVE;
const unavailable = !archive && "requires explicitly supplied QA42 lsfg-index.js";
function sliceUnique(text, start, end) {
  const at = text.indexOf(start);
  const stop = text.indexOf(end, at + start.length);
  assert.ok(at >= 0 && stop > at && text.lastIndexOf(start) === at
    && text.lastIndexOf(end) === stop, "unexpected archived source boundaries");
  return text.slice(at, stop);
}
function extractComponent(raw) {
  assert.equal(raw.length, ARCHIVE_BYTES, "unexpected archive size");
  assert.equal(createHash("sha256").update(raw).digest("hex"), ARCHIVE_SHA, "unexpected archive digest");
  return sliceUnique(raw.toString("utf8"), "function debugFlags(", "\n\nfunction outputPacingLabel(");
}
function component() {
  assert.equal(statSync(archive).size, ARCHIVE_BYTES);
  return extractComponent(readFileSync(archive));
}
const CONNECT_SOURCE = sliceUnique(
  readFileSync(new URL("host.jsx", import.meta.url), "utf8"),
  "function connect(version,name){", "\nfunction installStorageSync("
);

function isolated({ hostGuard = false, result, appid = 42 } = {}) {
  const ctx = vm.createContext(Object.create(null), {
    codeGeneration: { strings: false, wasm: false },
    microtaskMode: "afterEvaluate",
  });
  // All closures and data are created inside the realm. The narrow archive
  // fragment can see only these inert hooks, not external objects or Node.
  function run(code) { return vm.runInContext(code, ctx, {timeout: 500}); }
  run(CONNECT_SOURCE);
  run(component());
  run(
    "const fixtureResult = " + JSON.stringify(result ?? null) + ";\n" +
    "const fixtureAppId = " + JSON.stringify(appid) + ";\n" +
    "const exerciseRealGuard = " + JSON.stringify(hostGuard) + ";\n" +
    String.raw`
let alive = true;
const context = {name:"LSFG-VK + SGSR"};
const calls = {connect:[],guardErrors:[],read:0,deniedWrite:0,toasts:0};
const slots = [];
let cursor = 0, mounted = false, row;
const SP_REACT = {
  useState(initial) {
    const i = cursor++;
    if (!(i in slots)) slots[i] = initial;
    return [slots[i], next => { slots[i] = next; }];
  },
  useEffect(fn) { if (!mounted) { mounted = true; fn(); } },
};
const DFL = {DropdownItem:"DropdownItem"};
const SP_JSX = {jsx: (kind, props) => ({kind, ...props})};
const toaster = {toast: () => { calls.toasts++; }};
const window = {
  __DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit: {
    connect(version, name) {
      calls.connect.push([version, name]);
      if (exerciseRealGuard) { try { return connect(version, name); } catch (err) { calls.guardErrors.push(err.message); throw err; } }
      if (version !== 2 || name !== "Armada Control") throw Error("bad fixture route");
      return Object.freeze({async call(method, ...args) {
        if (method !== "patch_tweaks" || args.length !== 1 || !Array.isArray(args[0]))
          throw Error("bad fixture RPC");
        if (args[0].length !== 0) {
          calls.deniedWrite++;
          throw Error("fixture cannot write");
        }
        calls.read++;
        if (fixtureResult === null) throw Error("fixture read denied");
        return JSON.parse(JSON.stringify(fixtureResult));
      }});
    },
  },
};
function render() {
  cursor = 0;
  row = TurnipRenderPath({appId:fixtureAppId, gameName:"Fixture", lang:"en"});
}
function report() {
  return JSON.stringify({
    kind: row.kind, label: row.label, description: row.description,
    disabled: row.disabled, selected: row.selectedOption,
    options: row.rgOptions.map(o => [o.data,o.label]), hasOnChange: typeof row.onChange === "function",
    calls
  });
}
`);
  run("render()"); // microtasks complete at the evaluation boundary
  run("render()");
  return {
    report: () => JSON.parse(run("report()")),
    // This invokes only the isolated handler; the fake API always rejects
    // nonempty operations. No disk reads, edits or backend can occur.
    syntheticChange: mode => {
      run("row.onChange({data:" + JSON.stringify(mode) + "})");
      run("render()");
      return JSON.parse(run("report()"));
    },
    planOnly: (tweaks, mode) => JSON.parse(run(
      "JSON.stringify(turnipEnvChanges(" + JSON.stringify(tweaks)
      + ", fixtureAppId, " + JSON.stringify(mode) + "))")),
  };
}

const projected = (global = {}, games = {}) => ({
  read_only: true, selector_only: true,
  tweaks: {global: {env: global}, games},
});
const fixtureOptions = [["auto","Auto (Turnip chooses dynamically)"], ["sysmem","Force SYSMEM (shared memory)"], ["gmem","Force GMEM (GPU tile memory)"]];

test("archived Turnip code is hash pinned before any VM evaluation", () => {
  assert.throws(() => extractComponent(Buffer.alloc(ARCHIVE_BYTES)), /archive digest/);
  assert.throws(() => extractComponent(Buffer.alloc(1)), /archive size/);
});

test("actual current same-name host guard, API2 and API1: stock Turnip unavailable, no call", {skip: unavailable}, () => {
  const row = isolated({hostGuard:true}).report();
  assert.deepEqual(row.calls.connect, [[2,"Armada Control"],[1,"Armada Control"]]);
  assert.deepEqual(row.calls.guardErrors, Array(2).fill("Decky module identity mismatch"));
  assert.equal(row.calls.read, 0);
  assert.equal(row.calls.deniedWrite, 0);
  assert.equal(row.disabled, true);
  assert.equal(row.description, "Requires Armada Control with per-game environment support.");
  assert.deepEqual(row.options, fixtureOptions); // declared, not selectable
});

test("exact bounded read denial and no-game both remain disabled", {skip: unavailable}, () => {
  const denied = isolated().report();
  assert.equal(denied.calls.read, 1);
  assert.equal(denied.disabled, true);
  assert.equal(denied.description, "Requires Armada Control with per-game environment support.");
  const noGame = isolated({appid:0, result:projected()}).report();
  assert.deepEqual(noGame.calls.connect, []);
  assert.equal(noGame.disabled, true);
});

test("stock row can interpret selector-only synthetic readback, including disabled override", {skip: unavailable}, () => {
  const cases = [
    [projected(), "auto", false],
    [projected({TU_DEBUG:"sysmem"}), "sysmem", false],
    [projected({TU_DEBUG:"sysmem"}, {"42": {enabled:true, env:{TU_DEBUG:"gmem"}}}), "gmem", false],
    [projected({TU_DEBUG:"gmem"}, {"42": {enabled:true, env:{TU_DEBUG:null}}}), "auto", false],
    [projected({TU_DEBUG:"gmem"}, {"42": {enabled:true, env:{TU_DEBUG:""}}}), "auto", false],
    [projected({TU_DEBUG:"gmem"}, {"42": {enabled:false, env:{TU_DEBUG:"sysmem"}}}), "gmem", true],
  ];
  for (const [result, selected, disabled] of cases) {
    const row = isolated({result}).report();
    assert.equal(row.kind, "DropdownItem");
    assert.equal(row.label, "Turnip Rendering Path");
    assert.deepEqual(row.options, fixtureOptions);
    assert.equal(row.selected, selected);
    assert.equal(row.disabled, disabled);
    assert.equal(row.calls.read, 1);
    assert.equal(row.calls.deniedWrite, 0);
  }
});

test("read_only marker alone does NOT make the stock enabled dropdown read-only", {skip: unavailable}, () => {
  const f = isolated({result:projected({TU_DEBUG:"sysmem"})});
  const before = f.report();
  assert.equal(before.disabled, false);
  assert.equal(before.hasOnChange, true);
  const after = f.syntheticChange("gmem");
  assert.equal(after.calls.read, 2);
  assert.equal(after.calls.deniedWrite, 1);
  assert.equal(after.calls.toasts, 1);
  assert.equal(after.selected, "sysmem"); // no applied value
});

test("projected readback must NEVER seed a stock write plan: hidden flags would be lost", {skip: unavailable}, () => {
  const narrowed = projected({}, {"42": {enabled:true, env:{TU_DEBUG:"sysmem"}}});
  const f = isolated({result:narrowed});
  const syntheticFull = {global:{env:{}}, games:{"42":{enabled:true, env:{TU_DEBUG:"noubwc,sysmem"}}}};
  assert.deepEqual(f.planOnly(narrowed.tweaks, "gmem"), [
    {path:["games","42","env","TU_DEBUG"], value:"gmem"}
  ]);
  assert.deepEqual(f.planOnly(syntheticFull, "gmem"), [
    {path:["games","42","env","TU_DEBUG"], value:"noubwc,gmem"}
  ]);
  assert.equal(f.report().calls.deniedWrite, 0); // pure plans only
});
