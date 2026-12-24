// Refresh-rate panel calibration and display-state sanitization (P02b.05).
// Pure deterministic helpers: never synthesize unverified panel capabilities,
// never emit NaN/Infinity/out-of-range refresh rates, and always fall back cleanly.

export const DEFAULT_REFRESH_HZ = 60;
export const MIN_REFRESH_HZ = 24;
export const MAX_REFRESH_HZ = 480;
export const DEFAULT_SUPPORTED_RATES = Object.freeze([60, 120]);

const MAX_SUPPORTED_RATE_ITEMS = 128;
const PANEL_ATTRS = Object.freeze(["frame_len_60", "frame_len_120"]);
const PANEL_FRAME_LEN_MAX = 0xffffffff;
const RATE_STRING_RE = /^([+-]?\d+(?:\.\d{1,4})?)(?:\s*hz)?$/i;

function resolveBounds(options) {
  const opts = options && typeof options === "object" ? options : {};
  const rawMin = typeof opts.minHz === "number" && Number.isFinite(opts.minHz) && opts.minHz > 0
    ? opts.minHz
    : MIN_REFRESH_HZ;
  const rawMax = typeof opts.maxHz === "number" && Number.isFinite(opts.maxHz) && opts.maxHz >= rawMin
    ? opts.maxHz
    : Math.max(MAX_REFRESH_HZ, rawMin);
  return {minHz: rawMin, maxHz: rawMax};
}

function roundRate(value) {
  return Math.round(value * 100) / 100;
}

function parseNumericCandidate(raw) {
  if (typeof raw === "number") {
    return Number.isFinite(raw) ? raw : null;
  }
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (!trimmed || trimmed.length > 32) return null;
    const match = RATE_STRING_RE.exec(trimmed);
    if (!match) return null;
    const parsed = Number(match[1]);
    return Number.isFinite(parsed) ? parsed : null;
  }
  return null;
}

// Parse a refresh rate in Hz. Rejects null, undefined, booleans, objects,
// NaN, Infinity, malformed strings, and values outside [minHz, maxHz].
export function parseRefreshRate(raw, options = {}) {
  const {minHz, maxHz} = resolveBounds(options);
  const numeric = parseNumericCandidate(raw);
  if (numeric === null) return null;
  const normalized = roundRate(numeric);
  if (normalized < minHz || normalized > maxHz) return null;
  return normalized;
}

function extractValidRates(rawRates, bounds) {
  if (!Array.isArray(rawRates)) return [];
  const limit = Math.min(rawRates.length, MAX_SUPPORTED_RATE_ITEMS);
  const seen = new Set();
  for (let i = 0; i < limit; i++) {
    const rate = parseRefreshRate(rawRates[i], bounds);
    if (rate !== null) seen.add(rate);
  }
  return [...seen].sort((a, b) => a - b);
}

// Normalize a discrete list of panel-supported refresh rates.
// Removes NaN/null/malformed/out-of-range/duplicate entries and sorts ascending.
// When empty or malformed, returns deterministic fallback rates.
export function normalizeSupportedRates(rawRates, options = {}) {
  const bounds = resolveBounds(options);
  const valid = extractValidRates(rawRates, bounds);
  if (valid.length > 0) return Object.freeze(valid);
  const opts = options && typeof options === "object" ? options : {};
  if (opts.fallbackRates !== undefined) {
    const fallback = extractValidRates(opts.fallbackRates, bounds);
    if (fallback.length > 0) return Object.freeze(fallback);
  }
  const fallbackHz = parseRefreshRate(opts.fallbackHz, bounds) ?? DEFAULT_REFRESH_HZ;
  return Object.freeze([fallbackHz]);
}

function snapToDiscrete(target, rates, tieBreak) {
  let best = rates[0];
  let bestDiff = Math.abs(target - best);
  for (let i = 1; i < rates.length; i++) {
    const candidate = rates[i];
    const diff = Math.abs(target - candidate);
    if (diff < bestDiff - 1e-9) {
      best = candidate;
      bestDiff = diff;
    } else if (Math.abs(diff - bestDiff) <= 1e-9 && tieBreak === "higher") {
      best = candidate;
    }
  }
  return best;
}

