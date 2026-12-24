// Refresh-rate panel calibration and display-state sanitization (P02b.05 / P06b.05-.06).
// Pure deterministic helpers + host service bridge: never synthesize unverified
// panel capabilities on non-Odin hosts, never emit NaN/Infinity/out-of-range
// refresh rates, and always guard PanelCalibrationModal reads and restores cleanly.

export const DEFAULT_REFRESH_HZ = 60;
export const MIN_REFRESH_HZ = 24;
export const MAX_REFRESH_HZ = 480;
export const DEFAULT_SUPPORTED_RATES = Object.freeze([60, 120]);
export const DEFAULT_ARMADA_PLUGIN = "Armada Control";
export const PANEL_CALIBRATION_ATTRS = Object.freeze(["frame_len_60", "frame_len_120"]);
export const PANEL_STEP_DIRECTIONS = Object.freeze(["faster", "slower"]);
export const PANEL_ATTR_NOMINAL_HZ = Object.freeze({
  frame_len_60: 60,
  frame_len_120: 120,
});

const MAX_SUPPORTED_RATE_ITEMS = 128;
const PANEL_ATTRS = PANEL_CALIBRATION_ATTRS;
const PANEL_ATTR_SET = new Set(PANEL_ATTRS);
const PANEL_DIRECTION_SET = new Set(PANEL_STEP_DIRECTIONS);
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

// Parse a compositor/DRM refresh rate in millihertz (e.g., Sway DSI-1 60000 / 120000 mHz).
// Strictly accepts finite positive numbers only so invalid Hz strings or booleans cannot slip in.
export function parseRefreshRateMhz(rawMhz, options = {}) {
  if (typeof rawMhz !== "number" || !Number.isFinite(rawMhz) || rawMhz <= 0) return null;
  return parseRefreshRate(rawMhz / 1000, options);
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

// Extract discrete refresh rates in Hz from Sway/DRM mode objects ({ refresh: 120000 })
// or raw millihertz arrays ([120000, 60000]). Never fabricates rates when empty/malformed.
export function extractDisplayModeRates(modes, options = {}) {
  if (!Array.isArray(modes)) return Object.freeze([]);
  const bounds = resolveBounds(options);
  const limit = Math.min(modes.length, MAX_SUPPORTED_RATE_ITEMS);
  const seen = new Set();
  for (let i = 0; i < limit; i++) {
    let entry;
    try {
      entry = modes[i];
    } catch {
      continue;
    }
    let hz = null;
    if (typeof entry === "number") {
      hz = parseRefreshRateMhz(entry, bounds);
    } else if (entry && typeof entry === "object" && !Array.isArray(entry)) {
      let rawRefresh;
      try {
        rawRefresh = Object.hasOwn(entry, "refresh")
          ? entry.refresh
          : Object.hasOwn(entry, "refresh_mhz")
            ? entry.refresh_mhz
            : Object.hasOwn(entry, "refreshMhz")
              ? entry.refreshMhz
              : undefined;
      } catch {
        continue;
      }
      if (rawRefresh !== undefined) {
        hz = parseRefreshRateMhz(rawRefresh, bounds);
      } else {
        try {
          const rawHz = Object.hasOwn(entry, "hz")
            ? entry.hz
            : Object.hasOwn(entry, "refresh_hz")
              ? entry.refresh_hz
              : undefined;
          if (rawHz !== undefined) hz = parseRefreshRate(rawHz, bounds);
        } catch {
          continue;
        }
      }
    }
    if (hz !== null) seen.add(hz);
  }
  return Object.freeze([...seen].sort((a, b) => a - b));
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

function normalizeFrameLenPair(rawPair, {allowNull = false} = {}) {
  if (!rawPair || typeof rawPair !== "object" || Array.isArray(rawPair)) return null;
  const out = {};
  let hasAny = false;
  for (const attr of PANEL_ATTRS) {
    const hasOwn = Object.hasOwn(rawPair, attr);
    const value = hasOwn ? rawPair[attr] : undefined;
    if (validPanelFrameLen(value)) {
      out[attr] = value;
      hasAny = true;
    } else if (allowNull && (value === null || !hasOwn)) {
      out[attr] = null;
    } else if (allowNull) {
      return null;
    } else {
      return null;
    }
  }
  if (!allowNull && !hasAny) return null;
  return Object.freeze(out);
}

// Safely normalize Armada Control's panel calibration payload
// ({ supported, live: { frame_len_60, frame_len_120 }, defaults, saved, ... }).
export function normalizePanelCalibration(raw, options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  try {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      return Object.freeze({
        supported: false,
        valid: false,
        live: null,
        defaults: null,
        saved: null,
        isSaved: false,
        isCalibrated: false,
        calibration: calibrateRefreshRate(null, null, opts),
      });
    }
    const supported = Object.hasOwn(raw, "supported") && raw.supported === true;
    const rawLive = Object.hasOwn(raw, "live") ? raw.live : null;
    let live = null;
    if (supported) {
      live = normalizeFrameLenPair(rawLive, {allowNull: false});
    }
    const rawDefaults = Object.hasOwn(raw, "defaults") ? raw.defaults : null;
    const defaults = live !== null ? normalizeFrameLenPair(rawDefaults, {allowNull: false}) : null;
    const rawSaved = Object.hasOwn(raw, "saved") ? raw.saved : null;
    const saved = live !== null ? normalizeFrameLenPair(rawSaved, {allowNull: true}) : null;
    const isSaved = Boolean(saved && (saved.frame_len_60 !== null || saved.frame_len_120 !== null));
    const differsFromDefaults = Boolean(
      live && defaults && (
        live.frame_len_60 !== defaults.frame_len_60
        || live.frame_len_120 !== defaults.frame_len_120
      ),
    );
    const isCalibrated = Boolean(live !== null && (isSaved || differsFromDefaults));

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
      defaults,
      saved,
      isSaved,
      isCalibrated,
      calibration,
    });
  } catch {
    return Object.freeze({
      supported: false,
      valid: false,
      live: null,
      defaults: null,
      saved: null,
      isSaved: false,
      isCalibrated: false,
      calibration: calibrateRefreshRate(null, null, opts),
    });
  }
}

