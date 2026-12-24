// LSFG-VK + SGSR patch_tweaks bridge hardening (P06b).
// Never throws unhandled exceptions: null/undefined/non-object payloads,
// missing/invalid fields, and backend RPC failures always settle to a
// frozen structured result/error object with a safe fallback tweaks tree.

import {appId} from "./bridge.js";
import {createPanelCalibrationBridge} from "./panel_calibration.js";

export const DEFAULT_LSFG_TARGET_PLUGIN = "Armada Control";

const MAX_OPS = 128;
const MAX_PATH_DEPTH = 8;
const MAX_KEY_LEN = 128;
const MAX_VALUE_LEN = 2048;
const MAX_ENV_ENTRIES = 256;
const MAX_GAME_ENTRIES = 1024;
const CONTROL_CHARS = /[\x00-\x1f\x7f\u061c\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff]/;
const FORBIDDEN_KEYS = new Set(["__proto__", "constructor", "prototype"]);
const ALLOWED_ROOT_SEGMENTS = new Set(["global", "games"]);

export const EMPTY_TWEAKS = Object.freeze({
  global: Object.freeze({env: Object.freeze({})}),
  games: Object.freeze({}),
});

function isPlainObject(value) {
  if (!value || typeof value !== "object" || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

function setSafeProp(target, key, value) {
  Object.defineProperty(target, key, {
    value,
    enumerable: true,
    configurable: true,
    writable: true,
  });
}

function isSafeKey(key) {
  return typeof key === "string"
    && key.length > 0
    && key.length <= MAX_KEY_LEN
    && key.trim() === key
    && !FORBIDDEN_KEYS.has(key)
    && !CONTROL_CHARS.test(key);
}

function sanitizeEnvMap(rawEnv, warnings, contextLabel) {
  const out = {};
  if (rawEnv === undefined) return Object.freeze(out);
  if (!rawEnv || typeof rawEnv !== "object" || Array.isArray(rawEnv)) {
    warnings.push(`invalid_${contextLabel}_env`);
    return Object.freeze(out);
  }
  const keys = Object.keys(rawEnv);
  const limit = Math.min(keys.length, MAX_ENV_ENTRIES);
  if (keys.length > MAX_ENV_ENTRIES) warnings.push(`truncated_${contextLabel}_env`);
  for (let i = 0; i < limit; i++) {
    const key = keys[i];
    if (!isSafeKey(key)) {
      warnings.push(`skipped_invalid_env_key:${contextLabel}`);
      continue;
    }
    let val;
    try {
      val = rawEnv[key];
    } catch {
      warnings.push(`env_read_error:${contextLabel}`);
      continue;
    }
    if (typeof val !== "string" || val.length > MAX_VALUE_LEN || CONTROL_CHARS.test(val)) {
      warnings.push(`skipped_invalid_env_value:${contextLabel}.${key}`);
      continue;
    }
    setSafeProp(out, key, val);
  }
  return Object.freeze(out);
}

// Safely normalize any patch_tweaks response payload into a frozen tweaks tree.
// Never throws even on null, undefined, primitives, arrays, or throwing getters.
export function normalizeTweaksPayload(raw) {
  const warnings = [];
  try {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      warnings.push("payload_not_object");
      return Object.freeze({
        tweaks: EMPTY_TWEAKS,
        valid: false,
        fallback: true,
        warnings: Object.freeze(warnings),
      });
    }

    if (!Object.hasOwn(raw, "tweaks")) {
      warnings.push("missing_tweaks");
      return Object.freeze({
        tweaks: EMPTY_TWEAKS,
        valid: false,
        fallback: true,
        warnings: Object.freeze(warnings),
      });
    }

    const rawTweaks = raw.tweaks;
    if (!rawTweaks || typeof rawTweaks !== "object" || Array.isArray(rawTweaks)) {
      warnings.push("invalid_tweaks");
      return Object.freeze({
        tweaks: EMPTY_TWEAKS,
        valid: false,
        fallback: true,
        warnings: Object.freeze(warnings),
      });
    }

    let partialFallback = false;
    let globalEnv = Object.freeze({});
    if (!Object.hasOwn(rawTweaks, "global") || rawTweaks.global === undefined) {
      warnings.push("missing_global");
      partialFallback = true;
    } else if (!rawTweaks.global || typeof rawTweaks.global !== "object" || Array.isArray(rawTweaks.global)) {
      warnings.push("invalid_global");
      partialFallback = true;
    } else {
      globalEnv = sanitizeEnvMap(
        Object.hasOwn(rawTweaks.global, "env") ? rawTweaks.global.env : undefined,
        warnings,
        "global",
      );
    }

    const gamesOut = {};
    if (!Object.hasOwn(rawTweaks, "games") || rawTweaks.games === undefined) {
      warnings.push("missing_games");
      partialFallback = true;
    } else if (!rawTweaks.games || typeof rawTweaks.games !== "object" || Array.isArray(rawTweaks.games)) {
      warnings.push("invalid_games");
      partialFallback = true;
    } else {
      const gameKeys = Object.keys(rawTweaks.games);
      const limit = Math.min(gameKeys.length, MAX_GAME_ENTRIES);
      if (gameKeys.length > MAX_GAME_ENTRIES) warnings.push("truncated_games");
      for (let i = 0; i < limit; i++) {
        const key = gameKeys[i];
        if (!isSafeKey(key)) {
          warnings.push("skipped_invalid_game_key");
          continue;
        }
        let entry;
        try {
          entry = rawTweaks.games[key];
        } catch {
          warnings.push(`game_read_error:${key}`);
          continue;
        }
        if (!entry || typeof entry !== "object" || Array.isArray(entry)) {
          warnings.push(`skipped_invalid_game_entry:${key}`);
          continue;
        }
        let enabled = false;
        if (Object.hasOwn(entry, "enabled")) {
          if (typeof entry.enabled === "boolean") {
            enabled = entry.enabled;
          } else {
            warnings.push(`invalid_game_enabled:${key}`);
          }
        }
        const env = sanitizeEnvMap(
          Object.hasOwn(entry, "env") ? entry.env : undefined,
          warnings,
          `game_${key}`,
        );
        setSafeProp(gamesOut, key, Object.freeze({enabled, env}));
      }
    }

    return Object.freeze({
      tweaks: Object.freeze({
        global: Object.freeze({env: globalEnv}),
        games: Object.freeze(gamesOut),
      }),
      valid: true,
      fallback: partialFallback,
      warnings: Object.freeze(warnings),
    });
  } catch {
    warnings.push("payload_read_error");
    return Object.freeze({
      tweaks: EMPTY_TWEAKS,
      valid: false,
      fallback: true,
      warnings: Object.freeze(warnings),
    });
  }
}

function sanitizePatchValue(value, depth = 0) {
  if (value === null || typeof value === "boolean") return {ok: true, value};
  if (typeof value === "number") {
    return Number.isFinite(value) ? {ok: true, value} : {ok: false, reason: "non_finite_number"};
  }
  if (typeof value === "string") {
    if (value.length > MAX_VALUE_LEN || CONTROL_CHARS.test(value)) {
      return {ok: false, reason: "invalid_string_value"};
    }
    return {ok: true, value};
  }
  if (depth < 2 && isPlainObject(value)) {
    const out = {};
    const keys = Object.keys(value);
    if (keys.length > MAX_ENV_ENTRIES) return {ok: false, reason: "object_value_too_large"};
    for (const key of keys) {
      if (!isSafeKey(key)) return {ok: false, reason: "invalid_object_key"};
      const nested = sanitizePatchValue(value[key], depth + 1);
      if (!nested.ok) return nested;
      setSafeProp(out, key, nested.value);
    }
    return {ok: true, value: Object.freeze(out)};
  }
  return {ok: false, reason: "unsupported_value_type"};
}

// Validate and freeze patch_tweaks ops before RPC dispatch.
// null/undefined safely fall back to a read-only empty ops list ([]).
export function validatePatchTweaksOps(rawOps) {
  if (rawOps === undefined || rawOps === null) {
    return Object.freeze({
      valid: true,
      ops: Object.freeze([]),
      fallback: true,
      error: null,
      warnings: Object.freeze(["ops_null_fallback_empty"]),
    });
  }
  if (!Array.isArray(rawOps)) {
    return Object.freeze({
      valid: false,
      ops: Object.freeze([]),
      fallback: true,
      error: Object.freeze({
        code: "INVALID_OPS",
        message: "patch_tweaks ops must be an array",
        cause: "invalid_payload_type",
        retryable: false,
      }),
      warnings: Object.freeze(["ops_not_array"]),
    });
  }
  if (rawOps.length > MAX_OPS) {
    return Object.freeze({
      valid: false,
      ops: Object.freeze([]),
      fallback: true,
      error: Object.freeze({
        code: "OPS_LIMIT_EXCEEDED",
        message: `patch_tweaks ops exceeds maximum of ${MAX_OPS} operations`,
        cause: "ops_limit_exceeded",
        retryable: false,
      }),
      warnings: Object.freeze(["ops_limit_exceeded"]),
    });
  }

  const cleanOps = [];
  for (let i = 0; i < rawOps.length; i++) {
    const rawOp = rawOps[i];
    if (!isPlainObject(rawOp)) {
      return Object.freeze({
        valid: false,
        ops: Object.freeze([]),
        fallback: true,
        error: Object.freeze({
          code: "INVALID_OP_FIELD",
          message: `patch_tweaks op[${i}] must be a plain object`,
          cause: "invalid_op_object",
          index: i,
          retryable: false,
        }),
        warnings: Object.freeze([`invalid_op_${i}`]),
      });
    }
    const rawPath = Object.hasOwn(rawOp, "path") ? rawOp.path : undefined;
    if (!Array.isArray(rawPath) || rawPath.length === 0 || rawPath.length > MAX_PATH_DEPTH) {
      return Object.freeze({
        valid: false,
        ops: Object.freeze([]),
        fallback: true,
        error: Object.freeze({
          code: "INVALID_OP_FIELD",
          message: `patch_tweaks op[${i}].path must be a non-empty array of 1..${MAX_PATH_DEPTH} segments`,
          cause: "invalid_op_path",
          index: i,
          retryable: false,
        }),
        warnings: Object.freeze([`invalid_op_path_${i}`]),
      });
    }
    const cleanPath = [];
    for (let j = 0; j < rawPath.length; j++) {
      const seg = rawPath[j];
      if (!isSafeKey(seg)) {
        return Object.freeze({
          valid: false,
          ops: Object.freeze([]),
          fallback: true,
          error: Object.freeze({
            code: "INVALID_OP_FIELD",
            message: `patch_tweaks op[${i}].path[${j}] is invalid or forbidden`,
            cause: "invalid_path_segment",
            index: i,
            retryable: false,
          }),
          warnings: Object.freeze([`invalid_op_segment_${i}_${j}`]),
        });
      }
      cleanPath.push(seg);
    }
    if (!ALLOWED_ROOT_SEGMENTS.has(cleanPath[0])) {
      return Object.freeze({
        valid: false,
        ops: Object.freeze([]),
        fallback: true,
        error: Object.freeze({
          code: "INVALID_OP_FIELD",
          message: `patch_tweaks op[${i}].path root must be "global" or "games"`,
          cause: "invalid_path_root",
          index: i,
          retryable: false,
        }),
        warnings: Object.freeze([`invalid_op_root_${i}`]),
      });
    }

    const isRemove = Object.hasOwn(rawOp, "remove") && rawOp.remove === true;
    const hasValue = Object.hasOwn(rawOp, "value");
    if (Object.hasOwn(rawOp, "remove") && typeof rawOp.remove !== "boolean") {
      return Object.freeze({
        valid: false,
        ops: Object.freeze([]),
        fallback: true,
        error: Object.freeze({
          code: "INVALID_OP_FIELD",
          message: `patch_tweaks op[${i}].remove must be a boolean`,
          cause: "invalid_remove_flag",
          index: i,
          retryable: false,
        }),
        warnings: Object.freeze([`invalid_op_remove_${i}`]),
      });
    }
    if (!isRemove && !hasValue) {
      return Object.freeze({
        valid: false,
        ops: Object.freeze([]),
        fallback: true,
        error: Object.freeze({
          code: "INVALID_OP_FIELD",
          message: `patch_tweaks op[${i}] requires a value or remove: true`,
          cause: "missing_op_value",
          index: i,
          retryable: false,
        }),
        warnings: Object.freeze([`missing_op_value_${i}`]),
      });
    }

    if (isRemove) {
      cleanOps.push(Object.freeze({path: Object.freeze(cleanPath), remove: true}));
    } else {
      const checked = sanitizePatchValue(rawOp.value);
      if (!checked.ok) {
        return Object.freeze({
          valid: false,
          ops: Object.freeze([]),
          fallback: true,
          error: Object.freeze({
            code: "INVALID_OP_FIELD",
            message: `patch_tweaks op[${i}].value is invalid (${checked.reason})`,
            cause: checked.reason,
            index: i,
            retryable: false,
          }),
          warnings: Object.freeze([`invalid_op_value_${i}`]),
        });
      }
      cleanOps.push(Object.freeze({path: Object.freeze(cleanPath), value: checked.value}));
    }
  }

  return Object.freeze({
    valid: true,
    ops: Object.freeze(cleanOps),
    fallback: false,
    error: null,
    warnings: Object.freeze([]),
  });
}

function normalizeRpcException(err) {
  let code = "RPC_ERROR";
  let message = "patch_tweaks RPC failed";
  let cause = "rpc_exception";
  let retryable = true;

  if (err && typeof err === "object") {
    if (typeof err.code === "string" && err.code.trim()) {
      code = err.code.trim();
    }
    if (typeof err.message === "string" && err.message.trim()) {
      message = err.message.trim();
    }
    if (typeof err.cause === "string" && err.cause.trim()) {
      cause = err.cause.trim();
    } else if (err.cause instanceof Error && err.cause.message) {
      cause = err.cause.message;
    }
    if (typeof err.retryable === "boolean") {
      retryable = err.retryable;
    } else if (/permission|denied|unauthorized|read[- ]only|identity mismatch|disposed/i.test(message)
        || code === "BRIDGE_DISPOSED" || code === "BRIDGE_READ_ONLY" || code === "STRICT_CONSENT_DENIED") {
      retryable = false;
    } else if (/timed?\s*out|timeout/i.test(message)) {
      code = "RPC_TIMEOUT";
      cause = "timeout";
      retryable = true;
    }
  } else if (typeof err === "string" && err.trim()) {
    message = err.trim();
    if (/timed?\s*out|timeout/i.test(message)) {
      code = "RPC_TIMEOUT";
      cause = "timeout";
    } else if (/permission|denied|read[- ]only/i.test(message)) {
      retryable = false;
    }
  }

  return Object.freeze({code, message, cause, retryable});
}

// Extract a game's Turnip rendering mode safely from a tweaks payload.
// Never throws on null/undefined/missing/invalid structures.
export function extractGameTurnipMode(rawPayload, targetAppId) {
  const id = appId(targetAppId);
  if (!id) {
    return Object.freeze({appid: null, enabled: false, mode: "unknown", valid: false});
  }
  const normalized = rawPayload && Object.hasOwn(rawPayload, "tweaks")
    ? normalizeTweaksPayload(rawPayload)
    : normalizeTweaksPayload({tweaks: rawPayload});
  if (!normalized.valid) {
    return Object.freeze({appid: id, enabled: false, mode: "unknown", valid: false});
  }
  const key = String(id);
  const game = Object.hasOwn(normalized.tweaks.games, key) ? normalized.tweaks.games[key] : null;
  if (!game) {
    return Object.freeze({appid: id, enabled: false, mode: "auto", valid: true});
  }
  const rawDebug = Object.hasOwn(game.env, "TU_DEBUG") ? game.env.TU_DEBUG : "";
  const tokens = rawDebug.split(",").map(part => part.trim().toLowerCase()).filter(Boolean);
  const hasSysmem = tokens.includes("sysmem");
  const hasGmem = tokens.includes("gmem");
  let mode = "auto";
  if (hasSysmem && hasGmem) mode = "unknown";
  else if (hasSysmem) mode = "sysmem";
  else if (hasGmem) mode = "gmem";
  return Object.freeze({
    appid: id,
    enabled: game.enabled === true,
    mode,
    valid: mode !== "unknown",
  });
}

// Safe async wrapper around a patch_tweaks backend RPC.
// NEVER throws unhandled exceptions (sync or async); always resolves to a
// frozen structured { ok, tweaks, fallback, error, warnings } object.
export async function patchTweaks(rpc, ops, options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  const checked = validatePatchTweaksOps(ops);
  if (!checked.valid) {
    return Object.freeze({
      ok: false,
      tweaks: EMPTY_TWEAKS,
      fallback: true,
      error: checked.error,
      warnings: checked.warnings,
    });
  }

  const isWrite = checked.ops.length > 0;
  if (opts.live === false) {
    return Object.freeze({
      ok: false,
      tweaks: EMPTY_TWEAKS,
      fallback: true,
      error: Object.freeze({
        code: "DISPOSED",
        message: "Bridge session is disposed",
        cause: "bridge_disposed",
        retryable: false,
      }),
      warnings: checked.warnings,
    });
  }
  if (isWrite && opts.readOnly === true) {
    return Object.freeze({
      ok: false,
      tweaks: EMPTY_TWEAKS,
      fallback: true,
      error: Object.freeze({
        code: "READ_ONLY",
        message: "Cannot write patch_tweaks in read-only mode",
        cause: "read_only",
        retryable: false,
      }),
      warnings: checked.warnings,
    });
  }
  if (typeof rpc !== "function") {
    return Object.freeze({
      ok: false,
      tweaks: EMPTY_TWEAKS,
      fallback: true,
      error: Object.freeze({
        code: "RPC_UNAVAILABLE",
        message: "patch_tweaks RPC handler is unavailable",
        cause: "missing_rpc",
        retryable: false,
      }),
      warnings: checked.warnings,
    });
  }

  let rawResponse;
  try {
    rawResponse = await rpc(checked.ops);
  } catch (err) {
    return Object.freeze({
      ok: false,
      tweaks: EMPTY_TWEAKS,
      fallback: true,
      error: normalizeRpcException(err),
      warnings: checked.warnings,
    });
  }

  if (rawResponse && typeof rawResponse === "object" && !Array.isArray(rawResponse)) {
    const hasBackendError = (Object.hasOwn(rawResponse, "ok") && rawResponse.ok === false)
      || (Object.hasOwn(rawResponse, "error") && Boolean(rawResponse.error));
    if (hasBackendError) {
      const errSource = Object.hasOwn(rawResponse, "error") && rawResponse.error
        ? rawResponse.error
        : {code: rawResponse.code ?? "BACKEND_ERROR", message: rawResponse.message ?? "patch_tweaks backend error"};
      const normalizedErr = normalizeRpcException(
        typeof errSource === "string"
          ? {code: rawResponse.code ?? "BACKEND_ERROR", message: errSource}
          : errSource,
      );
      return Object.freeze({
        ok: false,
        tweaks: EMPTY_TWEAKS,
        fallback: true,
        error: Object.freeze({
          code: normalizedErr.code === "RPC_ERROR" ? "BACKEND_ERROR" : normalizedErr.code,
          message: normalizedErr.message,
          cause: normalizedErr.cause,
          retryable: normalizedErr.retryable,
        }),
        warnings: checked.warnings,
      });
    }
  }

  const normalized = normalizeTweaksPayload(rawResponse);
  const mergedWarnings = Object.freeze([...checked.warnings, ...normalized.warnings]);
  if (!normalized.valid) {
    return Object.freeze({
      ok: false,
      tweaks: EMPTY_TWEAKS,
      fallback: true,
      error: Object.freeze({
        code: "INVALID_RESPONSE",
        message: "patch_tweaks backend returned null or malformed payload",
        cause: normalized.warnings[0] ?? "invalid_response",
        retryable: false,
      }),
      warnings: mergedWarnings,
    });
  }

  return Object.freeze({
    ok: true,
    tweaks: normalized.tweaks,
    fallback: checked.fallback || normalized.fallback,
    error: null,
    warnings: mergedWarnings,
  });
}

// Create a bridge-bound LSFG patch_tweaks service.
// Respects bridge.live, bridge.readOnly, and bridge.strictConsent (Steam-parity
// default allows peer call_plugin_method; strict mode fails cleanly without throwing).
export function createLsfgTweaksService(bridge, options = {}) {
  const opts = options && typeof options === "object" ? options : {};
  const targetPlugin = typeof opts.targetPlugin === "string" && opts.targetPlugin.trim()
    ? opts.targetPlugin.trim()
    : DEFAULT_LSFG_TARGET_PLUGIN;

  async function dispatch(ops) {
    if (!bridge || bridge.live === false) {
      return patchTweaks(null, ops, {live: false});
    }
    if (bridge.strictConsent === true) {
      return Object.freeze({
        ok: false,
        tweaks: EMPTY_TWEAKS,
        fallback: true,
        error: Object.freeze({
          code: "STRICT_CONSENT_DENIED",
          message: "Cross-plugin patch_tweaks is blocked in strict consent mode",
          cause: "strict_consent",
          retryable: false,
        }),
        warnings: Object.freeze([]),
      });
    }
    const callRaw = typeof bridge.callRaw === "function" ? bridge.callRaw : null;
    const rpc = callRaw
      ? cleanOps => callRaw("call_plugin_method", {
        plugin: targetPlugin,
        method: "patch_tweaks",
        args: [cleanOps],
        legacy: false,
      }, {write: cleanOps.length > 0})
      : null;
    return patchTweaks(rpc, ops, {
      live: bridge.live !== false,
      readOnly: bridge.readOnly === true,
    });
  }

  const panel = createPanelCalibrationBridge(bridge, {
    crossPlugin: true,
    targetPlugin,
    visible: opts.visible !== false,
    getDisplayState: typeof opts.getDisplayState === "function"
      ? opts.getDisplayState
      : () => {
        try { return globalThis.window?.SystemDisplayManagerStore?.displayState; }
        catch { return undefined; }
      },
    getPanelCalibrationSnapshot: typeof opts.getPanelCalibrationSnapshot === "function"
      ? opts.getPanelCalibrationSnapshot
      : () => {
        try { return globalThis.window?.SystemDisplayManagerStore?.panelCalibration ?? undefined; }
        catch { return undefined; }
      },
  });

  return Object.freeze({
    read: () => dispatch([]),
    patch: ops => dispatch(ops),
    async getGameTurnipMode(targetAppId) {
      const res = await dispatch([]);
      if (!res.ok) {
        return Object.freeze({
          ok: false,
          appid: appId(targetAppId) ?? null,
          enabled: false,
          mode: "unknown",
          error: res.error,
        });
      }
      const mode = extractGameTurnipMode(res, targetAppId);
      return Object.freeze({ok: mode.valid, ...mode, error: null});
    },
    panel,
    getPanelCapability: () => panel.getDeviceConfig(),
    openPanelCalibrationSession: () => panel.openModalSession(),
    restorePanelCalibration: () => panel.cancelAndRestore(),
    getRefreshLinkage: params => panel.getRefreshLinkage(params),
    setPanelVisible: visible => panel.setVisible(visible),
  });
}
