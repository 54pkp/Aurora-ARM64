// Unit tests for P06b LSFG patch_tweaks bridge robustness.
import {test} from "node:test";
import assert from "node:assert/strict";
import {
  EMPTY_TWEAKS,
  DEFAULT_LSFG_TARGET_PLUGIN,
  normalizeTweaksPayload,
  validatePatchTweaksOps,
  extractGameTurnipMode,
  patchTweaks,
  createLsfgTweaksService,
} from "./lsfg_tweaks.js";
import {createBridge} from "./bridge.js";

test("P06b normalizeTweaksPayload falls back safely on null, undefined, non-object, and missing tweaks", () => {
  const throwing = {};
  Object.defineProperty(throwing, "tweaks", {get() { throw new Error("host fault"); }});

  for (const input of [null, undefined, false, true, 0, 42, "str", [], {}, {tweaks: null}, {tweaks: []}, {tweaks: "bad"}, throwing]) {
    const res = normalizeTweaksPayload(input);
    assert.ok(Object.isFrozen(res));
    assert.equal(res.valid, false);
    assert.equal(res.fallback, true);
    assert.deepEqual(res.tweaks, EMPTY_TWEAKS);
    assert.ok(res.warnings.length > 0);
  }
});

test("P06b normalizeTweaksPayload sanitizes missing/invalid subfields and blocks prototype pollution", () => {
  const rawGames = Object.create(null);
  rawGames["553420"] = {
    enabled: true,
    env: {TU_DEBUG: "sysmem", BAD_NAN: NaN, BAD_OBJ: {}, "CTRL\0KEY": "1", BAD_CTRL_VAL: "a\nb"},
  };
  rawGames["70300"] = {enabled: "true", env: ["not-an-object"]};
  rawGames["999"] = null;
  rawGames["__proto__"] = {enabled: true, env: {POLLUTED: "1"}};
  rawGames["constructor"] = {enabled: true, env: {POLLUTED: "1"}};

  const res = normalizeTweaksPayload({
    tweaks: {
      global: {env: {ENABLE_LSFG: "1", BAD_NUM: 123}},
      games: rawGames,
    },
  });
  assert.equal(res.valid, true);
  assert.deepEqual(res.tweaks.global.env, {ENABLE_LSFG: "1"});
  assert.deepEqual(res.tweaks.games["553420"], {enabled: true, env: {TU_DEBUG: "sysmem"}});
  // String "true" is NOT coerced to boolean true.
  assert.deepEqual(res.tweaks.games["70300"], {enabled: false, env: {}});
  assert.equal(Object.hasOwn(res.tweaks.games, "999"), false);
  assert.equal(Object.hasOwn(res.tweaks.games, "__proto__"), false);
  assert.equal(Object.hasOwn(res.tweaks.games, "constructor"), false);
  assert.ok(res.warnings.length >= 6);
});

test("P06b validatePatchTweaksOps falls back null/undefined to read [] and rejects malformed ops without throwing", () => {
  for (const empty of [undefined, null]) {
    const res = validatePatchTweaksOps(empty);
    assert.equal(res.valid, true);
    assert.equal(res.fallback, true);
    assert.deepEqual(res.ops, []);
    assert.equal(res.error, null);
  }

  // Non-array ops fail cleanly.
  for (const bad of [123, "bad", true, {}, {path: ["global", "env", "A"], value: "1"}]) {
    const res = validatePatchTweaksOps(bad);
    assert.equal(res.valid, false);
    assert.equal(res.error.code, "INVALID_OPS");
  }

  // Malformed individual op fields fail cleanly with index and code.
  const badOps = [
    [null],
    [[]],
    [{}],
    [{path: [], value: "1"}],
    [{path: ["other", "553420"], value: "1"}],
    [{path: ["games", "__proto__", "env"], value: "1"}],
    [{path: ["games", "553420", "env", "TU_DEBUG"]}],
    [{path: ["games", "553420", "env", "TU_DEBUG"], remove: "true"}],
    [{path: ["games", "553420", "env", "TU_DEBUG"], value: NaN}],
    [{path: ["games", "553420", "env", "TU_DEBUG"], value: Infinity}],
    [{path: ["games", "553420", "env", "TU_DEBUG"], value: undefined}],
    [{path: ["games", "553420", "env", "TU_DEBUG"], value: () => {}}],
    [{path: ["games", "553420", "env", "TU_DEBUG"], value: "bad\0val"}],
  ];
  for (const ops of badOps) {
    const res = validatePatchTweaksOps(ops);
    assert.equal(res.valid, false, `must reject ${JSON.stringify(ops)}`);
    assert.equal(res.error.code, "INVALID_OP_FIELD");
  }

  // Valid write and remove ops pass and are frozen.
  const ok = validatePatchTweaksOps([
    {path: ["games", "553420", "env", "TU_DEBUG"], value: "sysmem"},
    {path: ["games", "553420", "env", "OLD_VAR"], remove: true},
    {path: ["games", "553420", "enabled"], value: true},
  ]);
  assert.equal(ok.valid, true);
  assert.equal(ok.fallback, false);
  assert.equal(ok.ops.length, 3);
  assert.ok(Object.isFrozen(ok.ops[0]));
});