// Safely normalize Armada Control's get_panel_rate() payload ({ hz: 120.08, attr: "frame_len_120" }).
export function normalizePanelRate(raw, options = {}) {
  try {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      return Object.freeze({valid: false, hz: null, attr: null, nominalHz: null});
    }
    const rawAttr = Object.hasOwn(raw, "attr") ? raw.attr : null;
    const attr = typeof rawAttr === "string" && PANEL_ATTR_SET.has(rawAttr) ? rawAttr : null;
    const rawHz = Object.hasOwn(raw, "hz") ? raw.hz : null;
    const hz = parseRefreshRate(rawHz, options);
    const nominalHz = attr ? PANEL_ATTR_NOMINAL_HZ[attr] : null;
    return Object.freeze({
      valid: attr !== null && hz !== null,
      hz,
      attr,
      nominalHz,
    });
  } catch {
    return Object.freeze({valid: false, hz: null, attr: null, nominalHz: null});
  }
}

// Strictly normalize Armada Control's get_device_config() payload.
// Rejects JS-truthy malformed values such as panelCalibrationSupported: "false" or 1.
export function normalizeDeviceConfig(raw) {
  try {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      return Object.freeze({
        valid: false,
        panelCalibrationSupported: false,
        panelCalibrationFieldValid: false,
        panelCalibrationFieldClass: "not-object",
        chargingFanSupported: false,
        chargingFanPwm: null,
      });
    }
    const hasBit = Object.hasOwn(raw, "panelCalibrationSupported");
    const bit = hasBit ? raw.panelCalibrationSupported : undefined;
    const panelCalibrationFieldValid = typeof bit === "boolean";
    const panelCalibrationSupported = bit === true;
    const panelCalibrationFieldClass = !hasBit
      ? "missing"
      : bit === true
        ? "true"
        : bit === false
          ? "false"
          : "wrong-type";
    const chargingFanSupported = Object.hasOwn(raw, "chargingFanSupported")
      && raw.chargingFanSupported === true;
    const rawPwm = Object.hasOwn(raw, "chargingFanPwm") ? raw.chargingFanPwm : undefined;
    const chargingFanPwm = Number.isSafeInteger(rawPwm) && rawPwm >= 0 && rawPwm <= 255
      ? rawPwm
      : null;
    return Object.freeze({
      valid: true,
      panelCalibrationSupported,
      panelCalibrationFieldValid,
      panelCalibrationFieldClass,
      chargingFanSupported,
      chargingFanPwm,
    });
  } catch {
    return Object.freeze({
      valid: false,
      panelCalibrationSupported: false,
      panelCalibrationFieldValid: false,
      panelCalibrationFieldClass: "error",
      chargingFanSupported: false,
      chargingFanPwm: null,
    });
  }
}

