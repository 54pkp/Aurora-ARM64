// Unit tests for P02b.05 & P06b.05/.06 refresh-rate panel calibration and modal bridge.
import {test} from "node:test";
import assert from "node:assert/strict";
import {
  DEFAULT_REFRESH_HZ,
  MIN_REFRESH_HZ,
  MAX_REFRESH_HZ,
  DEFAULT_SUPPORTED_RATES,
  DEFAULT_ARMADA_PLUGIN,
  parseRefreshRate,
  parseRefreshRateMhz,
  extractDisplayModeRates,
  normalizeSupportedRates,
  calibrateRefreshRate,
  normalizePanelCalibration,
  normalizePanelRate,
  normalizeDeviceConfig,
  resolvePanelCalibrationCapability,
  sanitizeDisplayState,
  sanitizePerfState,
  computePanelModalState,
  refreshHzToPanelAttr,
  computeLsfgRefreshLinkage,
  createPanelCalibrationBridge,
} from "./panel_calibration.js";
import {createBridge} from "./bridge.js";

test("P02b.05 parseRefreshRate validates numbers, Hz strings, bounds, and rejects NaN/null/malformed", () => {
  assert.equal(parseRefreshRate(60), 60);
  assert.equal(parseRefreshRate(120), 120);
  assert.equal(parseRefreshRate(59.94), 59.94);
  assert.equal(parseRefreshRate("60"), 60);
  assert.equal(parseRefreshRate(" 120 Hz "), 120);
  assert.equal(parseRefreshRate("59.94hz"), 59.94);
  assert.equal(parseRefreshRate(MIN_REFRESH_HZ), MIN_REFRESH_HZ);
  assert.equal(parseRefreshRate(MAX_REFRESH_HZ), MAX_REFRESH_HZ);

  for (const invalid of [
    null, undefined, NaN, Infinity, -Infinity, 0, -0, -60, 1, 10, 23.99, 480.01, 9999,
    "", "   ", "Hz", "NaN", "Infinity", "60Hz extra", "0x3c", "60 120", "1e9", "-60Hz",
    true, false, {}, [], [60], Symbol("hz"), 60n,
  ]) {
    assert.equal(parseRefreshRate(invalid), null, `must reject ${String(invalid)}`);
  }

  assert.equal(parseRefreshRate(30, {minHz: 40, maxHz: 120}), null);
  assert.equal(parseRefreshRate(90, {minHz: 40, maxHz: 120}), 90);
});

test("P02b.05 normalizeSupportedRates filters garbage, deduplicates, sorts ascending, and falls back deterministically", () => {
  const clean = normalizeSupportedRates([120, 60, "90Hz", NaN, 60, null, undefined, -1, 0, 999, "bad", true, 45]);
  assert.ok(Object.isFrozen(clean));
  assert.deepEqual(clean, [45, 60, 90, 120]);

  // Empty or completely malformed inputs deterministically fall back to [60].
  for (const empty of [null, undefined, [], {}, "60,120", [NaN, null, -60, 0, 1000, "bad", false]]) {
    const res = normalizeSupportedRates(empty);
    assert.ok(Object.isFrozen(res));
    assert.deepEqual(res, [DEFAULT_REFRESH_HZ]);
  }

  // Custom fallbackRates and malformed fallbackHz guard.
  assert.deepEqual(normalizeSupportedRates([], {fallbackRates: DEFAULT_SUPPORTED_RATES}), [60, 120]);
  assert.deepEqual(normalizeSupportedRates([], {fallbackRates: [NaN], fallbackHz: NaN}), [DEFAULT_REFRESH_HZ]);
  assert.deepEqual(normalizeSupportedRates([], {fallbackHz: 90}), [90]);

  // Oversized candidate lists are safely bounded.
  const huge = Array.from({length: 500}, (_, i) => (i % 2 === 0 ? 60 : 120));
  assert.deepEqual(normalizeSupportedRates(huge), [60, 120]);
});