test("P06b patchTweaks never throws on RPC sync/async exceptions, backend errors, or corrupt replies", async () => {
  // Sync throw inside RPC.
  const syncFail = await patchTweaks(() => { throw new Error("sync bridge crash"); }, []);
  assert.equal(syncFail.ok, false);
  assert.deepEqual(syncFail.tweaks, EMPTY_TWEAKS);
  assert.equal(syncFail.error.code, "RPC_ERROR");
  assert.match(syncFail.error.message, /sync bridge crash/);

  // Async rejection with Error, timeout, string, and null.
  const asyncTimeout = await patchTweaks(() => Promise.reject(new Error("Decky request timed out")), []);
  assert.equal(asyncTimeout.ok, false);
  assert.equal(asyncTimeout.error.code, "RPC_TIMEOUT");
  assert.equal(asyncTimeout.error.retryable, true);

  const strReject = await patchTweaks(() => Promise.reject("permission denied by host"), []);
  assert.equal(strReject.ok, false);
  assert.equal(strReject.error.retryable, false);
  assert.deepEqual(strReject.tweaks, EMPTY_TWEAKS);

  const nullReject = await patchTweaks(() => Promise.reject(null), []);
  assert.equal(nullReject.ok, false);
  assert.equal(nullReject.error.code, "RPC_ERROR");
  assert.deepEqual(nullReject.tweaks, EMPTY_TWEAKS);

  // Missing RPC, readOnly writes, and disposed bridge fail safely without throwing.
  const noRpc = await patchTweaks(null, []);
  assert.equal(noRpc.ok, false);
  assert.equal(noRpc.error.code, "RPC_UNAVAILABLE");

  const roWrite = await patchTweaks(
    () => { throw new Error("must not call RPC"); },
    [{path: ["games", "553420", "env", "TU_DEBUG"], value: "gmem"}],
    {readOnly: true},
  );
  assert.equal(roWrite.ok, false);
  assert.equal(roWrite.error.code, "READ_ONLY");

  const disposed = await patchTweaks(() => ({tweaks: {global: {env: {}}, games: {}}}), [], {live: false});
  assert.equal(disposed.ok, false);
  assert.equal(disposed.error.code, "DISPOSED");

  // Null, primitive, and explicit backend error payloads never throw and return safe fallback tweaks.
  for (const badReply of [null, undefined, 42, "err", [], {}]) {
    const res = await patchTweaks(async () => badReply, []);
    assert.equal(res.ok, false);
    assert.equal(res.error.code, "INVALID_RESPONSE");
    assert.deepEqual(res.tweaks, EMPTY_TWEAKS);
  }

  const backendErr = await patchTweaks(async () => ({ok: false, error: "Armada Control busy"}), []);
  assert.equal(backendErr.ok, false);
  assert.equal(backendErr.error.code, "BACKEND_ERROR");
  assert.equal(backendErr.error.message, "Armada Control busy");
  assert.deepEqual(backendErr.tweaks, EMPTY_TWEAKS);
});

test("P06b createLsfgTweaksService respects Steam-parity default, strict mode, readOnly, and extracts Turnip mode", async () => {
  const calls = [];
  const bridge = createBridge({
    context: {language: "en", strictConsent: false},
    request(method, args) {
      calls.push([method, args]);
      const ops = args.args[0];
      if (ops.length === 0) {
        return {tweaks: {global: {env: {}}, games: {"553420": {enabled: true, env: {TU_DEBUG: "sysmem"}}}}};
      }
      return {tweaks: {global: {env: {}}, games: {"553420": {enabled: true, env: {TU_DEBUG: "gmem"}}}}};
    },
  });

  const svc = createLsfgTweaksService(bridge);
  const readRes = await svc.read();
  assert.equal(readRes.ok, true);
  assert.equal(readRes.tweaks.games["553420"].env.TU_DEBUG, "sysmem");
  assert.deepEqual(calls[0], ["call_plugin_method", {
    plugin: DEFAULT_LSFG_TARGET_PLUGIN,
    method: "patch_tweaks",
    args: [[]],
    legacy: false,
  }]);

  const mode = await svc.getGameTurnipMode(553420);
  assert.deepEqual(mode, {ok: true, appid: 553420, enabled: true, mode: "sysmem", valid: true, error: null});

  const writeRes = await svc.patch([{path: ["games", "553420", "env", "TU_DEBUG"], value: "gmem"}]);
  assert.equal(writeRes.ok, true);
  assert.equal(writeRes.tweaks.games["553420"].env.TU_DEBUG, "gmem");

  // Null ops falls back to read safely.
  const nullOps = await svc.patch(null);
  assert.equal(nullOps.ok, true);
  assert.equal(nullOps.fallback, true);

  // Read-only allows read but blocks writes cleanly.
  bridge.restrict();
  assert.equal((await svc.read()).ok, true);
  const blockedWrite = await svc.patch([{path: ["games", "553420", "env", "TU_DEBUG"], value: "sysmem"}]);
  assert.equal(blockedWrite.ok, false);
  assert.equal(blockedWrite.error.code, "READ_ONLY");

  // Disposal fails cleanly without throwing.
  bridge.dispose();
  const afterDispose = await svc.read();
  assert.equal(afterDispose.ok, false);
  assert.equal(afterDispose.error.code, "DISPOSED");

  // Strict consent mode blocks cross-plugin patch_tweaks cleanly without calling RPC.
  const strictCalls = [];
  const strictBridge = createBridge({
    context: {language: "en", strictConsent: true},
    request(...args) { strictCalls.push(args); return {}; },
  });
  const strictSvc = createLsfgTweaksService(strictBridge);
  const denied = await strictSvc.read();
  assert.equal(denied.ok, false);
  assert.equal(denied.error.code, "STRICT_CONSENT_DENIED");
  assert.equal(strictCalls.length, 0);

  // Conflicting TU_DEBUG tokens report unknown safely.
  const conflict = extractGameTurnipMode({tweaks: {global: {env: {}}, games: {"553420": {enabled: true, env: {TU_DEBUG: "sysmem,gmem"}}}}}, 553420);
  assert.equal(conflict.mode, "unknown");
  assert.equal(conflict.valid, false);
});