// Reconcile verified hardware panel calibration capability across Aurora's
// native panelCalibration status, displayState, and Armada Control's get_device_config.
// Never fabricates panelCalibrationSupported=true on non-Odin hosts or from refresh rates alone.
export function resolvePanelCalibrationCapability(sources = {}, options = {}) {
  const src = sources && typeof sources === "object" ? sources : {};
  const bounds = resolveBounds(options);

  let rawDisplay = null;
  try {
    rawDisplay = src.displayState && typeof src.displayState === "object" && !Array.isArray(src.displayState)
      ? src.displayState
      : null;
  } catch {
    rawDisplay = null;
  }

  let rawCal = null;
  let hasExplicitCal = false;
  try {
    if (src.panelCalibration !== undefined && src.panelCalibration !== null) {
      rawCal = src.panelCalibration;
      hasExplicitCal = true;
    } else if (rawDisplay && Object.hasOwn(rawDisplay, "panelCalibration") && rawDisplay.panelCalibration != null) {
      rawCal = rawDisplay.panelCalibration;
      hasExplicitCal = true;
    }
  } catch {
    rawCal = null;
    hasExplicitCal = false;
  }

  const normCal = hasExplicitCal ? normalizePanelCalibration(rawCal, options) : null;
  const hasExplicitCalFalse = Boolean(
    hasExplicitCal
    && rawCal
    && typeof rawCal === "object"
    && !Array.isArray(rawCal)
    && Object.hasOwn(rawCal, "supported")
    && rawCal.supported === false,
  );

  const hasDeviceConfig = src.deviceConfig !== undefined && src.deviceConfig !== null;
  const normDevice = hasDeviceConfig ? normalizeDeviceConfig(src.deviceConfig) : null;

  let displaySupportedFlag;
  try {
    if (rawDisplay && Object.hasOwn(rawDisplay, "panelCalibrationSupported")
        && typeof rawDisplay.panelCalibrationSupported === "boolean") {
      displaySupportedFlag = rawDisplay.panelCalibrationSupported;
    }
  } catch {
    displaySupportedFlag = undefined;
  }

  let supportedRates = Object.freeze([]);
  if (rawDisplay) {
    try {
      const explicitRates = Object.hasOwn(rawDisplay, "supportedRefreshRates")
        ? extractValidRates(rawDisplay.supportedRefreshRates, bounds)
        : Object.hasOwn(rawDisplay, "rgSupportedRefreshRates")
          ? extractValidRates(rawDisplay.rgSupportedRefreshRates, bounds)
          : [];
      if (explicitRates.length > 0) {
        supportedRates = Object.freeze(explicitRates);
      } else if (Object.hasOwn(rawDisplay, "supportedRefreshRatesMhz")) {
        supportedRates = extractDisplayModeRates(rawDisplay.supportedRefreshRatesMhz, bounds);
      } else if (Object.hasOwn(rawDisplay, "modes")) {
        supportedRates = extractDisplayModeRates(rawDisplay.modes, bounds);
      }
    } catch {
      supportedRates = Object.freeze([]);
    }
  }
  if (supportedRates.length === 0 && normCal?.supported) {
    supportedRates = normCal.calibration.supportedRates;
  }

  let currentRefreshRateHz = null;
  if (rawDisplay) {
    try {
      if (Object.hasOwn(rawDisplay, "nRefreshRateHz")) {
        currentRefreshRateHz = parseRefreshRate(rawDisplay.nRefreshRateHz, bounds);
      } else if (Object.hasOwn(rawDisplay, "refreshRateMhz")) {
        currentRefreshRateHz = parseRefreshRateMhz(rawDisplay.refreshRateMhz, bounds);
      } else if (Object.hasOwn(rawDisplay, "currentMode") && rawDisplay.currentMode?.refresh !== undefined) {
        currentRefreshRateHz = parseRefreshRateMhz(rawDisplay.currentMode.refresh, bounds);
      }
    } catch {
      currentRefreshRateHz = null;
    }
  }

  let panelCalibrationSupported = false;
  let source = "unavailable";
  let reconciled = false;

  if (normCal?.supported) {
    panelCalibrationSupported = true;
    source = "panel_calibration";
    reconciled = Boolean(hasDeviceConfig && (!normDevice?.panelCalibrationFieldValid || !normDevice.panelCalibrationSupported));
  } else if (hasExplicitCalFalse) {
    panelCalibrationSupported = false;
    source = "panel_calibration";
    reconciled = Boolean(normDevice?.panelCalibrationSupported);
  } else if (normDevice?.panelCalibrationFieldValid) {
    panelCalibrationSupported = normDevice.panelCalibrationSupported;
    source = "device_config";
  } else if (typeof displaySupportedFlag === "boolean") {
    panelCalibrationSupported = displaySupportedFlag;
    source = "display_state";
  }

  return Object.freeze({
    panelCalibrationSupported,
    source,
    reconciled,
    supportedRates,
    currentRefreshRateHz,
    live: normCal?.live ?? null,
    defaults: normCal?.defaults ?? null,
    saved: normCal?.saved ?? null,
    isSaved: normCal?.isSaved ?? false,
    isCalibrated: normCal?.isCalibrated ?? false,
  });
}