// Calibrate a requested/measured refresh rate against discrete panel modes.
// Always returns a frozen structured result with a valid finite positive rate.
export function calibrateRefreshRate(requested, supportedRates, options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  const bounds = resolveBounds(opts);
  const tieBreak = opts.tieBreak === "higher" ? "higher" : "lower";
  const safeFallbackHz = parseRefreshRate(opts.fallbackHz, bounds)
    ?? parseRefreshRate(DEFAULT_REFRESH_HZ, bounds)
    ?? bounds.minHz;

  const extracted = extractValidRates(supportedRates, bounds);
  if (extracted.length === 0) {
    const fallbackRates = opts.fallbackRates !== undefined
      ? extractValidRates(opts.fallbackRates, bounds)
      : [];
    const rates = Object.freeze(fallbackRates.length > 0 ? fallbackRates : [safeFallbackHz]);
    const numericCandidate = parseNumericCandidate(requested);
    const parsedRequested = numericCandidate !== null && roundRate(numericCandidate) >= bounds.minHz
      && roundRate(numericCandidate) <= bounds.maxHz
      ? roundRate(numericCandidate)
      : null;
    const rate = fallbackRates.length > 0 && parsedRequested !== null
      ? snapToDiscrete(parsedRequested, rates, tieBreak)
      : snapToDiscrete(safeFallbackHz, rates, tieBreak);
    return Object.freeze({
      rate,
      requested: parsedRequested,
      supportedRates: rates,
      snapped: parsedRequested === null || rate !== parsedRequested,
      fallback: true,
      reason: "empty_supported_rates",
    });
  }

  const rates = Object.freeze(extracted);
  const numericCandidate = parseNumericCandidate(requested);
  if (numericCandidate === null) {
    const rate = snapToDiscrete(safeFallbackHz, rates, tieBreak);
    return Object.freeze({
      rate,
      requested: null,
      supportedRates: rates,
      snapped: true,
      fallback: true,
      reason: "invalid_rate",
    });
  }

  const normalized = roundRate(numericCandidate);
  if (normalized < bounds.minHz || normalized > bounds.maxHz) {
    const rate = snapToDiscrete(safeFallbackHz, rates, tieBreak);
    return Object.freeze({
      rate,
      requested: null,
      supportedRates: rates,
      snapped: true,
      fallback: true,
      reason: "out_of_range",
    });
  }

  if (rates.includes(normalized)) {
    return Object.freeze({
      rate: normalized,
      requested: normalized,
      supportedRates: rates,
      snapped: false,
      fallback: false,
      reason: "exact",
    });
  }

  if (normalized < rates[0]) {
    return Object.freeze({
      rate: rates[0],
      requested: normalized,
      supportedRates: rates,
      snapped: true,
      fallback: false,
      reason: "clamped_low",
    });
  }

  if (normalized > rates[rates.length - 1]) {
    return Object.freeze({
      rate: rates[rates.length - 1],
      requested: normalized,
      supportedRates: rates,
      snapped: true,
      fallback: false,
      reason: "clamped_high",
    });
  }

  const snapped = snapToDiscrete(normalized, rates, tieBreak);
  return Object.freeze({
    rate: snapped,
    requested: normalized,
    supportedRates: rates,
    snapped: true,
    fallback: false,
    reason: "snapped",
  });
}

function validPanelFrameLen(value) {
  return Number.isSafeInteger(value) && value >= 0 && value <= PANEL_FRAME_LEN_MAX;
}