test("P06b.05/.06 createLsfgTweaksService routes panel capability, 60/120Hz linkage, and safe calibration restore", async () => {
  const calls = [];
  const live = {frame_len_120: 56, frame_len_60: 2006};
  const defaults = {frame_len_120: 56, frame_len_60: 2006};
  const bridge = createBridge({
    context: {language: "schinese", strictConsent: false},
    request(method, args) {
      calls.push([method, args]);
      if (method === "call_plugin_method" && args.plugin === DEFAULT_LSFG_TARGET_PLUGIN) {
        if (args.method === "get_device_config") return {panelCalibrationSupported: true};
        if (args.method === "get_panel_calibration") {
          return {supported: true, saved: {frame_len_120: null, frame_len_60: null}, live: {...live}, defaults: {...defaults}};
        }
        if (args.method === "get_panel_rate") return {hz: 120.08, attr: "frame_len_120"};
        if (args.method === "step_panel") {
          live[args.args[0]] += args.args[1] === "faster" ? -1 : 1;
          return {value: live[args.args[0]]};
        }
        if (args.method === "set_panel") {
          live[args.args[0]] = args.args[1];
          return true;
        }
      }
      throw new Error("unexpected call: " + method);
    },
  });

  const svc = createLsfgTweaksService(bridge, {
    getDisplayState: () => ({supportedRefreshRates: [60, 120], nRefreshRateHz: 120}),
    getPanelCalibrationSnapshot: () => ({
      supported: true,
      saved: {frame_len_120: null, frame_len_60: null},
      live: {...live},
      defaults: {...defaults},
    }),
  });

  const cap = await svc.getPanelCapability();
  assert.equal(cap.ok, true);
  assert.equal(cap.panelCalibrationSupported, true);

  const link120 = svc.getRefreshLinkage({baseFps: 60, multiplier: 2});
  assert.equal(link120.supported, true);
  assert.equal(link120.targetHz, 120);
  assert.equal(link120.activeAttr, "frame_len_120");
  assert.equal(link120.divisorPacingValid, true);
  assert.equal(link120.canRestoreCalibration, true);

  // Open session, mutate 120Hz timing, and restore ONLY frame_len_120 back to 56.
  const session = await svc.openPanelCalibrationSession();
  assert.equal(session.ok, true);
  await svc.panel.stepPanel("frame_len_120", "faster");
  assert.equal(live.frame_len_120, 55);
  const restored = await svc.restorePanelCalibration();
  assert.equal(restored.ok, true);
  assert.equal(restored.restored, true);
  assert.deepEqual(restored.writes, [{attr: "frame_len_120", value: 56}]);
  assert.equal(live.frame_len_120, 56);
  assert.equal(live.frame_len_60, 2006);

  // Hiding retires session baseline safely.
  await svc.openPanelCalibrationSession();
  svc.setPanelVisible(false);
  const hiddenRestore = await svc.restorePanelCalibration();
  assert.equal(hiddenRestore.ok, false);
  assert.equal(hiddenRestore.error.code, "PANEL_HIDDEN");

  // Strict mode denies cross-plugin panel capability and restore without dispatching RPC.
  const strictCalls = [];
  const strictBridge = createBridge({
    context: {language: "en", strictConsent: true},
    request(...a) { strictCalls.push(a); return {}; },
  });
  const strictSvc = createLsfgTweaksService(strictBridge);
  const strictCap = await strictSvc.getPanelCapability();
  assert.equal(strictCap.ok, false);
  assert.equal(strictCap.error.code, "STRICT_CONSENT_DENIED");
  assert.equal(strictCalls.length, 0);
});
