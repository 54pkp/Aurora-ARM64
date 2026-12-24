import {interfaceLanguage, translator} from "../ui/locale.js";

// Suppress speculative unknown-property warnings during DFL.findModule*
// module scans without silencing direct plugin accesses to missing APIs.
let silentApiProbeDepth = 0;
export function withSilentApiProbe(fn) {
  silentApiProbeDepth++;
  try { return fn(); }
  finally { silentApiProbeDepth--; }
}

// Only service methods chosen here and by the adapters reach the host.
// Authorization, ownership and user confirmation belong in the native handler.
export function createBridge({request, send, toasts, context} = {}) {
  const ctx = context && typeof context === "object" ? context : {};
  let live = true, epoch = 0, readOnly = ctx.readOnly === true;
  let language = interfaceLanguage(ctx.language), messages = ctx.messages;
  const reported = new Set();
  const writes = new Map();
  function warn(message) {
    if (!live || reported.has(message) || reported.size >= 64) return;
    reported.add(message);
    send?.({type: "warning", message});
  }

  // Keep optional chaining and feature tests meaningful. Never synthesize
  // methods for unknown names, and don't forward arbitrary paths to Rust.
  function api(name, target) {
    return new Proxy(target, {
      get(obj, key, receiver) {
        if (!silentApiProbeDepth && !(key in obj) && typeof key === "string" && key !== "then" && key !== "toJSON") {
          warn("SteamUI unavailable: " + name + "." + (/^[A-Za-z]\w{0,63}$/.test(key) ? key : "?"));
        }
        return Reflect.get(obj, key, receiver);
      },
    });
  }

  function failure(method, reason = "unavailable") {
    // Raw host errors and URLs may contain private values.
    const key = readOnly ? "This plugin is read-only" : "Steam UI operation failed";
    const title = translator(language, messages)(key);
    warn("SteamUI unavailable: " + method);
    if (live) toasts?.({title});
    const err = new Error(title);
    err.method = method;
    err.reason = readOnly ? "read_only" : reason;
    return err;
  }

  function run(method, args, write, check) {
    if (write && (!live || readOnly || typeof request !== "function")) {
      throw failure(method, !live ? "disposed" : readOnly ? "read_only" : "unavailable");
    }
    const start = epoch;
    const key = args.appid ?? method;
    let failReason = "host_rejected";
    const invoke = async () => {
      if (!live || start !== epoch || (write && readOnly)) {
        failReason = !live || start !== epoch ? "expired" : "read_only";
        throw new Error("SteamUI unavailable");
      }
      const result = await request(method, args);
      if (!live || start !== epoch) {
        failReason = "expired";
        throw new Error("SteamUI invalid reply");
      }
      if (!check(result)) {
        failReason = "invalid_reply";
        throw new Error("SteamUI invalid reply");
      }
      return result;
    };
    // Several SteamUI setters are invoked without await. Preserve order per
    // app, report failures even in that case, and still reject for awaiters.
    const previous = writes.get(key);
    const task = (previous ? previous.then(invoke) : invoke()).catch(() => {
      if (live && start === epoch) {
        if (write) throw failure(method, failReason);
        warn("SteamUI unavailable: " + method);
      }
      const err = new Error("SteamUI unavailable: " + method);
      err.method = method;
      err.reason = failReason;
      throw err;
    });
    const done = task.then(cleanup, cleanup);
    function cleanup() {
      if (writes.get(key) === done) writes.delete(key);
    }
    if (write) writes.set(key, done);
    return task;
  }

  async function callRaw(method, args, {write = false} = {}) {
    if (!live) {
      const err = new Error("Bridge session disposed");
      err.code = "BRIDGE_DISPOSED";
      throw err;
    }
    if (write && readOnly) {
      const err = new Error("Plugin is read-only");
      err.code = "BRIDGE_READ_ONLY";
      throw err;
    }
    if (typeof request !== "function") {
      const err = new Error("Host request handler unavailable");
      err.code = "BRIDGE_UNAVAILABLE";
      throw err;
    }
    const start = epoch;
    const result = await request(method, args);
    if (!live || start !== epoch) {
      const err = new Error("Bridge session invalidated during request");
      err.code = "BRIDGE_EXPIRED";
      throw err;
    }
    return result;
  }

  return {
    warn, api, failure, callRaw,
    get live() { return live; },
    get readOnly() { return readOnly; },
    get strictConsent() { return ctx.strictConsent !== false; },
    restrict() { readOnly = true; },
    localize(data) {
      if ("language" in data) {
        const nextLanguage = interfaceLanguage(data.language);
        if (language !== nextLanguage) {
          language = nextLanguage;
          messages = undefined;
        }
      }
      if ("messages" in data && !sameValue(messages, data.messages)) messages = data.messages;
    },
    read: (method, args, check) => run(method, args, false, check),
    write: (method, args, check = result => result === true) => run(method, args, true, check),
    reset() { epoch++; writes.clear(); },
    dispose() { live = false; this.reset(); },
  };
}