test("P02b.05 calibrateRefreshRate handles exact matches, discrete snapping, midpoint tie-breaking, and clamping", () => {
  const exact = calibrateRefreshRate(120, [120, 60]);
  assert.ok(Object.isFrozen(exact));
  assert.deepEqual(exact, {
    rate: 120,
    requested: 120,
    supportedRates: [60, 120],
    snapped: false,
    fallback: false,
    reason: "exact",
  });

  // Discrete snapping for fractional panel telemetry (59.94Hz -> 60Hz, 100Hz -> 120Hz).
  const snappedLow = calibrateRefreshRate(59.94, [60, 120]);
  assert.equal(snappedLow.rate, 60);
  assert.equal(snappedLow.snapped, true);
  assert.equal(snappedLow.fallback, false);
  assert.equal(snappedLow.reason, "clamped_low");

  const snappedMid = calibrateRefreshRate(100, [60, 120]);
  assert.equal(snappedMid.rate, 120);
  assert.equal(snappedMid.snapped, true);
  assert.equal(snappedMid.fallback, false);
  assert.equal(snappedMid.reason, "snapped");

  // Exact midpoint (90 between 60 and 120) breaks deterministically by tieBreak option.
  assert.equal(calibrateRefreshRate(90, [60, 120]).rate, 60);
  assert.equal(calibrateRefreshRate(90, [60, 120], {tieBreak: "lower"}).rate, 60);
  assert.equal(calibrateRefreshRate(90, [60, 120], {tieBreak: "higher"}).rate, 120);

  // Within physical sanity bounds [24, 480] but beyond panel limits -> clamps cleanly.
  const lowClamp = calibrateRefreshRate(30, [60, 120]);
  assert.equal(lowClamp.rate, 60);
  assert.equal(lowClamp.reason, "clamped_low");
  assert.equal(lowClamp.fallback, false);

  const highClamp = calibrateRefreshRate(240, [60, 120]);
  assert.equal(highClamp.rate, 120);
  assert.equal(highClamp.reason, "clamped_high");
  assert.equal(highClamp.fallback, false);
});

test("P02b.05 calibrateRefreshRate guards NaN/null/out-of-range/empty-supported with deterministic fallback", () => {
  for (const invalid of [null, undefined, NaN, Infinity, -Infinity, "", "bad", {}, [], true]) {
    const res = calibrateRefreshRate(invalid, [60, 120]);
    assert.equal(res.rate, 60);
    assert.equal(res.requested, null);
    assert.equal(res.fallback, true);
    assert.equal(res.reason, "invalid_rate");
  }

  for (const outOfRange of [-60, 0, 5, 23, 481, 9999]) {
    const res = calibrateRefreshRate(outOfRange, [60, 120]);
    assert.equal(res.rate, 60);
    assert.equal(res.requested, null);
    assert.equal(res.fallback, true);
    assert.equal(res.reason, "out_of_range");
  }

  // Fallback rate is always snapped into actual supportedRates (never returns unsupported 60 for [40, 90]).
  const snappedFallback = calibrateRefreshRate(NaN, [40, 90], {fallbackHz: 60});
  assert.equal(snappedFallback.rate, 40);
  assert.equal(snappedFallback.fallback, true);
  assert.deepEqual(snappedFallback.supportedRates, [40, 90]);

  // Empty or malformed supportedRates never guesses unverified rate 120; falls back deterministically.
  const emptySupported = calibrateRefreshRate(120, []);
  assert.equal(emptySupported.rate, 60);
  assert.equal(emptySupported.fallback, true);
  assert.equal(emptySupported.reason, "empty_supported_rates");
  assert.deepEqual(emptySupported.supportedRates, [60]);

  const poisonedSupported = calibrateRefreshRate(NaN, [NaN, null, -1, 9999], {fallbackHz: NaN});
  assert.equal(poisonedSupported.rate, 60);
  assert.equal(poisonedSupported.fallback, true);
  assert.equal(poisonedSupported.reason, "empty_supported_rates");
});

