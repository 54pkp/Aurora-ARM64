// Emulation boundary validation and state-fence guard (P01b).
// Enforces strict POSIX path boundaries for emulator binaries, ROM files, and
// directories (blocking traversal, encoded traversal, empty/null inputs, control
// chars, shell metachars, and forbidden roots), plus atomic state-fence
// transitions that never corrupt or wedge service state on invalid inputs.

import {appId, shortcutName, shortcutIcon, shortcutArgs} from "./bridge.js";

export const FENCE_STATES = Object.freeze({
  IDLE: "idle",
  OBSERVING: "observing",
  ADDING: "adding",
  REMOVING: "removing",
  CLEARING: "clearing",
  HIDDEN: "hidden",
  READ_ONLY: "readonly",
  DISPOSED: "disposed",
});

const ALLOWED_TRANSITIONS = Object.freeze({
  [FENCE_STATES.IDLE]: new Set([
    FENCE_STATES.OBSERVING,
    FENCE_STATES.ADDING,
    FENCE_STATES.REMOVING,
    FENCE_STATES.HIDDEN,
    FENCE_STATES.READ_ONLY,
    FENCE_STATES.DISPOSED,
  ]),
  [FENCE_STATES.OBSERVING]: new Set([
    FENCE_STATES.IDLE,
    FENCE_STATES.HIDDEN,
    FENCE_STATES.READ_ONLY,
    FENCE_STATES.DISPOSED,
  ]),
  [FENCE_STATES.ADDING]: new Set([
    FENCE_STATES.IDLE,
    FENCE_STATES.HIDDEN,
    FENCE_STATES.READ_ONLY,
    FENCE_STATES.DISPOSED,
  ]),
  [FENCE_STATES.REMOVING]: new Set([
    FENCE_STATES.CLEARING,
    FENCE_STATES.IDLE,
    FENCE_STATES.HIDDEN,
    FENCE_STATES.READ_ONLY,
    FENCE_STATES.DISPOSED,
  ]),
  [FENCE_STATES.CLEARING]: new Set([
    FENCE_STATES.IDLE,
    FENCE_STATES.HIDDEN,
    FENCE_STATES.READ_ONLY,
    FENCE_STATES.DISPOSED,
  ]),
  [FENCE_STATES.HIDDEN]: new Set([
    FENCE_STATES.IDLE,
    FENCE_STATES.READ_ONLY,
    FENCE_STATES.DISPOSED,
  ]),
  [FENCE_STATES.READ_ONLY]: new Set([
    FENCE_STATES.DISPOSED,
  ]),
  [FENCE_STATES.DISPOSED]: new Set(),
});

