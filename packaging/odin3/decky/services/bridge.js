import {interfaceLanguage, translator} from "../ui/locale.js";

// Only service methods chosen here and by the adapters reach the host.
// Authorization, ownership and user confirmation belong in the native handler.
export function createBridge({request, send, toasts, context}) {
  let live = true, epoch = 0, readOnly = context.readOnly === true;
  let language = interfaceLanguage(context.language), messages = context.messages;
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
        if (!(key in obj) && typeof key === "string" && key !== "then" && key !== "toJSON") {
          warn("SteamUI unavailable: " + name + "." + (/^[A-Za-z]\w{0,63}$/.test(key) ? key : "?"));
        }
        return Reflect.get(obj, key, receiver);
      },
    });
  }

  function failure(method) {
    // Raw host errors and URLs may contain private values.
    const key = readOnly ? "This plugin is read-only" : "Steam UI operation failed";
    const title = translator(language, messages)(key);
    warn("SteamUI unavailable: " + method);
    if (live) toasts?.({title});
    return new Error(title);
  }

  function run(method, args, write, check) {
    if (write && (!live || readOnly || typeof request !== "function")) throw failure(method);
    const start = epoch;
    const key = args.appid ?? method;
    const invoke = async () => {
      if (!live || start !== epoch || (write && readOnly)) throw new Error("SteamUI unavailable");
      const result = await request(method, args);
      if (!live || start !== epoch || !check(result)) throw new Error("SteamUI invalid reply");
      return result;
    };
    // Several SteamUI setters are invoked without await. Preserve order per
    // app, report failures even in that case, and still reject for awaiters.
    const previous = writes.get(key);
    const task = (previous ? previous.then(invoke) : invoke()).catch(() => {
      if (live && start === epoch) {
        if (write) throw failure(method);
        warn("SteamUI unavailable: " + method);
      }
      throw new Error("SteamUI unavailable: " + method);
    });
    const done = task.then(cleanup, cleanup);
    function cleanup() {
      if (writes.get(key) === done) writes.delete(key);
    }
    if (write) writes.set(key, done);
    return task;
  }

  return {
    warn, api, failure,
    get live() { return live; },
    get readOnly() { return readOnly; },
    restrict() { readOnly = true; },
    localize(data) {
      if ("language" in data && language !== interfaceLanguage(data.language)) {
        language = interfaceLanguage(data.language);
        messages = undefined;
      }
      if ("messages" in data) messages = data.messages;
    },
    read: (method, args, check) => run(method, args, false, check),
    write: (method, args, check = result => result === true) => run(method, args, true, check),
    reset() { epoch++; writes.clear(); },
    dispose() { live = false; this.reset(); },
  };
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