test("P02b.05 normalizePanelCalibration validates Armada calibration readback safely", () => {
  const valid = normalizePanelCalibration({
    supported: true,
    live: {frame_len_60: 2006, frame_len_120: 56},
    refresh_rate_hz: 119.98,
  });
  assert.equal(valid.supported, true);
  assert.equal(valid.valid, true);
  assert.deepEqual(valid.live, {frame_len_60: 2006, frame_len_120: 56});
  assert.equal(valid.calibration.rate, 120);
  assert.deepEqual(valid.calibration.supportedRates, [60, 120]);

  // Malformed supported flag, missing/NaN/overflow frame lengths, null, and throwing getters fail safely.
  const throwing = {};
  Object.defineProperty(throwing, "supported", {get() { throw new Error("boom"); }});
  for (const bad of [
    null, undefined, 42, [], {},
    {supported: "true", live: {frame_len_60: 2006, frame_len_120: 56}},
    {supported: true, live: {frame_len_60: NaN, frame_len_120: 56}},
    {supported: true, live: {frame_len_60: -1, frame_len_120: 56}},
    {supported: true, live: {frame_len_60: 2006, frame_len_120: 0x100000000}},
    {supported: true, live: {frame_len_60: 2006}},
    throwing,
  ]) {
    const res = normalizePanelCalibration(bad);
    assert.equal(res.supported, false);
    assert.equal(res.valid, false);
    assert.equal(res.live, null);
    assert.equal(res.calibration.rate, 60);
  }
});

test("P02b.05 sanitizeDisplayState and sanitizePerfState drop invalid refresh rates and snap supported modes", () => {
  assert.equal(sanitizeDisplayState(null), undefined);
  assert.equal(sanitizeDisplayState("bad"), undefined);
  assert.equal(sanitizeDisplayState([]), undefined);

  const valid = sanitizeDisplayState({
    uiScale: 1.25,
    width: 1920,
    height: 1080,
    flBrightness: 0.75,
    nRefreshRateHz: 59.94,
    supportedRefreshRates: [120, 60, NaN, -5, 999],
  });
  assert.deepEqual(valid, {
    uiScale: 1.25,
    width: 1920,
    height: 1080,
    flBrightness: 0.75,
    supportedRefreshRates: [60, 120],
    nRefreshRateHz: 60,
  });

  // Malformed nRefreshRateHz / flBrightness / uiScale are dropped without fabricating guesses.
  const scrubbed = sanitizeDisplayState({
    width: 1920,
    height: 1080,
    nRefreshRateHz: NaN,
    flBrightness: Infinity,
    uiScale: -2,
  });
  assert.deepEqual(scrubbed, {width: 1920, height: 1080});
  assert.equal(Object.hasOwn(scrubbed, "nRefreshRateHz"), false);

  const perfClean = sanitizePerfState({bFpsLimitEnabled: true, nOverlayLevel: 1, nRefreshRateHz: 120});
  assert.deepEqual(perfClean, {bFpsLimitEnabled: true, nOverlayLevel: 1, nRefreshRateHz: 120});

  const perfBadRate = sanitizePerfState({bFpsLimitEnabled: false, nRefreshRateHz: -60});
  assert.deepEqual(perfBadRate, {bFpsLimitEnabled: false});
  assert.equal(Object.hasOwn(perfBadRate, "nRefreshRateHz"), false);
  assert.equal(sanitizePerfState(null), undefined);
});

const ODIN3_STATUS = Object.freeze({
  supported: true,
  saved: {frame_len_120: null, frame_len_60: null},
  live: {frame_len_120: 56, frame_len_60: 2006},
  defaults: {frame_len_120: 56, frame_len_60: 2006},
});

const ODIN3_SWAY_MODES = Object.freeze([
  {width: 1080, height: 1920, refresh: 120000},
  {width: 1080, height: 1920, refresh: 60000},
]);

