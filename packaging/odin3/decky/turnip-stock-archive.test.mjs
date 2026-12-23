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

// An exact, in-memory review specimen, not a source patch applied to a
// plugin. The archive hash has already been checked. Keep stock labels and
// getTurnipMode; remove the foreign connector, write planner and handler.
function replaceUnique(text, old, next) {
  const at = text.indexOf(old);
  assert.ok(at >= 0 && at === text.lastIndexOf(old), "unexpected preview anchor");
  return text.slice(0, at) + next + text.slice(at + old.length);
}
function readOnlyPreviewComponent(source) {
  source = replaceUnique(source,
    sliceUnique(source, "function turnipEnvChanges(", "function TurnipRenderPath("), "");
  source = replaceUnique(source, "const [tweaks, setTweaks] = SP_REACT.useState(null);",
    "const currentScope = fixtureReadScope(appId); const [observed, setObserved] = SP_REACT.useState(null); "
    + "const matchesScope = currentScope !== null && observed?.scope === currentScope; "
    + "const tweaks = matchesScope ? observed.tweaks : null;");
  source = replaceUnique(source, "const [unavailable, setUnavailable] = SP_REACT.useState(false);",
    "const unavailable = matchesScope && observed.unavailable === true;");
  source = replaceUnique(source, sliceUnique(source, "    SP_REACT.useEffect(() => {", "    async function changeMode("),
    "    SP_REACT.useEffect(() => {\n        if (!currentScope) return;\n        let active = true;\n        void readReviewedFixture(appId, currentScope).then((next) => {\n            if (active && fixtureReadScope(appId) === currentScope)\n                setObserved({scope: currentScope, tweaks: next, unavailable: false});\n        }, () => {\n            if (active && fixtureReadScope(appId) === currentScope)\n                setObserved({scope: currentScope, tweaks: null, unavailable: true});\n        });\n        return () => { active = false; };\n    }, [appId, currentScope]);\n");
  source = replaceUnique(source,
    sliceUnique(source, "    async function changeMode(", "    const disabledByArmada ="), "");
  source = replaceUnique(source,
    "    return (SP_JSX.jsx(DFL.DropdownItem,",
    '    description = tweaks ? ((disabledByArmada ? (zh ? "Armada Control 游戏覆盖已禁用。" : "Game overrides are disabled in Armada Control.") : description) + (zh ? "（只读观察，不可更改）" : " (Read-only observation; cannot change)")) : '
    + '(zh ? "未取得已核验的只读观察。" : "Verified read-only observation unavailable.");\n'
    + "    return (SP_JSX.jsx(DFL.DropdownItem,");
  source = replaceUnique(source,
    'selectedOption: tweaks ? getTurnipMode(tweaks, appId) : "auto", disabled: !tweaks || busy || disabledByArmada, onChange: (option) => void changeMode(option.data)',
    'selectedOption: tweaks ? getTurnipMode(tweaks, appId) : null, strDefaultLabel: zh ? "未取得已核验的只读观察" : "Verified observation unavailable", disabled: true');
  assert.doesNotMatch(source, /patch_tweaks|patchTweaks|\.connect\(|turnipEnvChanges|onChange:|changeMode\(/);
  return source;
}

function isolated({ hostGuard = false, result, appid = 42, preview = false, approved = false, proofAppId = 42, lang = "en", deferPreview = false } = {}) {
  const ctx = vm.createContext(Object.create(null), {
    codeGeneration: { strings: false, wasm: false },
    microtaskMode: "afterEvaluate",
  });
  // All closures and data are created inside the realm. The narrow archive
  // fragment can see only these inert hooks, not external objects or Node.
  function run(code) { return vm.runInContext(code, ctx, {timeout: 500}); }
  run(CONNECT_SOURCE);
  run(preview ? readOnlyPreviewComponent(component()) : component());
  run(
    "let fixtureResult = " + JSON.stringify(result ?? null) + ";\n" +
    "const fixtureAppId = " + JSON.stringify(appid) + ";\n" +
    "let fixtureApproved = " + JSON.stringify(approved) + ";\n" +
    "let fixtureProofAppId = " + JSON.stringify(proofAppId) + ";\n" +
    "const fixtureLang = " + JSON.stringify(lang) + ";\n" +
    "const fixtureDeferPreview = " + JSON.stringify(deferPreview) + ";\n" +
    "const exerciseRealGuard = " + JSON.stringify(hostGuard) + ";\n" +
    String.raw`
let alive = true;
const context = {name:"LSFG-VK + SGSR"};
const calls = {connect:[],guardErrors:[],read:0,deniedWrite:0,toasts:0,previewReads:0};
const slots = [];
let cursor = 0, effectDeps, cleanupEffect, row;
let fixtureScope = Object.freeze({}); // fresh, synthetic observation epoch
const pendingPreview = [];
const SP_REACT = {
  useState(initial) {
    const i = cursor++;
    if (!(i in slots)) slots[i] = initial;
    return [slots[i], next => { slots[i] = next; }];
  },
  useEffect(fn, deps) {
    if (effectDeps && deps.length === effectDeps.length && deps.every((dep,i) => Object.is(dep, effectDeps[i]))) return;
    cleanupEffect?.();
    effectDeps = [...deps];
    cleanupEffect = fn();
  },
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
// Synthetic delivery seam: only a fixture proof for this host AppID can
// pass, and every other field must be the finite native selector shape.
// This is neither a capability issuer nor trusted observation provider.
function exact(obj, keys) {
  return !!obj && typeof obj === "object" && !Array.isArray(obj)
    && Object.keys(obj).length === keys.length && keys.every(k => Object.hasOwn(obj,k));
}
function leaf(env) {
  return exact(env, []) || (exact(env, ["TU_DEBUG"]) &&
    [null, "", "sysmem", "gmem"].includes(env.TU_DEBUG));
}
function fixtureReadScope(appId) {
  return fixtureApproved === true && appId === fixtureProofAppId && appId === fixtureAppId
    && Number.isSafeInteger(appId) && appId >= 1 && appId <= 0xffffffff ? fixtureScope : null;
}
async function readReviewedFixture(appId, scope) {
  if (scope === null || fixtureReadScope(appId) !== scope)
    throw Error("no admitted fixture observation");
  calls.previewReads++;
  const value = fixtureResult;
  if (!exact(value, ["read_only","selector_only","tweaks"])
      || value.read_only !== true || value.selector_only !== true
      || !exact(value.tweaks, ["global","games"])
      || !exact(value.tweaks.global, ["env"]) || !leaf(value.tweaks.global.env))
    throw Error("missing finite read-only shape");
  const games = value.tweaks.games;
  if (!exact(games, [])) {
    if (!exact(games, [String(appId)])) throw Error("wrong game");
    const own = games[String(appId)];
    if (!exact(own, ["enabled","env"]) || typeof own.enabled !== "boolean" || !leaf(own.env))
      throw Error("wrong selector leaf");
  }
  const prepared = JSON.parse(JSON.stringify(value.tweaks));
  if (fixtureDeferPreview) return new Promise(resolve => {
    // Deliberately let an earlier worker finish after revocation. Consumer
    // must refuse the stale delivery even if the same numeric AppID returns.
    pendingPreview.push(() => resolve(prepared));
  });
  return prepared;
}
function rotateFixture(result, approved, proofAppId) {
  fixtureScope = Object.freeze({});
  fixtureResult = result;
  fixtureApproved = approved;
  fixtureProofAppId = proofAppId;
}
function render() {
  cursor = 0;
  row = TurnipRenderPath({appId:fixtureAppId, gameName:"Fixture", lang:fixtureLang});
}
function report() {
  return JSON.stringify({
    kind: row.kind, label: row.label, description: row.description,
    disabled: row.disabled, selected: row.selectedOption, defaultLabel: row.strDefaultLabel,
    options: row.rgOptions.map(o => [o.data,o.label]), hasOnChange: typeof row.onChange === "function",
    calls
  });
}
`);
  run("render()"); // microtasks complete at the evaluation boundary
  run("render()");
  return {
    report: () => JSON.parse(run("report()")),
    rotatePreview: (next, admitted = false, game = appid) => {
      // Report during the first render, before the newly issued async
      // observation can settle: stale receipt must already be hidden.
      const before = JSON.parse(run("rotateFixture(" + JSON.stringify(next ?? null)
        + "," + JSON.stringify(admitted) + "," + JSON.stringify(game) + ");render();report()"));
      run("render()");
      return before;
    },
    finishPreview: i => {
      assert.equal(run("typeof pendingPreview[" + JSON.stringify(i) + "]"), "function");
      run("pendingPreview[" + JSON.stringify(i) + "]()");
      run("render()");
      return JSON.parse(run("report()"));
    },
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

test("review-only stock specimen preserves actual Chinese labels and typed selection, no write handler", {skip: unavailable}, () => {
  const f = isolated({
    preview: true, approved: true, hostGuard: true, lang: "zh",
    result: projected({TU_DEBUG:"sysmem"}, {"42":{enabled:true, env:{TU_DEBUG:"gmem"}}}),
  });
  const row = f.report();
  assert.equal(row.label, "Turnip 渲染路径");
  assert.deepEqual(row.options, [
    ["auto","自动（由 Turnip 动态选择）"],["sysmem","强制 SYSMEM（共享内存）"],
    ["gmem","强制 GMEM（GPU 片上内存）"],
  ]);
  assert.equal(row.selected, "gmem");
  assert.match(row.description, /只读观察，不可更改/);
  assert.equal(row.disabled, true);
  assert.equal(row.hasOnChange, false);
  assert.throws(() => f.syntheticChange("sysmem"), /onChange is not a function/);
  assert.equal(f.report().calls.previewReads, 1);
  assert.deepEqual(f.report().calls.connect, []);
  assert.equal(f.report().calls.read, 0);
  assert.equal(f.report().calls.deniedWrite, 0);
});

test("review-only specimen with absent proof or wrong host game shows no fabricated Auto", {skip: unavailable}, () => {
  for (const input of [
    {approved:false}, {approved:true, proofAppId:43},
    {approved:true, appid:0, proofAppId:0},
  ]) {
    const row = isolated({preview:true, hostGuard:true, result:projected(), ...input}).report();
    assert.equal(row.selected, null);
    assert.equal(row.description, "Verified read-only observation unavailable.");
    assert.equal(row.disabled, true);
    assert.equal(row.hasOnChange, false);
    assert.equal(row.calls.previewReads, 0);
    assert.deepEqual(row.calls.connect, []);
  }
});

test("review-only specimen refuses raw, wrong-game and malformed receipts, with no selected mode", {skip: unavailable}, () => {
  for (const result of [
    null, {tweaks:{global:{env:{}},games:{}}},
    {...projected(), read_only:false}, {...projected(), selector_only:false},
    {...projected(), authority:"not a proof"}, projected({TU_DEBUG:"noubwc,sysmem"}),
    projected({}, {"43":{enabled:true,env:{}}}),
    projected({}, {"42":{enabled:true,env:{OTHER:"private"}}}),
    projected({}, {"42":{enabled:"true",env:{}}}),
  ]) {
    const row = isolated({preview:true, approved:true, hostGuard:true, result}).report();
    assert.equal(row.selected, null);
    assert.equal(row.disabled, true);
    assert.equal(row.hasOnChange, false);
    assert.equal(row.calls.previewReads, 1);
    assert.deepEqual(row.calls.connect, []);
  }
});

test("verified preview distinguishes real disabled override from valid read-only observed Auto", {skip: unavailable}, () => {
  const disabled = isolated({preview:true, approved:true, result:
    projected({TU_DEBUG:"sysmem"}, {"42":{enabled:false,env:{TU_DEBUG:"gmem"}}})}).report();
  assert.equal(disabled.selected, "sysmem");
  assert.match(disabled.description, /Game overrides are disabled in Armada Control/);
  assert.match(disabled.description, /Read-only observation/);
  const explicitAuto = isolated({preview:true, approved:true, result:
    projected({TU_DEBUG:"gmem"}, {"42":{enabled:true,env:{TU_DEBUG:""}}})}).report();
  assert.equal(explicitAuto.selected, "auto");
  assert.doesNotMatch(explicitAuto.description, /Game overrides are disabled/);
  for (const row of [disabled,explicitAuto]) {
    assert.equal(row.disabled, true);
    assert.equal(row.hasOnChange, false);
    assert.deepEqual(row.calls.connect, []);
  }
});

test("retiring the reviewed epoch hides an already delivered mode immediately even with same appid", {skip: unavailable}, () => {
  const f = isolated({preview:true, approved:true, lang:"zh", result:projected({TU_DEBUG:"gmem"})});
  assert.equal(f.report().selected, "gmem");
  const closed = f.rotatePreview(null, false);
  assert.equal(closed.selected, null);
  assert.equal(closed.defaultLabel, "未取得已核验的只读观察");
  assert.equal(closed.calls.previewReads, 1);
  const pending = f.rotatePreview(projected({TU_DEBUG:"sysmem"}), true);
  assert.equal(pending.selected, null); // before the new delivery
  const current = f.report();
  assert.equal(current.selected, "sysmem");
  assert.equal(current.calls.previewReads, 2);
  assert.equal(current.disabled, true);
  assert.equal(current.hasOnChange, false);
  assert.deepEqual(current.calls.connect, []);
});

test("late old read cannot replace fresh same-game observation or resurrect a closed one", {skip: unavailable}, () => {
  const f = isolated({preview:true, approved:true, deferPreview:true, result:projected({TU_DEBUG:"gmem"})});
  assert.equal(f.report().selected, null);
  assert.equal(f.rotatePreview(projected({TU_DEBUG:"sysmem"}), true).selected, null);
  const newest = f.finishPreview(1);
  assert.equal(newest.selected, "sysmem");
  assert.equal(f.finishPreview(0).selected, "sysmem"); // older worker returns last
  assert.equal(f.rotatePreview(projected(), true).selected, null);
  assert.equal(f.rotatePreview(null, false).selected, null);
  const closed = f.finishPreview(2);
  assert.equal(closed.selected, null);
  assert.equal(closed.defaultLabel, "Verified observation unavailable");
  assert.equal(closed.calls.previewReads, 3);
  assert.deepEqual(closed.calls.connect, []);
  assert.equal(closed.calls.deniedWrite, 0);
});

test("a previously rejected receipt cannot poison or approve a replacement scope", {skip: unavailable}, () => {
  const f = isolated({preview:true, approved:true, result:{tweaks:{}}});
  assert.equal(f.report().selected, null);
  assert.equal(f.rotatePreview(projected({TU_DEBUG:"gmem"}), true).selected, null);
  const current = f.report();
  assert.equal(current.selected, "gmem");
  assert.match(current.description, /Read-only observation/);
  assert.doesNotMatch(current.description, /Requires Armada/);
  assert.equal(current.calls.previewReads, 2);
  assert.equal(current.hasOnChange, false);
});