export function sameValue(a, b, active) {
  if (Object.is(a, b)) return true;
  if (a == null || b == null || typeof a !== "object" || typeof b !== "object") return false;
  const aIsArray = Array.isArray(a);
  if (aIsArray !== Array.isArray(b)) return false;
  if (Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
  if (active?.get(a) === b) return true;
  if (active?.has(a)) return false;
  if (!active) active = new WeakMap();
  active.set(a, b);
  try {
    if (aIsArray) {
      if (a.length !== b.length) return false;
      for (let i = 0; i < a.length; i++) {
        if (!sameValue(a[i], b[i], active)) return false;
      }
      return true;
    }
    const keysA = Object.keys(a);
    const keysB = Object.keys(b);
    if (keysA.length !== keysB.length) return false;
    for (let i = 0; i < keysA.length; i++) {
      const key = keysA[i];
      if (!Object.hasOwn(b, key) || !sameValue(a[key], b[key], active)) return false;
    }
    return true;
  } finally {
    active.delete(a);
  }
}

// Event subscriptions are local to one WebView. Defer the first notification
// so clients can synchronously unregister from within their first callback.
export function channel(bridge) {
  const listeners = new Set();
  function deliver(cb, args) {
    try { Promise.resolve(cb(...args)).catch(() => bridge.warn("SteamUI subscriber failed")); }
    catch { bridge.warn("SteamUI subscriber failed"); }
  }
  return {
    subscribe(cb, initial) {
      if (!bridge.live || typeof cb !== "function") throw new TypeError("SteamUI subscription");
      const listener = {cb, pending: !!initial};
      listeners.add(listener);
      if (initial) queueMicrotask(() => {
        if (!listeners.has(listener)) return;
        listener.pending = false;
        const args = initial();
        if (args) deliver(cb, args);
      });
      return {unregister: () => listeners.delete(listener)};
    },
    emit(...args) {
      for (const entry of [...listeners]) {
        if (!entry.pending && listeners.has(entry)) deliver(entry.cb, args);
      }
    },
    clear: () => listeners.clear(),
    get size() { return listeners.size; },
  };
}

export function appId(value) {
  if (typeof value === "string" && /^[1-9]\d{0,9}$/.test(value)) value = Number(value);
  return Number.isInteger(value) && value > 0 && value <= 0xffffffff ? value : undefined;
}

export function requireId(value) {
  const id = appId(value);
  if (!id) throw new TypeError("Invalid AppID");
  return id;
}

export function string(value, allowEmpty = false) {
  if (typeof value !== "string" || (!allowEmpty && !value.trim()) || value.includes("\0")) {
    throw new TypeError("Invalid SteamUI argument");
  }
  return value;
}

const INVISIBLE = /[\x00-\x1f\x7f\u061c\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff]/;
const FORBIDDEN_PATH_CHARS = /[\\"'`;|&$<>*?]/;
const ENCODED_TRAVERSAL = /(?:^|\/)(?:%2e\.|\.%2e|%2e%2e)(?:\/|$)|%2f|%5c|%00/i;
const FORBIDDEN_ROOTS = ["/proc", "/sys", "/dev", "/etc", "/boot", "/root", "/run/vela-npu/power"];
const FORBIDDEN_BINARIES = new Set(["/bin/su", "/usr/bin/su", "/usr/bin/sudo", "/usr/bin/pkexec", "/usr/bin/doas"]);
const ICON_EXT = /\.(png|jpe?g|webp|ico)$/i;
const FORBIDDEN_TITLE_PATTERNS = [
  "www.", "http:", "https:", "steam:", "file:", "data:", "javascript:", "mailto:",
  "%command%", " --", "bearer ", "token:", "password:", " -token ", " -password ",
  " -auth ", "accountid:", "steamid:",
];

export function shortcutName(value) {
  if (typeof value !== "string" || value.length > 256 || INVISIBLE.test(value)) {
    throw new TypeError("Invalid shortcut name");
  }
  const clean = value.trim();
  const lower = clean.toLowerCase();
  if (!clean || clean.includes("..") || /[\/\\@<>=]/.test(clean) || /^[-~]/.test(clean) ||
      FORBIDDEN_TITLE_PATTERNS.some(pattern => lower.includes(pattern)) ||
      /\d{16}/.test(clean)) {
    throw new TypeError("Invalid shortcut name");
  }
  return clean;
}

export function shortcutPath(value, {allowEmpty = false, allowTrailingSlash = false} = {}) {
  if (typeof value !== "string") throw new TypeError("Invalid shortcut path");
  if (value === "") {
    if (allowEmpty) return "";
    throw new TypeError("Invalid shortcut path");
  }
  if (value.length > 1024 || value.trim() !== value || INVISIBLE.test(value) ||
      FORBIDDEN_PATH_CHARS.test(value) || ENCODED_TRAVERSAL.test(value) || !value.startsWith("/")) {
    throw new TypeError("Invalid shortcut path");
  }
  const path = allowTrailingSlash && value.length > 1 && value.endsWith("/") ? value.slice(0, -1) : value;
  if (path === "/" || path.endsWith("/")) throw new TypeError("Invalid shortcut path");
  const segments = path.slice(1).split("/");
  if (!segments.length || segments.some(seg => !seg || seg === "." || seg === "..")) {
    throw new TypeError("Invalid shortcut path");
  }
  if (FORBIDDEN_ROOTS.some(root => path === root || path.startsWith(root + "/"))) {
    throw new TypeError("Invalid shortcut path");
  }
  return path;
}

export function shortcutExe(value) {
  const path = shortcutPath(value, {allowEmpty: false, allowTrailingSlash: false});
  if (FORBIDDEN_BINARIES.has(path)) throw new TypeError("Invalid shortcut executable");
  return path;
}

export function shortcutIcon(value) {
  const path = shortcutPath(value, {allowEmpty: true, allowTrailingSlash: false});
  if (path === "") return "";
  const file = path.slice(path.lastIndexOf("/") + 1);
  const dot = file.lastIndexOf(".");
  if (dot <= 0 || !ICON_EXT.test(file)) throw new TypeError("Invalid shortcut icon");
  return path;
}

function hasTraversalSegment(value) {
  return ENCODED_TRAVERSAL.test(value) || value.split(/[\/\\]/).some(seg => seg === "..");
}

function isSteamRecursionWrapper(token) {
  const normalized = token.replace(/\\/g, "/").toLowerCase();
  return /(?:^|\/)(?:steam|steam\.sh|aurora)$/.test(normalized);
}

function validLaunchToken(token, allowCommand) {
  const lower = token.toLowerCase();
  const normalized = lower.replace(/\\/g, "/");
  if (normalized.includes("/run/vela-npu/power")) return false;
  if (lower === "%command%") return allowCommand;
  // Never admit embedded %command% tricks (e.g. /home/deck/%command% or FOO=%command%).
  if (lower.includes("%command%")) return false;
  if (hasTraversalSegment(token)) return false;
  const eq = token.indexOf("=");
  if (eq !== -1 && hasTraversalSegment(token.slice(eq + 1))) return false;
  return true;
}

export function shortcutArgs(value, {allowCommand = false} = {}) {
  if (typeof value !== "string" || value.length > 1024 || INVISIBLE.test(value)) {
    throw new TypeError("Invalid shortcut launch options");
  }
  if (value === "") return "";
  if (value.includes("`") || value.includes("$(") || value.includes("${")) {
    throw new TypeError("Invalid shortcut launch options");
  }
  let quote = null, token = "", hasToken = false, commandCount = 0;
  const tokens = [];
  for (const ch of value + " ") {
    if (quote !== null) {
      if (ch === quote) {
        quote = null;
        hasToken = true;
      } else {
        token += ch;
        hasToken = true;
      }
    } else if (ch === "\"" || ch === "'") {
      quote = ch;
      hasToken = true;
    } else if (";|&<>".includes(ch)) {
      throw new TypeError("Invalid shortcut launch options");
    } else if (/\s/.test(ch)) {
      if (hasToken) {
        if (!validLaunchToken(token, allowCommand)) throw new TypeError("Invalid shortcut launch options");
        if (token.toLowerCase() === "%command%") {
          commandCount++;
          if (commandCount > 1) throw new TypeError("Invalid shortcut launch options");
        }
        tokens.push(token);
        token = "";
        hasToken = false;
      }
    } else {
      token += ch;
      hasToken = true;
    }
  }
  if (quote !== null) throw new TypeError("Invalid shortcut launch options");
  if (commandCount === 1) {
    const cmdIdx = tokens.findIndex(tok => tok.toLowerCase() === "%command%");
    if (tokens.slice(0, cmdIdx).some(isSteamRecursionWrapper)) {
      throw new TypeError("Invalid shortcut launch options");
    }
  }
  return value.trim();
}