test("P02b.05 parseRefreshRateMhz and extractDisplayModeRates decode real Odin 3 Sway DSI-1 modes without fabricating 90Hz", () => {
  assert.equal(parseRefreshRateMhz(60000), 60);
  assert.equal(parseRefreshRateMhz(120000), 120);
  assert.equal(parseRefreshRateMhz(59940), 59.94);
  for (const bad of [null, undefined, NaN, Infinity, 0, -60000, 1000, 999999, "120000", true, {}]) {
    assert.equal(parseRefreshRateMhz(bad), null, `must reject mHz ${String(bad)}`);
  }

  const rates = extractDisplayModeRates(ODIN3_SWAY_MODES);
  assert.ok(Object.isFrozen(rates));
  assert.deepEqual(rates, [60, 120]);
  assert.equal(rates.includes(90), false);

  assert.deepEqual(extractDisplayModeRates([120000, 60000, 120000, NaN, -1, "60000"]), [60, 120]);
  assert.deepEqual(extractDisplayModeRates([]), []);
  assert.deepEqual(extractDisplayModeRates(null), []);
});

test("P02b.05 normalizePanelCalibration preserves defaults/saved/isSaved/isCalibrated and normalizePanelRate parses rate readback", () => {
  const factory = normalizePanelCalibration(ODIN3_STATUS);
  assert.equal(factory.supported, true);
  assert.deepEqual(factory.live, {frame_len_60: 2006, frame_len_120: 56});
  assert.deepEqual(factory.defaults, {frame_len_60: 2006, frame_len_120: 56});
  assert.deepEqual(factory.saved, {frame_len_60: null, frame_len_120: null});
  assert.equal(factory.isSaved, false);
  assert.equal(factory.isCalibrated, false);

  const liveTuned = normalizePanelCalibration({
    ...ODIN3_STATUS,
    live: {frame_len_120: 55, frame_len_60: 2006},
  });
  assert.equal(liveTuned.isSaved, false);
  assert.equal(liveTuned.isCalibrated, true);

  const savedTuned = normalizePanelCalibration({
    ...ODIN3_STATUS,
    saved: {frame_len_120: 55, frame_len_60: null},
    live: {frame_len_120: 55, frame_len_60: 2006},
  });
  assert.equal(savedTuned.isSaved, true);
  assert.equal(savedTuned.isCalibrated, true);
  assert.deepEqual(savedTuned.saved, {frame_len_60: null, frame_len_120: 55});

  const rate120 = normalizePanelRate({hz: 120.08, attr: "frame_len_120"});
  assert.deepEqual(rate120, {valid: true, hz: 120.08, attr: "frame_len_120", nominalHz: 120});

  const rate60 = normalizePanelRate({hz: 60.01, attr: "frame_len_60"});
  assert.deepEqual(rate60, {valid: true, hz: 60.01, attr: "frame_len_60", nominalHz: 60});

  const throwing = {};
  Object.defineProperty(throwing, "hz", {get() { throw new Error("boom"); }});
  for (const bad of [
    null, undefined, [], {},
    {hz: 120, attr: "frame_len_90"},
    {hz: NaN, attr: "frame_len_120"},
    {hz: -60, attr: "frame_len_60"},
    throwing,
  ]) {
    const res = normalizePanelRate(bad);
    assert.equal(res.valid, false);
  }
});