const MAX_PATH_LEN = 1024;
const MAX_OBSERVED_SHORTCUTS = 512;
const CONTROL_CHARS = /[\x00-\x1f\x7f\u061c\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff]/;
const FORBIDDEN_PATH_CHARS = /["'`;|&$<>*?]/;
const ENCODED_TRAVERSAL_RE = /(?:^|\/)(?:%2e\.|\.%2e|%2e%2e)(?:\/|$)|%2f|%5c|%00/i;
const FORBIDDEN_ROOTS = Object.freeze([
  "/proc",
  "/sys",
  "/dev",
  "/etc",
  "/boot",
  "/root",
  "/run/vela-npu/power",
]);
const FORBIDDEN_BINARIES = new Set([
  "/bin/su",
  "/usr/bin/su",
  "/usr/bin/sudo",
  "/usr/bin/pkexec",
  "/usr/bin/doas",
]);
const SHELL_BINARIES = new Set([
  "/bin/sh",
  "/bin/bash",
  "/bin/dash",
  "/bin/zsh",
  "/usr/bin/sh",
  "/usr/bin/bash",
  "/usr/bin/dash",
  "/usr/bin/zsh",
]);

export class EmulationFenceError extends Error {
  constructor(code, message, {field = null, state = null} = {}) {
    super(message);
    this.name = "EmulationFenceError";
    this.code = code;
    this.field = field;
    this.state = state;
  }

  toJSON() {
    return {
      name: this.name,
      code: this.code,
      message: this.message,
      field: this.field,
      state: this.state,
    };
  }
}

function validAppKey(value) {
  return typeof value === "string"
    && /^[A-Za-z0-9_.-]{1,192}$/.test(value)
    && !value.includes("..");
}

function normalizeAllowedRoots(rawRoots, field) {
  if (rawRoots === undefined || rawRoots === null) return null;
  if (!Array.isArray(rawRoots) || rawRoots.length === 0) {
    throw new EmulationFenceError("INVALID_ALLOWED_ROOTS", `${field}: allowedRoots must be a non-empty array`, {field});
  }
  const clean = [];
  for (const root of rawRoots) {
    const validated = validatePosixPath(root, {
      field: `${field}.allowedRoots`,
      allowEmpty: false,
      allowTrailingSlash: true,
    });
    clean.push(validated);
  }
  return clean;
}

function validatePosixPath(rawPath, {
  field = "path",
  allowEmpty = false,
  allowTrailingSlash = false,
  allowedRoots = null,
  requireStrictlyInsideRoot = false,
} = {}) {
  if (rawPath === null || rawPath === undefined) {
    throw new EmulationFenceError("EMPTY_PATH", `${field} is required and cannot be null or undefined`, {field});
  }
  if (typeof rawPath !== "string") {
    throw new EmulationFenceError("INVALID_TYPE", `${field} must be a string`, {field});
  }
  if (rawPath === "") {
    if (allowEmpty) return "";
    throw new EmulationFenceError("EMPTY_PATH", `${field} cannot be empty`, {field});
  }
  if (CONTROL_CHARS.test(rawPath)) {
    throw new EmulationFenceError("CONTROL_CHARS", `${field} contains control or invisible characters`, {field});
  }
  if (!rawPath.trim()) {
    throw new EmulationFenceError("EMPTY_PATH", `${field} cannot be blank whitespace`, {field});
  }
  if (rawPath.trim() !== rawPath) {
    throw new EmulationFenceError("WHITESPACE_BOUNDARY", `${field} must not have leading or trailing whitespace`, {field});
  }
  if (rawPath.length > MAX_PATH_LEN) {
    throw new EmulationFenceError("PATH_TOO_LONG", `${field} exceeds maximum length of ${MAX_PATH_LEN} characters`, {field});
  }
  if (rawPath.includes("\\")) {
    const code = rawPath.includes("..") ? "PATH_TRAVERSAL" : "FORBIDDEN_CHARS";
    throw new EmulationFenceError(code, `${field} must not contain backslashes`, {field});
  }
  if (ENCODED_TRAVERSAL_RE.test(rawPath)) {
    throw new EmulationFenceError("ENCODED_TRAVERSAL", `${field} contains percent-encoded path traversal or null bytes`, {field});
  }
  if (FORBIDDEN_PATH_CHARS.test(rawPath)) {
    throw new EmulationFenceError("FORBIDDEN_CHARS", `${field} contains forbidden shell or path metacharacters`, {field});
  }
  if (!rawPath.startsWith("/")) {
    throw new EmulationFenceError("RELATIVE_PATH", `${field} must be an absolute POSIX path starting with "/"`, {field});
  }

  let normalized = rawPath;
  if (normalized === "/") {
    throw new EmulationFenceError("FORBIDDEN_ROOT", `${field} cannot reference filesystem root "/"`, {field});
  }
  if (normalized.endsWith("/")) {
    if (!allowTrailingSlash) {
      throw new EmulationFenceError("TRAILING_SLASH", `${field} must reference a file, not a directory`, {field});
    }
    normalized = normalized.slice(0, -1);
    if (!normalized || normalized.endsWith("/")) {
      throw new EmulationFenceError("PATH_TRAVERSAL", `${field} contains empty path segments`, {field});
    }
  }

  const segments = normalized.slice(1).split("/");
  if (segments.length === 0 || segments.some(seg => !seg || seg === "." || seg === "..")) {
    throw new EmulationFenceError("PATH_TRAVERSAL", `${field} contains forbidden traversal or empty segments`, {field});
  }

  if (FORBIDDEN_ROOTS.some(root => normalized === root || normalized.startsWith(root + "/"))) {
    throw new EmulationFenceError("FORBIDDEN_ROOT", `${field} targets a restricted system directory`, {field});
  }

  if (allowedRoots) {
    const roots = normalizeAllowedRoots(allowedRoots, field);
    const contained = roots.some(root =>
      requireStrictlyInsideRoot
        ? normalized.startsWith(root + "/")
        : (normalized === root || normalized.startsWith(root + "/")),
    );
    if (!contained) {
      throw new EmulationFenceError("OUTSIDE_ALLOWED_ROOT", `${field} is outside permitted emulation directories`, {field});
    }
  }

  return normalized;
}

// Validate an emulator executable path strictly.
export function validateEmulatorPath(rawPath, options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  const field = "emulatorPath";
  const path = validatePosixPath(rawPath, {
    field,
    allowEmpty: false,
    allowTrailingSlash: false,
    allowedRoots: opts.allowedRoots,
    requireStrictlyInsideRoot: true,
  });
  if (FORBIDDEN_BINARIES.has(path) || (opts.blockShells !== false && SHELL_BINARIES.has(path))) {
    throw new EmulationFenceError("FORBIDDEN_BINARY", `${field} targets a blocked privilege or shell executable`, {field});
  }
  return path;
}

// Validate a ROM file path strictly (non-empty absolute POSIX file path,
// optional allowedRoots containment and case-insensitive extension whitelist).
export function validateRomPath(rawPath, options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  const field = "romPath";
  const path = validatePosixPath(rawPath, {
    field,
    allowEmpty: false,
    allowTrailingSlash: false,
    allowedRoots: opts.allowedRoots,
    requireStrictlyInsideRoot: true,
  });
  const base = path.slice(path.lastIndexOf("/") + 1);
  if (!base || base === "." || base === "..") {
    throw new EmulationFenceError("INVALID_FILENAME", `${field} has an invalid filename`, {field});
  }
  if (opts.allowedExtensions !== undefined && opts.allowedExtensions !== null) {
    if (!Array.isArray(opts.allowedExtensions) || opts.allowedExtensions.length === 0) {
      throw new EmulationFenceError("INVALID_EXTENSION", `${field}: allowedExtensions must be a non-empty array`, {field});
    }
    const normalizedExts = new Set(
      opts.allowedExtensions
        .filter(ext => typeof ext === "string" && ext.trim())
        .map(ext => {
          const lower = ext.trim().toLowerCase();
          return lower.startsWith(".") ? lower : "." + lower;
        }),
    );
    const dot = base.lastIndexOf(".");
    const ext = dot > 0 ? base.slice(dot).toLowerCase() : "";
    if (!ext || !normalizedExts.has(ext)) {
      throw new EmulationFenceError("INVALID_EXTENSION", `${field} does not match an allowed ROM extension`, {field});
    }
  }
  return path;
}

// Validate an emulation directory boundary (ROM root, start_dir, save dir).
export function validateDirectoryBoundary(rawDir, options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  return validatePosixPath(rawDir, {
    field: opts.field ?? "directory",
    allowEmpty: opts.allowEmpty === true,
    allowTrailingSlash: opts.allowTrailingSlash !== false,
    allowedRoots: opts.allowedRoots,
    requireStrictlyInsideRoot: false,
  });
}

// Atomically validate all fields of an emulation shortcut launch specification
// before any bridge write or state transition occurs.
export function validateEmulationLaunchSpec(spec, options = {}) {
  if (!spec || typeof spec !== "object" || Array.isArray(spec)) {
    throw new EmulationFenceError("INVALID_SPEC", "Emulation launch spec must be a plain object", {field: "spec"});
  }
  const opts = options && typeof options === "object" ? options : {};
  let name;
  try {
    name = shortcutName(spec.name);
  } catch (err) {
    throw new EmulationFenceError("INVALID_NAME", err?.message ?? "Invalid emulation shortcut name", {field: "name"});
  }
  const emulatorPath = validateEmulatorPath(spec.emulatorPath, {
    allowedRoots: opts.allowedEmulatorRoots,
    blockShells: opts.blockShells,
  });
  let romPath = null;
  if (opts.requireRom !== false || spec.romPath !== undefined) {
    romPath = validateRomPath(spec.romPath, {
      allowedRoots: opts.allowedRomRoots,
      allowedExtensions: opts.allowedRomExtensions,
    });
  }
  const romDir = spec.romDir !== undefined
    ? validateDirectoryBoundary(spec.romDir, {
      field: "romDir",
      allowEmpty: true,
      allowTrailingSlash: true,
      allowedRoots: opts.allowedRomRoots,
    })
    : "";
  let launchOptions = "";
  if (spec.launchOptions !== undefined) {
    try {
      launchOptions = shortcutArgs(spec.launchOptions, {allowCommand: opts.allowCommand === true});
    } catch (err) {
      throw new EmulationFenceError(
        "INVALID_LAUNCH_OPTIONS",
        err?.message ?? "Invalid emulation launch options",
        {field: "launchOptions"},
      );
    }
  }
  let icon;
  if (spec.icon !== undefined) {
    try {
      icon = shortcutIcon(spec.icon);
    } catch (err) {
      throw new EmulationFenceError("INVALID_ICON", err?.message ?? "Invalid emulation shortcut icon", {field: "icon"});
    }
  }
  const result = {name, emulatorPath, romPath, romDir, launchOptions};
  if (icon !== undefined) result.icon = icon;
  return Object.freeze(result);
}

// Strict state-fence controller for Emulation shortcut lifecycle operations.
// Enforces legal state transitions, atomic rollback on errors, epoch isolation,
// and drop-in compatibility with services/apps.js (add, remove, call, setVisible, dispose).
export function createEmulationStateFence(options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  let state = FENCE_STATES.IDLE;
  let visible = true;
  let readOnly = false;
  let disposed = false;
  let epoch = 0;
  let serial = 0;
  let addEpoch = 0;
  let statusTask = null;
  const observed = new Map();
  const removals = new Map();

  function snapshot() {
    return Object.freeze({
      state,
      epoch,
      visible,
      readOnly,
      disposed,
      observedCount: observed.size,
      pendingRemovalCount: removals.size,
    });
  }

  function assertTransition(nextState) {
    if (typeof nextState !== "string" || !Object.hasOwn(ALLOWED_TRANSITIONS, nextState)) {
      throw new EmulationFenceError(
        "INVALID_STATE_TRANSITION",
        `Unknown emulation fence state: ${String(nextState)}`,
        {field: "state", state},
      );
    }
    if (!ALLOWED_TRANSITIONS[state].has(nextState)) {
      throw new EmulationFenceError(
        "INVALID_STATE_TRANSITION",
        `Illegal emulation fence transition from "${state}" to "${nextState}"`,
        {field: "state", state},
      );
    }
  }

  function transition(nextState) {
    assertTransition(nextState);
    state = nextState;
    if (nextState === FENCE_STATES.HIDDEN) {
      visible = false;
      epoch++;
      observed.clear();
      removals.clear();
      statusTask = null;
    } else if (nextState === FENCE_STATES.IDLE && !visible) {
      visible = true;
    } else if (nextState === FENCE_STATES.READ_ONLY) {
      readOnly = true;
      epoch++;
      removals.clear();
    } else if (nextState === FENCE_STATES.DISPOSED) {
      disposed = true;
      epoch++;
      observed.clear();
      removals.clear();
      statusTask = null;
    }
    return snapshot();
  }

  function assertActiveForRead() {
    if (disposed || state === FENCE_STATES.DISPOSED) {
      throw new EmulationFenceError("FENCE_DISPOSED", "Emulation fence is disposed", {state});
    }
    if (!visible || state === FENCE_STATES.HIDDEN) {
      throw new EmulationFenceError("FENCE_HIDDEN", "Emulation fence is hidden", {state});
    }
  }

  function assertActiveForWrite() {
    assertActiveForRead();
    if (readOnly || state === FENCE_STATES.READ_ONLY) {
      throw new EmulationFenceError("FENCE_READ_ONLY", "Emulation fence is read-only", {state});
    }
  }

  function parseStatusMap(value) {
    const obj = value && typeof value === "object" && !Array.isArray(value) ? value.shortcuts : null;
    if (!obj || typeof obj !== "object" || Array.isArray(obj)) return null;
    const entries = Object.entries(obj);
    if (entries.length > MAX_OBSERVED_SHORTCUTS) return null;
    const next = new Map();
    const seenIds = new Set();
    for (const [appKey, rawId] of entries) {
      const id = Number.isInteger(rawId) ? appId(rawId) : undefined;
      if (!validAppKey(appKey) || !id || seenIds.has(id)) return null;
      next.set(appKey, id);
      seenIds.add(id);
    }
    return next;
  }

  function restoreIdleIfUnchanged(expectedState, startEpoch) {
    if (!disposed && !readOnly && visible && state === expectedState && epoch === startEpoch) {
      state = removals.size > 0 ? FENCE_STATES.REMOVING : FENCE_STATES.IDLE;
    }
  }

  function observe(dispatch) {
    assertActiveForRead();
    if (typeof dispatch !== "function") {
      throw new EmulationFenceError("INVALID_DISPATCH", "observe requires a dispatch function", {field: "dispatch", state});
    }
    if (state !== FENCE_STATES.IDLE && state !== FENCE_STATES.REMOVING && state !== FENCE_STATES.READ_ONLY) {
      throw new EmulationFenceError("FENCE_BUSY", `Cannot observe while fence state is "${state}"`, {state});
    }
    const seq = ++serial;
    const startEpoch = epoch;
    const enteredObserving = state === FENCE_STATES.IDLE;
    if (enteredObserving) state = FENCE_STATES.OBSERVING;

    let rawPromise;
    try {
      rawPromise = Promise.resolve(dispatch());
    } catch (err) {
      if (enteredObserving) restoreIdleIfUnchanged(FENCE_STATES.OBSERVING, startEpoch);
      throw err;
    }

    const task = rawPromise.then(value => {
      if (enteredObserving) restoreIdleIfUnchanged(FENCE_STATES.OBSERVING, startEpoch);
      if (!disposed && visible && startEpoch === epoch && seq === serial) {
        const next = parseStatusMap(value);
        if (!next) {
          epoch++;
          observed.clear();
          removals.clear();
          if (!disposed && !readOnly && visible) state = FENCE_STATES.IDLE;
        } else {
          for (const [appKey, item] of removals) {
            if (next.get(appKey) !== item.id) removals.delete(appKey);
          }
          observed.clear();
          for (const [appKey, id] of next) observed.set(appKey, id);
          if (!disposed && !readOnly && visible && state === FENCE_STATES.REMOVING && removals.size === 0) {
            state = FENCE_STATES.IDLE;
          }
        }
      }
      return value;
    }, err => {
      if (enteredObserving) restoreIdleIfUnchanged(FENCE_STATES.OBSERVING, startEpoch);
      if (!disposed && visible && startEpoch === epoch && seq === serial) {
        epoch++;
        observed.clear();
        removals.clear();
        if (!disposed && !readOnly && visible) state = FENCE_STATES.IDLE;
      }
      throw err;
    });

    statusTask = task;
    const done = () => { if (statusTask === task) statusTask = null; };
    task.then(done, done);
    return task;
  }

  function add(specOrDispatch, maybeDispatch) {
    const hasSpec = typeof specOrDispatch !== "function";
    const dispatch = hasSpec ? maybeDispatch : specOrDispatch;
    // Validate inputs & state BEFORE mutating fence state or bumping epoch!
    assertActiveForWrite();
    if (typeof dispatch !== "function") {
      throw new EmulationFenceError("INVALID_DISPATCH", "add requires a dispatch function", {field: "dispatch", state});
    }
    let validatedSpec = null;
    if (hasSpec) {
      validatedSpec = validateEmulationLaunchSpec(specOrDispatch, opts);
    }
    if (state !== FENCE_STATES.IDLE && state !== FENCE_STATES.REMOVING) {
      throw new EmulationFenceError("FENCE_BUSY", `Cannot add shortcut while fence state is "${state}"`, {state});
    }

    addEpoch++;
    const startEpoch = ++epoch;
    removals.clear();
    state = FENCE_STATES.ADDING;

    let task;
    try {
      task = Promise.resolve(hasSpec ? dispatch(validatedSpec) : dispatch());
    } catch (err) {
      restoreIdleIfUnchanged(FENCE_STATES.ADDING, startEpoch);
      throw err;
    }

    const done = () => {
      restoreIdleIfUnchanged(FENCE_STATES.ADDING, startEpoch);
    };
    task.then(done, done);
    return task;
  }

  function remove(rawId, dispatch) {
    assertActiveForWrite();
    const id = Number.isInteger(rawId) ? appId(rawId) : undefined;
    if (!id) {
      throw new EmulationFenceError("INVALID_APP_ID", "remove requires a valid positive u32 AppID", {field: "appid", state});
    }
    if (typeof dispatch !== "function") {
      throw new EmulationFenceError("INVALID_DISPATCH", "remove requires a dispatch function", {field: "dispatch", state});
    }
    if (state !== FENCE_STATES.IDLE && state !== FENCE_STATES.REMOVING) {
      throw new EmulationFenceError("FENCE_BUSY", `Cannot remove shortcut while fence state is "${state}"`, {state});
    }
    const appKey = [...observed].find(([, value]) => value === id)?.[0];
    if (!appKey) {
      throw new EmulationFenceError(
        "UNOBSERVED_SHORTCUT",
        "Shortcut removal not verified: AppID is not in the current observed Emulation mapping",
        {field: "appid", state},
      );
    }
    const prior = removals.get(appKey);
    if (prior && prior.id === id && !prior.claimed) return prior.promise;
    if (prior) {
      throw new EmulationFenceError(
        "REMOVAL_IN_PROGRESS",
        "Shortcut removal already claimed or pending for this Emulation entry",
        {field: "appid", state},
      );
    }

    const startEpoch = epoch;
    const item = {id, epoch: startEpoch, addEpoch, claimed: false, promise: null};
    removals.set(appKey, item);
    state = FENCE_STATES.REMOVING;

    let operation;
    try {
      operation = dispatch();
    } catch (err) {
      removals.delete(appKey);
      restoreIdleIfUnchanged(FENCE_STATES.REMOVING, startEpoch);
      throw err;
    }

    item.promise = Promise.resolve(operation).then(ok => {
      if (ok !== true) {
        throw new EmulationFenceError(
          "REMOVAL_NOT_VERIFIED",
          "Shortcut removal not verified. Retain the Emulation record and check the current shortcut before retrying.",
          {field: "appid", state},
        );
      }
      return ok;
    });

    item.promise.catch(() => {
      if (!item.claimed && removals.get(appKey) === item) {
        removals.delete(appKey);
        restoreIdleIfUnchanged(FENCE_STATES.REMOVING, startEpoch);
      }
    });
    return item.promise;
  }

  async function clear(args, dispatch) {
    assertActiveForWrite();
    if (typeof dispatch !== "function") {
      throw new EmulationFenceError("INVALID_DISPATCH", "clear requires a dispatch function", {field: "dispatch", state});
    }
    if (!Array.isArray(args) || args.length !== 3) {
      throw new EmulationFenceError("INVALID_CLEAR_ARGS", "clear_shortcut requires [appKey, keep, expected]", {field: "args", state});
    }
    const [appKey, keep, expected] = args;
    const expectedId = Number.isInteger(expected) ? appId(expected) : undefined;
    if (!validAppKey(appKey) || typeof keep !== "boolean" || (keep ? !expectedId : expected !== null)) {
      throw new EmulationFenceError("INVALID_CLEAR_ARGS", "Invalid clear_shortcut arguments", {field: "args", state});
    }
    const item = removals.get(appKey);
    if (!item || item.claimed || item.id !== observed.get(appKey) || (keep && expectedId !== item.id)) {
      throw new EmulationFenceError(
        "REMOVAL_NOT_VERIFIED",
        "Shortcut removal not verified. Retain the Emulation record and check the current shortcut before retrying.",
        {field: "appKey", state},
      );
    }

    item.claimed = true;
    const startEpoch = item.epoch;
    try {
      await item.promise;
      const pendingStatus = statusTask;
      if (pendingStatus) await pendingStatus;
      if (disposed || readOnly || !visible || statusTask || state === FENCE_STATES.ADDING
          || item.epoch !== epoch || item.addEpoch !== addEpoch
          || removals.get(appKey) !== item || observed.get(appKey) !== item.id) {
        throw new EmulationFenceError(
          "STATUS_DRIFT",
          "Emulation state drifted before clear_shortcut could commit",
          {field: "appKey", state},
        );
      }
      state = FENCE_STATES.CLEARING;
      const res = await dispatch();
      observed.delete(appKey);
      return res;
    } finally {
      if (removals.get(appKey) === item) removals.delete(appKey);
      if (!disposed && !readOnly && visible) {
        if (state === FENCE_STATES.CLEARING || state === FENCE_STATES.REMOVING) {
          state = removals.size > 0 ? FENCE_STATES.REMOVING : FENCE_STATES.IDLE;
        }
      }
    }
  }

  function setVisible(nextVisible) {
    if (disposed || state === FENCE_STATES.DISPOSED) {
      throw new EmulationFenceError("FENCE_DISPOSED", "Cannot change visibility on a disposed fence", {state});
    }
    const flag = Boolean(nextVisible);
    if (!flag) {
      visible = false;
      epoch++;
      observed.clear();
      removals.clear();
      statusTask = null;
      if (!readOnly) state = FENCE_STATES.HIDDEN;
    } else {
      visible = true;
      if (!readOnly && state === FENCE_STATES.HIDDEN) state = FENCE_STATES.IDLE;
    }
    return snapshot();
  }

  function restrict() {
    if (disposed || state === FENCE_STATES.DISPOSED) return snapshot();
    readOnly = true;
    epoch++;
    removals.clear();
    state = FENCE_STATES.READ_ONLY;
    return snapshot();
  }

  function dispose() {
    if (disposed) return snapshot();
    disposed = true;
    epoch++;
    observed.clear();
    removals.clear();
    statusTask = null;
    state = FENCE_STATES.DISPOSED;
    return snapshot();
  }

  function call(method, args = [], dispatch) {
    if (method === "get_status" && Array.isArray(args) && args.length === 0) {
      if (!visible || disposed) return Promise.resolve(dispatch());
      return observe(dispatch);
    }
    if (method === "clear_shortcut") {
      return clear(args, dispatch);
    }
    if (method === "record_shortcut" && Array.isArray(args) && validAppKey(args[0])) {
      removals.delete(args[0]);
      observed.delete(args[0]);
      serial++;
      if (!disposed && !readOnly && visible && state === FENCE_STATES.REMOVING && removals.size === 0) {
        state = FENCE_STATES.IDLE;
      }
    }
    return dispatch();
  }

  return Object.freeze({
    snapshot,
    transition,
    observe,
    add,
    remove,
    clear,
    call,
    setVisible,
    restrict,
    dispose,
  });
}
