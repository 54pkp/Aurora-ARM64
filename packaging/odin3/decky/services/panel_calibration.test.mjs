// Unit tests for P02b.05 refresh-rate panel calibration and display-state sanitization.
import {test} from "node:test";
import assert from "node:assert/strict";
import {
  DEFAULT_REFRESH_HZ,
  MIN_REFRESH_HZ,
  MAX_REFRESH_HZ,
  DEFAULT_SUPPORTED_RATES,
  parseRefreshRate,
  normalizeSupportedRates,
  calibrateRefreshRate,
  normalizePanelCalibration,
  sanitizeDisplayState,
  sanitizePerfState,
} from "./panel_calibration.js";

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