test("P02b.05 normalizeDeviceConfig and resolvePanelCalibrationCapability enforce strict types and zero fake hardware", () => {
  // Malformed truthy strings like "false" or numbers must NEVER enable calibration.
  for (const badVal of ["false", "true", 1, 0, {}, [], null]) {
    const dev = normalizeDeviceConfig({panelCalibrationSupported: badVal, chargingFanSupported: true, chargingFanPwm: 128});
    assert.equal(dev.panelCalibrationSupported, false);
    assert.equal(dev.panelCalibrationFieldValid, false);
    assert.equal(dev.panelCalibrationFieldClass, "wrong-type");
    assert.equal(dev.chargingFanSupported, true);
    assert.equal(dev.chargingFanPwm, 128);
  }

  // Non-Odin host with generic 60/120Hz monitor (NO panelCalibration) MUST stay panelCalibrationSupported === false.
  const nonOdin = resolvePanelCalibrationCapability({
    displayState: {width: 1920, height: 1080, supportedRefreshRates: [60, 120], nRefreshRateHz: 120},
  });
  assert.equal(nonOdin.panelCalibrationSupported, false);
  assert.equal(nonOdin.source, "unavailable");
  assert.deepEqual(nonOdin.supportedRates, [60, 120]);
  assert.equal(nonOdin.live, null);

  // Explicit hardware unsupported status overrides any mistaken deviceConfig true.
  const explicitUnsupported = resolvePanelCalibrationCapability({
    deviceConfig: {panelCalibrationSupported: true},
    panelCalibration: {supported: false},
  });
  assert.equal(explicitUnsupported.panelCalibrationSupported, false);
  assert.equal(explicitUnsupported.source, "panel_calibration");
  assert.equal(explicitUnsupported.reconciled, true);

  // Real Odin 3 native panelCalibration reconciles a stale/failed deviceConfig false.
  const reconciledOdin = resolvePanelCalibrationCapability({
    deviceConfig: {panelCalibrationSupported: false},
    panelCalibration: ODIN3_STATUS,
    displayState: {modes: ODIN3_SWAY_MODES, currentMode: {width: 1080, height: 1920, refresh: 120000}},
  });
  assert.equal(reconciledOdin.panelCalibrationSupported, true);
  assert.equal(reconciledOdin.source, "panel_calibration");
  assert.equal(reconciledOdin.reconciled, true);
  assert.deepEqual(reconciledOdin.supportedRates, [60, 120]);
  assert.equal(reconciledOdin.currentRefreshRateHz, 120);
  assert.deepEqual(reconciledOdin.live, {frame_len_60: 2006, frame_len_120: 56});
  assert.deepEqual(reconciledOdin.defaults, {frame_len_60: 2006, frame_len_120: 56});

  // sanitizeDisplayState parses Sway mHz modes and panelCalibration while dropping mistyped panelCalibrationSupported.
  const sanitizedOdin = sanitizeDisplayState({
    width: 1080,
    height: 1920,
    modes: ODIN3_SWAY_MODES,
    currentMode: {width: 1080, height: 1920, refresh: 120000},
    panelCalibration: ODIN3_STATUS,
  });
  assert.deepEqual(sanitizedOdin.supportedRefreshRates, [60, 120]);
  assert.equal(sanitizedOdin.nRefreshRateHz, 120);
  assert.equal(sanitizedOdin.panelCalibrationSupported, true);
  assert.deepEqual(sanitizedOdin.panelCalibration.live, {frame_len_60: 2006, frame_len_120: 56});

  const strippedBadFlag = sanitizeDisplayState({
    width: 1920,
    height: 1080,
    panelCalibrationSupported: "false",
  });
  assert.equal(Object.hasOwn(strippedBadFlag, "panelCalibrationSupported"), false);
});

test("P02b.05 computePanelModalState derives Armada PanelCalibrationModal offset, headline, and button gates", () => {
  // Factory baseline at 120Hz: offset = +0, Reset disabled, Save enabled.
  const atDefault = computePanelModalState({
    calibration: ODIN3_STATUS,
    rate: {hz: 120.08, attr: "frame_len_120"},
  });
  assert.equal(atDefault.supported, true);
  assert.equal(atDefault.attr, "frame_len_120");
  assert.equal(atDefault.nominalHz, 120);
  assert.equal(atDefault.measuredHz, 120.08);
  assert.equal(atDefault.offset, 0);
  assert.equal(atDefault.headline, "+0");
  assert.equal(atDefault.controlsDisabled, false);
  assert.equal(atDefault.saveDisabled, false);
  assert.equal(atDefault.resetDisabled, true);

  // Lower frame_len => faster refresh (+2); higher frame_len => slower (−3).
  const faster = computePanelModalState({
    calibration: {...ODIN3_STATUS, live: {frame_len_120: 54, frame_len_60: 2006}},
    rate: {hz: 120.22, attr: "frame_len_120"},
  });
  assert.equal(faster.offset, 2);
  assert.equal(faster.headline, "+2");
  assert.equal(faster.resetDisabled, false);

  const slower = computePanelModalState({
    calibration: {...ODIN3_STATUS, live: {frame_len_120: 56, frame_len_60: 2009}},
    rate: {hz: 59.91, attr: "frame_len_60"},
    rangeEnd: "slower",
  });
  assert.equal(slower.offset, -3);
  assert.equal(slower.headline, "\u22123");
  assert.equal(slower.stepSlowerDisabled, true);
  assert.equal(slower.stepFasterDisabled, false);

  // Missing rate or busy state disables controls & save.
  const measuring = computePanelModalState({calibration: ODIN3_STATUS, rate: null, busy: "measuring"});
  assert.equal(measuring.controlsDisabled, true);
  assert.equal(measuring.saveDisabled, true);
  assert.equal(measuring.headline, "-");
});