// Safely normalize Armada Control's panel calibration payload
// ({ supported, live: { frame_len_60, frame_len_120 }, ... }).
export function normalizePanelCalibration(raw, options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  try {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      return Object.freeze({
        supported: false,
        valid: false,
        live: null,
        calibration: calibrateRefreshRate(null, null, opts),
      });
    }
    const supported = Object.hasOwn(raw, "supported") && raw.supported === true;
    const rawLive = Object.hasOwn(raw, "live") ? raw.live : null;
    let live = null;
    if (supported && rawLive && typeof rawLive === "object" && !Array.isArray(rawLive)
        && PANEL_ATTRS.every(attr => Object.hasOwn(rawLive, attr) && validPanelFrameLen(rawLive[attr]))) {
      live = Object.freeze({
        frame_len_60: rawLive.frame_len_60,
        frame_len_120: rawLive.frame_len_120,
      });
    }
    const rawRates = Object.hasOwn(raw, "supportedRates")
      ? raw.supportedRates
      : Object.hasOwn(raw, "supported_rates")
        ? raw.supported_rates
        : (live ? DEFAULT_SUPPORTED_RATES : null);
    const rawRate = Object.hasOwn(raw, "nRefreshRateHz")
      ? raw.nRefreshRateHz
      : Object.hasOwn(raw, "refreshRateHz")
        ? raw.refreshRateHz
        : Object.hasOwn(raw, "refresh_rate_hz")
          ? raw.refresh_rate_hz
          : null;
    const calibration = calibrateRefreshRate(rawRate, rawRates, opts);
    return Object.freeze({
      supported: supported && live !== null,
      valid: live !== null,
      live,
      calibration,
    });
  } catch {
    return Object.freeze({
      supported: false,
      valid: false,
      live: null,
      calibration: calibrateRefreshRate(null, null, opts),
    });
  }
}

// Sanitize a displayState snapshot delivered into services.update().
// Preserves valid host fields, omits malformed/NaN/out-of-range refresh rates,
// and snaps discrete supportedRefreshRates when provided.
export function sanitizeDisplayState(raw, options = {}) {
  try {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
    const bounds = resolveBounds(options);
    const out = {};
    for (const key of Object.keys(raw)) {
      const value = raw[key];
      if (key === "nRefreshRateHz" || key === "supportedRefreshRates" || key === "rgSupportedRefreshRates") {
        continue;
      }
      if (key === "flBrightness") {
        if (typeof value === "number" && Number.isFinite(value) && value >= 0 && value <= 1) {
          out.flBrightness = value;
        }
        continue;
      }
      if (key === "uiScale") {
        if (typeof value === "number" && Number.isFinite(value) && value > 0 && value <= 16) {
          out.uiScale = value;
        }
        continue;
      }
      out[key] = value;
    }

    const rawSupported = Object.hasOwn(raw, "supportedRefreshRates")
      ? raw.supportedRefreshRates
      : Object.hasOwn(raw, "rgSupportedRefreshRates")
        ? raw.rgSupportedRefreshRates
        : undefined;
    const validSupported = rawSupported !== undefined ? extractValidRates(rawSupported, bounds) : [];
    if (validSupported.length > 0) {
      out.supportedRefreshRates = Object.freeze(validSupported);
    }

    if (Object.hasOwn(raw, "nRefreshRateHz")) {
      const parsed = parseRefreshRate(raw.nRefreshRateHz, bounds);
      if (parsed !== null) {
        out.nRefreshRateHz = validSupported.length > 0
          ? calibrateRefreshRate(parsed, validSupported, options).rate
          : parsed;
      }
    }
    return Object.freeze(out);
  } catch {
    return undefined;
  }
}

// Sanitize a perfState snapshot delivered into services.update().
export function sanitizePerfState(raw, options = {}) {
  try {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
    const bounds = resolveBounds(options);
    const out = {};
    for (const key of Object.keys(raw)) {
      if (key === "nRefreshRateHz") continue;
      out[key] = raw[key];
    }
    if (Object.hasOwn(raw, "nRefreshRateHz")) {
      const parsed = parseRefreshRate(raw.nRefreshRateHz, bounds);
      if (parsed !== null) out.nRefreshRateHz = parsed;
    }
    return Object.freeze(out);
  } catch {
    return undefined;
  }
}