// Sanitize a displayState snapshot delivered into services.update().
// Preserves valid host fields, omits malformed/NaN/out-of-range refresh rates,
// snaps discrete supportedRefreshRates when provided, and strictly types
// optional Odin 3 panelCalibration / panelCalibrationSupported fields.
export function sanitizeDisplayState(raw, options = {}) {
  try {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
    const bounds = resolveBounds(options);
    const out = {};
    for (const key of Object.keys(raw)) {
      const value = raw[key];
      if (key === "nRefreshRateHz"
          || key === "supportedRefreshRates"
          || key === "rgSupportedRefreshRates"
          || key === "supportedRefreshRatesMhz"
          || key === "refreshRateMhz"
          || key === "modes"
          || key === "currentMode"
          || key === "panelCalibration"
          || key === "panelCalibrationSupported") {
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
    let validSupported = rawSupported !== undefined ? extractValidRates(rawSupported, bounds) : [];
    if (validSupported.length === 0 && Object.hasOwn(raw, "supportedRefreshRatesMhz")) {
      validSupported = [...extractDisplayModeRates(raw.supportedRefreshRatesMhz, bounds)];
    }
    if (validSupported.length === 0 && Object.hasOwn(raw, "modes")) {
      validSupported = [...extractDisplayModeRates(raw.modes, bounds)];
    }
    if (validSupported.length > 0) {
      out.supportedRefreshRates = Object.freeze(validSupported);
    }

    let parsedRate = null;
    if (Object.hasOwn(raw, "nRefreshRateHz")) {
      parsedRate = parseRefreshRate(raw.nRefreshRateHz, bounds);
    } else if (Object.hasOwn(raw, "refreshRateMhz")) {
      parsedRate = parseRefreshRateMhz(raw.refreshRateMhz, bounds);
    } else if (Object.hasOwn(raw, "currentMode") && raw.currentMode && typeof raw.currentMode === "object") {
      parsedRate = parseRefreshRateMhz(raw.currentMode.refresh, bounds);
    }
    if (parsedRate !== null) {
      out.nRefreshRateHz = validSupported.length > 0
        ? calibrateRefreshRate(parsedRate, validSupported, options).rate
        : parsedRate;
    }

    if (Object.hasOwn(raw, "panelCalibration") && raw.panelCalibration !== undefined) {
      const normalizedCal = normalizePanelCalibration(raw.panelCalibration, options);
      out.panelCalibration = Object.freeze({
        supported: normalizedCal.supported,
        valid: normalizedCal.valid,
        live: normalizedCal.live,
        defaults: normalizedCal.defaults,
        saved: normalizedCal.saved,
        isSaved: normalizedCal.isSaved,
        isCalibrated: normalizedCal.isCalibrated,
      });
      out.panelCalibrationSupported = normalizedCal.supported;
    } else if (Object.hasOwn(raw, "panelCalibrationSupported") && typeof raw.panelCalibrationSupported === "boolean") {
      out.panelCalibrationSupported = raw.panelCalibrationSupported;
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

// Derive PanelCalibrationModal presentation & control enablement state cleanly
// from normalized get_panel_calibration() and get_panel_rate() payloads.
export function computePanelModalState({calibration, rate, busy = null, rangeEnd = null} = {}) {
  const normCal = calibration && typeof calibration === "object" && Object.hasOwn(calibration, "valid") && Object.hasOwn(calibration, "isSaved")
    ? calibration
    : normalizePanelCalibration(calibration);
  const normRate = rate && typeof rate === "object" && Object.hasOwn(rate, "nominalHz")
    ? rate
    : normalizePanelRate(rate);
  const attr = normRate.attr;
  const live = attr && normCal.live ? normCal.live[attr] ?? null : null;
  const fallback = attr && normCal.defaults ? normCal.defaults[attr] ?? null : null;
  const saved = attr && normCal.saved ? normCal.saved[attr] ?? null : null;
  // Positive is faster: a lower frame length produces a faster refresh rate.
  const offset = live !== null && fallback !== null ? fallback - live : null;
  const headline = offset === null ? "-" : offset < 0 ? `\u2212${-offset}` : `+${offset}`;
  const cleanBusy = typeof busy === "string" && busy ? busy : null;
  const cleanRangeEnd = rangeEnd === "faster" || rangeEnd === "slower" ? rangeEnd : null;
  const controlsDisabled = cleanBusy !== null || !attr || !normCal.supported;
  const saveDisabled = controlsDisabled || live === null;
  const resetDisabled = controlsDisabled || fallback === null || live === fallback;

  return Object.freeze({
    supported: normCal.supported,
    attr,
    nominalHz: normRate.nominalHz,
    measuredHz: normRate.hz,
    live,
    fallback,
    saved,
    offset,
    headline,
    busy: cleanBusy,
    rangeEnd: cleanRangeEnd,
    controlsDisabled,
    saveDisabled,
    resetDisabled,
    stepSlowerDisabled: controlsDisabled || cleanRangeEnd === "slower",
    stepFasterDisabled: controlsDisabled || cleanRangeEnd === "faster",
  });
}

// Map a discrete Hz value (60 or 120) to Odin 3's DDIC frame_len attribute.
export function refreshHzToPanelAttr(hz) {
  if (hz === 60) return "frame_len_60";
  if (hz === 120) return "frame_len_120";
  return null;
}

// Compute LSFG-VK + SGSR refresh-rate linkage (P06b.05) and calibration restore readiness (P06b.06).
// Never synthesizes unsupported panel modes (e.g., never invents 90 Hz on Odin 3 [60, 120]).
export function computeLsfgRefreshLinkage({
  baseFps = null,
  multiplier = null,
  targetHz = null,
  supportedRates = null,
  currentHz = null,
  panelCalibration = null,
} = {}, options = {}) {
  const bounds = resolveBounds(options);
  const validSupported = extractValidRates(supportedRates, bounds);
  const normCal = panelCalibration !== null && panelCalibration !== undefined
    ? normalizePanelCalibration(panelCalibration, options)
    : null;
  const effectiveSupported = validSupported.length > 0
    ? validSupported
    : (normCal?.supported ? [...normCal.calibration.supportedRates] : []);

  const cleanMultiplier = Number.isInteger(multiplier) && multiplier >= 1 && multiplier <= 4
    ? multiplier
    : null;
  const parsedCurrentHz = parseRefreshRate(currentHz, bounds);

  if (effectiveSupported.length === 0) {
    return Object.freeze({
      supported: false,
      reason: "no_supported_rates",
      requestedHz: null,
      targetHz: null,
      currentHz: parsedCurrentHz,
      supportedRates: Object.freeze([]),
      snapped: false,
      multiplier: cleanMultiplier,
      divisorPacingValid: false,
      activeAttr: null,
      panelCalibrationSupported: normCal?.supported ?? false,
      activeAttrLive: null,
      activeAttrDefault: null,
      activeAttrSaved: null,
      canRestoreCalibration: false,
    });
  }

  let desiredHz = parseRefreshRate(targetHz, bounds);
  if (desiredHz === null && typeof baseFps === "number" && Number.isFinite(baseFps) && baseFps > 0 && cleanMultiplier !== null) {
    desiredHz = parseRefreshRate(baseFps * cleanMultiplier, bounds);
  }
  if (desiredHz === null) {
    desiredHz = parsedCurrentHz;
  }

  const cal = calibrateRefreshRate(desiredHz, effectiveSupported, {
    ...options,
    fallbackHz: parsedCurrentHz ?? effectiveSupported[0],
  });
  const resolvedHz = cal.rate;
  const activeAttr = refreshHzToPanelAttr(resolvedHz);
  const divisorPacingValid = cleanMultiplier !== null
    ? Math.abs(resolvedHz % cleanMultiplier) < 1e-6
    : false;
  const activeAttrLive = activeAttr && normCal?.live ? normCal.live[activeAttr] ?? null : null;
  const activeAttrDefault = activeAttr && normCal?.defaults ? normCal.defaults[activeAttr] ?? null : null;
  const activeAttrSaved = activeAttr && normCal?.saved ? normCal.saved[activeAttr] ?? null : null;

  return Object.freeze({
    supported: true,
    reason: cal.reason,
    requestedHz: desiredHz,
    targetHz: resolvedHz,
    currentHz: parsedCurrentHz,
    supportedRates: cal.supportedRates,
    snapped: cal.snapped,
    multiplier: cleanMultiplier,
    divisorPacingValid,
    activeAttr,
    panelCalibrationSupported: normCal?.supported ?? false,
    activeAttrLive,
    activeAttrDefault,
    activeAttrSaved,
    canRestoreCalibration: Boolean(normCal?.supported && normCal.live !== null),
  });
}

function normalizeBridgeError(err, fallbackCode = "RPC_ERROR", fallbackMessage = "Panel calibration RPC failed") {
  let code = fallbackCode;
  let message = fallbackMessage;
  let retryable = true;

  if (err && typeof err === "object") {
    if (typeof err.code === "string" && err.code.trim()) code = err.code.trim();
    if (typeof err.message === "string" && err.message.trim()) message = err.message.trim();
    if (typeof err.retryable === "boolean") {
      retryable = err.retryable;
    } else if (
      /permission|denied|unauthorized|read[- ]only|identity mismatch|disposed/i.test(message)
      || code === "BRIDGE_DISPOSED"
      || code === "BRIDGE_READ_ONLY"
      || code === "STRICT_CONSENT_DENIED"
    ) {
      retryable = false;
    } else if (/timed?\s*out|timeout/i.test(message)) {
      code = "RPC_TIMEOUT";
      retryable = true;
    }
  } else if (typeof err === "string" && err.trim()) {
    message = err.trim();
    if (/timed?\s*out|timeout/i.test(message)) {
      code = "RPC_TIMEOUT";
    } else if (/permission|denied|read[- ]only/i.test(message)) {
      retryable = false;
    }
  }

  return Object.freeze({code, message, retryable});
}

function makeErrResult(code, message, retryable = false, extra = {}) {
  return Object.freeze({
    ok: false,
    ...extra,
    error: Object.freeze({code, message, retryable}),
  });
}

// Decky host service bridge for Armada Control PanelCalibrationModal (P02b.05)
// and LSFG-VK refresh-rate linkage / calibration restore (P06b.05/.06).
// Never throws unhandled exceptions; enforces strictConsent on cross-plugin RPC,
// readOnly on writes, and visibility/session fencing on Cancel restores.
export function createPanelCalibrationBridge(bridge, options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  const crossPlugin = opts.crossPlugin === true;
  const targetPlugin = typeof opts.targetPlugin === "string" && opts.targetPlugin.trim()
    ? opts.targetPlugin.trim()
    : DEFAULT_ARMADA_PLUGIN;
  const getDisplayState = typeof opts.getDisplayState === "function" ? opts.getDisplayState : () => undefined;
  const getNativePanelCalibration = typeof opts.getPanelCalibrationSnapshot === "function"
    ? opts.getPanelCalibrationSnapshot
    : () => undefined;
  const directCall = typeof opts.callPlugin === "function" ? opts.callPlugin : null;

  let visible = opts.visible !== false;
  let sessionToken = 0;
  let openedWith = null;
  let lastCalibration = null;
  let lastRate = null;
  let liveDirty = false;

  function retireSession() {
    sessionToken++;
    openedWith = null;
  }

  async function invoke(method, args = [], {write = false} = {}) {
    if (!bridge || bridge.live === false) {
      return {ok: false, error: Object.freeze({code: "DISPOSED", message: "Bridge session is disposed", retryable: false})};
    }
    if (crossPlugin && bridge.strictConsent === true) {
      return {
        ok: false,
        error: Object.freeze({
          code: "STRICT_CONSENT_DENIED",
          message: "Cross-plugin panel calibration RPC is blocked in strict consent mode",
          retryable: false,
        }),
      };
    }
    if (write && bridge.readOnly === true) {
      return {
        ok: false,
        error: Object.freeze({
          code: "READ_ONLY",
          message: "Panel calibration write is blocked in read-only mode",
          retryable: false,
        }),
      };
    }
    if (write && !visible) {
      return {
        ok: false,
        error: Object.freeze({
          code: "PANEL_HIDDEN",
          message: "Panel calibration write is blocked while view is hidden",
          retryable: false,
        }),
      };
    }

    const tokenAtStart = sessionToken;
    try {
      let raw;
      if (directCall) {
        raw = await directCall(method, args, {write, crossPlugin, plugin: targetPlugin});
      } else if (typeof bridge.callRaw === "function") {
        if (crossPlugin) {
          raw = await bridge.callRaw("call_plugin_method", {
            plugin: targetPlugin,
            method,
            args,
            legacy: false,
          }, {write});
        } else {
          raw = await bridge.callRaw(method, args, {write});
        }
      } else {
        return {
          ok: false,
          error: Object.freeze({
            code: "RPC_UNAVAILABLE",
            message: "Panel calibration RPC handler is unavailable",
            retryable: false,
          }),
        };
      }
      if (!bridge || bridge.live === false) {
        return {ok: false, error: Object.freeze({code: "DISPOSED", message: "Bridge session disposed during RPC", retryable: false})};
      }
      return {ok: true, value: raw, tokenAtStart};
    } catch (err) {
      return {ok: false, error: normalizeBridgeError(err)};
    }
  }

  async function getDeviceConfig() {
    const displayState = getDisplayState();
    const nativeCal = getNativePanelCalibration();
    const res = await invoke("get_device_config", [], {write: false});
    if (!res.ok) {
      const capability = resolvePanelCalibrationCapability({
        displayState,
        panelCalibration: nativeCal,
      });
      return Object.freeze({
        ok: false,
        panelCalibrationSupported: capability.panelCalibrationSupported,
        device: null,
        capability,
        error: res.error,
      });
    }
    const device = normalizeDeviceConfig(res.value);
    const capability = resolvePanelCalibrationCapability({
      deviceConfig: res.value,
      displayState,
      panelCalibration: nativeCal,
    });
    return Object.freeze({
      ok: device.valid,
      panelCalibrationSupported: capability.panelCalibrationSupported,
      device: device.valid
        ? Object.freeze({...device, panelCalibrationSupported: capability.panelCalibrationSupported})
        : null,
      capability,
      error: device.valid
        ? null
        : Object.freeze({code: "INVALID_RESPONSE", message: "get_device_config returned non-object payload", retryable: false}),
    });
  }

  async function getPanelCalibration() {
    const res = await invoke("get_panel_calibration", [], {write: false});
    if (!res.ok) {
      return makeErrResult(res.error.code, res.error.message, res.error.retryable, {
        calibration: normalizePanelCalibration(null),
      });
    }
    const calibration = normalizePanelCalibration(res.value);
    lastCalibration = calibration;
    liveDirty = false;
    return Object.freeze({
      ok: calibration.supported,
      calibration,
      error: calibration.supported
        ? null
        : Object.freeze({code: "UNSUPPORTED", message: "Panel calibration is unavailable on this display", retryable: false}),
    });
  }

  async function getPanelRate() {
    const res = await invoke("get_panel_rate", [], {write: false});
    if (!res.ok) {
      return makeErrResult(res.error.code, res.error.message, res.error.retryable, {
        rate: normalizePanelRate(null),
      });
    }
    const rate = normalizePanelRate(res.value);
    lastRate = rate;
    return Object.freeze({
      ok: rate.valid,
      rate,
      error: rate.valid
        ? null
        : Object.freeze({code: "INVALID_RATE", message: "Panel refresh rate measurement is unavailable", retryable: true}),
    });
  }

  async function openModalSession() {
    if (!visible) {
      retireSession();
      return makeErrResult("PANEL_HIDDEN", "Cannot open panel calibration modal while view is hidden", false, {
        calibration: normalizePanelCalibration(null),
        rate: normalizePanelRate(null),
        modalState: computePanelModalState(),
        openedWith: null,
      });
    }
    const token = ++sessionToken;
    openedWith = null;
    const [calRes, rateRes] = await Promise.all([getPanelCalibration(), getPanelRate()]);
    const calibration = calRes.calibration;
    const rate = rateRes.rate;
    const stale = !visible || token !== sessionToken || !bridge || bridge.live === false;
    if (!stale && calRes.ok && calibration.supported && calibration.live !== null) {
      openedWith = calibration.live;
    }
    const modalState = computePanelModalState({calibration, rate});
    const ok = !stale && calRes.ok && rateRes.ok;
    return Object.freeze({
      ok,
      calibration,
      rate,
      modalState,
      openedWith: stale ? null : openedWith,
      error: stale
        ? Object.freeze({code: "SESSION_INVALIDATED", message: "Panel calibration modal session was invalidated", retryable: false})
        : (calRes.error ?? rateRes.error ?? null),
    });
  }

  async function calibratePanel() {
    const res = await invoke("calibrate_panel", [], {write: true});
    if (!res.ok) {
      return makeErrResult(res.error.code, res.error.message, res.error.retryable, {
        calibration: lastCalibration ?? normalizePanelCalibration(null),
        rate: lastRate ?? normalizePanelRate(null),
      });
    }
    const [calRes, rateRes] = await Promise.all([getPanelCalibration(), getPanelRate()]);
    return Object.freeze({
      ok: calRes.ok && rateRes.ok,
      calibration: calRes.calibration,
      rate: rateRes.rate,
      modalState: computePanelModalState({calibration: calRes.calibration, rate: rateRes.rate}),
      error: calRes.error ?? rateRes.error ?? null,
    });
  }

  async function stepPanel(attr, direction) {
    if (typeof attr !== "string" || !PANEL_ATTR_SET.has(attr)) {
      return makeErrResult("INVALID_ATTR", "Panel attribute must be frame_len_60 or frame_len_120");
    }
    if (typeof direction !== "string" || !PANEL_DIRECTION_SET.has(direction)) {
      return makeErrResult("INVALID_DIRECTION", "Panel step direction must be faster or slower");
    }
    const res = await invoke("step_panel", [attr, direction], {write: true});
    if (!res.ok) {
      return makeErrResult(res.error.code, res.error.message, res.error.retryable, {result: null});
    }
    liveDirty = true;
    return Object.freeze({ok: true, attr, direction, result: res.value ?? null, error: null});
  }

  async function setPanel(attr, value) {
    if (typeof attr !== "string" || !PANEL_ATTR_SET.has(attr)) {
      return makeErrResult("INVALID_ATTR", "Panel attribute must be frame_len_60 or frame_len_120");
    }
    if (!validPanelFrameLen(value)) {
      return makeErrResult("INVALID_VALUE", "Panel frame length must be a safe uint32 integer");
    }
    const res = await invoke("set_panel", [attr, value], {write: true});
    if (!res.ok) {
      return makeErrResult(res.error.code, res.error.message, res.error.retryable);
    }
    liveDirty = true;
    return Object.freeze({ok: true, attr, value, error: null});
  }

  async function savePanel(attr) {
    if (typeof attr !== "string" || !PANEL_ATTR_SET.has(attr)) {
      return makeErrResult("INVALID_ATTR", "Panel attribute must be frame_len_60 or frame_len_120");
    }
    const res = await invoke("save_panel", [attr], {write: true});
    if (!res.ok) {
      return makeErrResult(res.error.code, res.error.message, res.error.retryable, {result: null});
    }
    // A Cancel after a successful Save must never roll back saved values.
    retireSession();
    return Object.freeze({ok: true, attr, result: res.value ?? null, error: null});
  }

  async function resetPanel(attr, defaultsOverride = null) {
    if (typeof attr !== "string" || !PANEL_ATTR_SET.has(attr)) {
      return makeErrResult("INVALID_ATTR", "Panel attribute must be frame_len_60 or frame_len_120");
    }
    const targetDefaults = defaultsOverride
      ? normalizeFrameLenPair(defaultsOverride, {allowNull: false})
      : lastCalibration?.defaults ?? null;
    const fallback = targetDefaults?.[attr] ?? null;
    if (!validPanelFrameLen(fallback)) {
      return makeErrResult("MISSING_DEFAULT", "No verified factory default available for this refresh attribute");
    }
    if (!liveDirty && lastCalibration?.live?.[attr] === fallback) {
      return Object.freeze({ok: true, attr, value: fallback, skipped: true, error: null});
    }
    const setRes = await setPanel(attr, fallback);
    if (!setRes.ok) return setRes;
    return Object.freeze({ok: true, attr, value: fallback, skipped: false, error: null});
  }

  // Safe Cancel / P06b.06 calibration restore:
  // Requires a verified baseline from the current visible session and a fresh
  // live get_panel_calibration() readback; writes ONLY changed attrs, one-shot.
  async function cancelAndRestore() {
    const baseline = openedWith;
    const token = sessionToken;
    // Consume the baseline immediately so concurrent/duplicate cancels never replay writes.
    retireSession();
    if (!bridge || bridge.live === false) {
      return makeErrResult("DISPOSED", "Bridge session is disposed", false, {
        restored: false,
        writes: Object.freeze([]),
        failedAttrs: Object.freeze([]),
      });
    }
    if (!visible) {
      return makeErrResult("PANEL_HIDDEN", "Cannot restore panel calibration while view is hidden", false, {
        restored: false,
        writes: Object.freeze([]),
        failedAttrs: Object.freeze([]),
      });
    }
    if (!baseline) {
      return makeErrResult("NO_BASELINE", "No verified calibration baseline is armed for restore", false, {
        restored: false,
        writes: Object.freeze([]),
        failedAttrs: Object.freeze([]),
      });
    }
    const currentRes = await getPanelCalibration();
    if (!currentRes.ok || !currentRes.calibration.supported || !currentRes.calibration.live) {
      return makeErrResult("NO_LIVE_READBACK", "Panel restore blocked: no usable live readback for this change", false, {
        restored: false,
        writes: Object.freeze([]),
        failedAttrs: Object.freeze([]),
      });
    }
    if (!visible || !bridge || bridge.live === false || sessionToken !== token + 1) {
      return makeErrResult("SESSION_INVALIDATED", "Panel restore aborted after session state changed", false, {
        restored: false,
        writes: Object.freeze([]),
        failedAttrs: Object.freeze([]),
      });
    }
    const currentLive = currentRes.calibration.live;
    const writes = [];
    const failedAttrs = [];
    let firstError = null;
    for (const attr of PANEL_ATTRS) {
      const target = baseline[attr];
      if (!validPanelFrameLen(target) || currentLive[attr] === target) continue;
      const setRes = await setPanel(attr, target);
      if (setRes.ok) {
        writes.push(Object.freeze({attr, value: target}));
      } else {
        failedAttrs.push(attr);
        if (!firstError) firstError = setRes.error;
      }
    }
    const restored = failedAttrs.length === 0;
    return Object.freeze({
      ok: restored,
      restored,
      writes: Object.freeze(writes),
      failedAttrs: Object.freeze(failedAttrs),
      live: currentLive,
      error: firstError,
    });
  }

  function getRefreshLinkage(params = {}) {
    const displayState = getDisplayState();
    const nativeCal = getNativePanelCalibration();
    const capability = resolvePanelCalibrationCapability({
      displayState,
      panelCalibration: lastCalibration?.supported ? lastCalibration : nativeCal,
    });
    return computeLsfgRefreshLinkage({
      ...params,
      supportedRates: params?.supportedRates ?? capability.supportedRates,
      currentHz: params?.currentHz ?? capability.currentRefreshRateHz,
      panelCalibration: params?.panelCalibration
        ?? (lastCalibration?.supported ? lastCalibration : nativeCal)
        ?? (displayState?.panelCalibration ?? null),
    });
  }

  return Object.freeze({
    getDeviceConfig,
    getPanelCalibration,
    getPanelRate,
    openModalSession,
    calibratePanel,
    stepPanel,
    setPanel,
    savePanel,
    resetPanel,
    cancelAndRestore,
    getRefreshLinkage,
    setVisible(next) {
      visible = Boolean(next);
      if (!visible) retireSession();
    },
    resetSession: retireSession,
    get hasBaseline() { return openedWith !== null; },
    get visible() { return visible; },
  });
}