test("P06b.05/.06 computeLsfgRefreshLinkage maps 60/120Hz cleanly and never fabricates 90Hz", () => {
  assert.equal(refreshHzToPanelAttr(60), "frame_len_60");
  assert.equal(refreshHzToPanelAttr(120), "frame_len_120");
  assert.equal(refreshHzToPanelAttr(90), null);

  const link120 = computeLsfgRefreshLinkage({
    baseFps: 60,
    multiplier: 2,
    supportedRates: [60, 120],
    currentHz: 120,
    panelCalibration: ODIN3_STATUS,
  });
  assert.equal(link120.supported, true);
  assert.equal(link120.targetHz, 120);
  assert.equal(link120.snapped, false);
  assert.equal(link120.divisorPacingValid, true);
  assert.equal(link120.activeAttr, "frame_len_120");
  assert.equal(link120.activeAttrLive, 56);
  assert.equal(link120.activeAttrDefault, 56);
  assert.equal(link120.canRestoreCalibration, true);

  const link60 = computeLsfgRefreshLinkage({
    baseFps: 30,
    multiplier: 2,
    supportedRates: [60, 120],
    currentHz: 60,
    panelCalibration: ODIN3_STATUS,
  });
  assert.equal(link60.targetHz, 60);
  assert.equal(link60.activeAttr, "frame_len_60");
  assert.equal(link60.activeAttrLive, 2006);
  assert.equal(link60.divisorPacingValid, true);

  // 45fps x 2 = 90Hz is NOT enumerated on Odin 3 -> snaps cleanly to discrete [60, 120], never invents 90Hz.
  const no90 = computeLsfgRefreshLinkage({
    baseFps: 45,
    multiplier: 2,
    supportedRates: [60, 120],
    panelCalibration: ODIN3_STATUS,
  });
  assert.equal(no90.snapped, true);
  assert.deepEqual(no90.supportedRates, [60, 120]);
  assert.ok(no90.targetHz === 60 || no90.targetHz === 120);

  // Empty supportedRates fails closed without guessing hardware.
  const none = computeLsfgRefreshLinkage({baseFps: 60, multiplier: 2, supportedRates: []});
  assert.equal(none.supported, false);
  assert.equal(none.reason, "no_supported_rates");
  assert.equal(none.targetHz, null);
  assert.equal(none.canRestoreCalibration, false);
});

test("P02b.05 createPanelCalibrationBridge handles modal open, step, safe Cancel restore, Save, Reset, hide, and readOnly", async () => {
  const calls = [];
  let live = {frame_len_120: 56, frame_len_60: 2006};
  let saved = {frame_len_120: null, frame_len_60: null};
  let rateAttr = "frame_len_120";
  let rateHz = 120.08;
  let deviceReply = {panelCalibrationSupported: false, chargingFanSupported: true, chargingFanPwm: 100};
  let failReadback = false;

  const bridge = createBridge({
    context: {language: "schinese", strictConsent: false},
    request(method, args) {
      calls.push([method, args]);
      if (method === "get_device_config") return deviceReply;
      if (method === "get_panel_calibration") {
        if (failReadback) throw new Error("helper failed");
        return {supported: true, saved: {...saved}, live: {...live}, defaults: {frame_len_120: 56, frame_len_60: 2006}};
      }
      if (method === "get_panel_rate") return {hz: rateHz, attr: rateAttr};
      if (method === "step_panel") {
        const [attr, dir] = args;
        live[attr] += dir === "faster" ? -1 : 1;
        rateHz = attr === "frame_len_120" ? 120.15 : 60.05;
        return {value: live[attr], hz: rateHz};
      }
      if (method === "set_panel") {
        const [attr, val] = args;
        live[attr] = val;
        return true;
      }
      if (method === "save_panel") {
        const [attr] = args;
        saved[attr] = live[attr];
        return {saved: {...saved}};
      }
      if (method === "calibrate_panel") {
        live.frame_len_120 = 55;
        rateHz = 120.0;
        return {hz: 120.0};
      }
      throw new Error("unexpected method: " + method);
    },
  });

  const panelBridge = createPanelCalibrationBridge(bridge, {
    getDisplayState: () => ({modes: ODIN3_SWAY_MODES, currentMode: {width: 1080, height: 1920, refresh: 120000}}),
    getPanelCalibrationSnapshot: () => ODIN3_STATUS,
  });

  // Reconciles stale deviceConfig=false against verified Odin 3 native panelCalibration snapshot.
  const dev = await panelBridge.getDeviceConfig();
  assert.equal(dev.ok, true);
  assert.equal(dev.panelCalibrationSupported, true);
  assert.equal(dev.capability.reconciled, true);

  // Open modal -> unchanged Cancel produces ZERO set_panel writes.
  const open1 = await panelBridge.openModalSession();
  assert.equal(open1.ok, true);
  assert.equal(panelBridge.hasBaseline, true);
  assert.equal(open1.modalState.measuredHz, 120.08);
  assert.equal(open1.modalState.offset, 0);
  const cancelUnchanged = await panelBridge.cancelAndRestore();
  assert.equal(cancelUnchanged.ok, true);
  assert.equal(cancelUnchanged.restored, true);
  assert.deepEqual(cancelUnchanged.writes, []);
  assert.equal(panelBridge.hasBaseline, false);

  // Duplicate Cancel refuses replay cleanly.
  const dupCancel = await panelBridge.cancelAndRestore();
  assert.equal(dupCancel.ok, false);
  assert.equal(dupCancel.error.code, "NO_BASELINE");

  // Open modal -> step frame_len_120 faster (56 -> 55) -> Cancel restores ONLY frame_len_120 to 56 (0 writes to frame_len_60).
  await panelBridge.openModalSession();
  const stepped = await panelBridge.stepPanel("frame_len_120", "faster");
  assert.equal(stepped.ok, true);
  assert.equal(live.frame_len_120, 55);
  const cancelRestored = await panelBridge.cancelAndRestore();
  assert.equal(cancelRestored.ok, true);
  assert.equal(cancelRestored.restored, true);
  assert.deepEqual(cancelRestored.writes, [{attr: "frame_len_120", value: 56}]);
  assert.equal(live.frame_len_120, 56);
  assert.equal(live.frame_len_60, 2006);

  // Failed live readback during Cancel MUST block all set_panel writes (no blind two-attr overwrite).
  await panelBridge.openModalSession();
  await panelBridge.stepPanel("frame_len_120", "faster");
  const setCallsBefore = calls.filter(([m]) => m === "set_panel").length;
  failReadback = true;
  const blockedCancel = await panelBridge.cancelAndRestore();
  assert.equal(blockedCancel.ok, false);
  assert.equal(blockedCancel.restored, false);
  assert.equal(blockedCancel.error.code, "NO_LIVE_READBACK");
  assert.deepEqual(blockedCancel.writes, []);
  assert.equal(calls.filter(([m]) => m === "set_panel").length, setCallsBefore);
  failReadback = false;

  // Reset returns frame_len_120 from 55 back to factory 56, then skips when already equal.
  const reset1 = await panelBridge.resetPanel("frame_len_120");
  assert.equal(reset1.ok, true);
  assert.equal(reset1.skipped, false);
  assert.equal(live.frame_len_120, 56);
  await panelBridge.getPanelCalibration();
  const reset2 = await panelBridge.resetPanel("frame_len_120");
  assert.equal(reset2.ok, true);
  assert.equal(reset2.skipped, true);

  // Auto-calibrate + Save retires baseline so later Cancel cannot undo saved value.
  await panelBridge.openModalSession();
  const auto = await panelBridge.calibratePanel();
  assert.equal(auto.ok, true);
  assert.equal(live.frame_len_120, 55);
  const savedRes = await panelBridge.savePanel("frame_len_120");
  assert.equal(savedRes.ok, true);
  assert.equal(saved.frame_len_120, 55);
  assert.equal(panelBridge.hasBaseline, false);
  assert.equal((await panelBridge.cancelAndRestore()).error.code, "NO_BASELINE");

  // Hiding the view retires armed baseline and blocks writes.
  await panelBridge.openModalSession();
  assert.equal(panelBridge.hasBaseline, true);
  panelBridge.setVisible(false);
  assert.equal(panelBridge.hasBaseline, false);
  assert.equal((await panelBridge.stepPanel("frame_len_120", "faster")).error.code, "PANEL_HIDDEN");
  assert.equal((await panelBridge.openModalSession()).error.code, "PANEL_HIDDEN");
  panelBridge.setVisible(true);

  // Invalid attr / direction / value reject without dispatching RPC.
  const callsBeforeBad = calls.length;
  assert.equal((await panelBridge.stepPanel("frame_len_90", "faster")).error.code, "INVALID_ATTR");
  assert.equal((await panelBridge.stepPanel("frame_len_120", "turbo")).error.code, "INVALID_DIRECTION");
  assert.equal((await panelBridge.setPanel("frame_len_120", -1)).error.code, "INVALID_VALUE");
  assert.equal((await panelBridge.savePanel("bad")).error.code, "INVALID_ATTR");
  assert.equal(calls.length, callsBeforeBad);

  // Read-only mode permits reads but blocks all writes cleanly.
  bridge.restrict();
  assert.equal((await panelBridge.getPanelCalibration()).ok, true);
  assert.equal((await panelBridge.stepPanel("frame_len_120", "faster")).error.code, "READ_ONLY");
  assert.equal((await panelBridge.savePanel("frame_len_120")).error.code, "READ_ONLY");

  // Disposal blocks all calls cleanly.
  bridge.dispose();
  assert.equal((await panelBridge.getPanelCalibration()).error.code, "DISPOSED");
  assert.equal((await panelBridge.cancelAndRestore()).error.code, "DISPOSED");
});

test("P06b.05/.06 cross-plugin createPanelCalibrationBridge routes via call_plugin_method in Steam-parity mode and blocks strict mode", async () => {
  const calls = [];
  const bridge = createBridge({
    context: {language: "en", strictConsent: false},
    request(method, args) {
      calls.push([method, args]);
      if (method === "call_plugin_method" && args.plugin === DEFAULT_ARMADA_PLUGIN) {
        if (args.method === "get_device_config") return {panelCalibrationSupported: true};
        if (args.method === "get_panel_calibration") return ODIN3_STATUS;
        if (args.method === "get_panel_rate") return {hz: 120.08, attr: "frame_len_120"};
      }
      throw new Error("unexpected cross-plugin call");
    },
  });

  const peer = createPanelCalibrationBridge(bridge, {crossPlugin: true});
  const cap = await peer.getDeviceConfig();
  assert.equal(cap.ok, true);
  assert.equal(cap.panelCalibrationSupported, true);
  assert.deepEqual(calls[0], ["call_plugin_method", {
    plugin: DEFAULT_ARMADA_PLUGIN,
    method: "get_device_config",
    args: [],
    legacy: false,
  }]);

  const open = await peer.openModalSession();
  assert.equal(open.ok, true);
  assert.equal(open.modalState.attr, "frame_len_120");
  assert.equal((await peer.cancelAndRestore()).restored, true);

  // Strict consent mode blocks cross-plugin panel RPC with ZERO calls dispatched.
  const strictCalls = [];
  const strictBridge = createBridge({
    context: {language: "en", strictConsent: true},
    request(...a) { strictCalls.push(a); return {}; },
  });
  const strictPeer = createPanelCalibrationBridge(strictBridge, {crossPlugin: true});
  const denied = await strictPeer.getDeviceConfig();
  assert.equal(denied.ok, false);
  assert.equal(denied.panelCalibrationSupported, false);
  assert.equal(denied.error.code, "STRICT_CONSENT_DENIED");
  assert.equal(strictCalls.length, 0);
});
