// A browser normally reports a failed connection asynchronously. A secure
// WebKit page instead throws on ws: at construction time. Preserve the normal
// connection-failed lifecycle so local-only modules can still show their UI.
// Do not call the system WebSocket or relay untrusted destinations to Rust.
//
// K09: a declared local service (Wine Cellar 0.1.7) may receive a host-owned
// read-only bridge for exactly one canonical loopback URL. The page only holds
// an opaque handle; the host validates the URL, identity, authorization,
// backend ownership and every frame. Any other URL keeps the isolated failure
// behaviour and never reaches the host.
const installed = new WeakMap();
function isAllowedLoopbackWsUrl(raw, parsed) {
  if (typeof raw !== "string" || raw !== raw.trim()) return false;
  if (parsed.protocol !== "ws:" || parsed.hash || parsed.username || parsed.password) return false;
  const match = /^ws:\/\/(127\.0\.0\.1|localhost):([1-9]\d{3,4})(\/|\?|$)/.exec(raw);
  if (!match) return false;
  const port = Number(match[2]);
  return Number.isInteger(port) && port >= 1024 && port <= 65535 && port !== BLOCKED_LOOPBACK_PORT;
}
export function installTransport(global, warn, bridge = null) {
  const states = {CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3};
  let notified = false, nextId = 1, disposed = false;
  // Copy the trusted bridge config at install time; the page cannot retarget it
  // by mutating the boot object later. The Rust side validates it again anyway.
  const localUrl = typeof bridge?.local?.url === "string" ? bridge.local.url : null;
  const allowLoopbackProxy = bridge?.local?.allowLoopbackProxy === true;
  const sockets = new Map();
  const Close = global.CloseEvent ?? (global.CloseEvent = class extends Event {
    constructor(kind, opts = {}) { super(kind); Object.assign(this, opts); }
  });
  const Message = global.MessageEvent ?? class extends Event {
    constructor(kind, opts = {}) { super(kind); Object.assign(this, opts); }
  };
  function event(kind, init) {
    if (kind === "close") return new Close("close", init);
    if (kind === "message") return new Message("message", init);
    return new Event(kind);
  }
  class Socket extends EventTarget {
    #status = 0;
    #address;
    #timer;
    #mode = "isolated";
    #id = 0;
    #disposed = false;
    constructor(url) {
      super();
      const raw = typeof url === "string" ? url : String(url);
      const parsed = new URL(raw);
      if (!["ws:", "wss:"].includes(parsed.protocol) || parsed.hash || parsed.username || parsed.password)
        throw new DOMException("Invalid socket address", "SyntaxError");
      this.#address = parsed.href;
      if (disposed || installed.get(global) !== Socket) {
        this.#status = 3;
        return;
      }
      // The host advertises at most one canonical local URL. A plugin URL is
      // only a lookup key for that declaration; it can never choose a target.
      // Match the raw spelling too: URL normalization would otherwise accept
      // case/leading-zero variants that the host declaration rejects.
      const wineAlias = localUrl === "ws://localhost:8887/" &&
        (raw === "ws://127.0.0.1:8887" || raw === "ws://127.0.0.1:8887/");
      const exactLocalMatch = Boolean(localUrl &&
        (wineAlias || raw === localUrl || raw === localUrl.replace(/\/$/, "")));
      const loopbackProxyMatch = Boolean(allowLoopbackProxy && isAllowedLoopbackWsUrl(raw, parsed));
      if (bridge && (exactLocalMatch || loopbackProxyMatch)) {
        this.#mode = "bridge";
        this.#id = nextId++;
        // Private methods can only be reached from inside the class body, so
        // the controller keeps closures rather than the socket instance.
        sockets.set(this.#id, {
          open: () => this.#open(),
          message: data => this.#message(data),
          hostClose: data => this.#closeFromHost(data),
          dispose: () => this.#dispose(),
        });
        try {
          bridge.open(this.#id, exactLocalMatch ? localUrl : parsed.href);
        } catch {
          // A failed dispatch has no host close echo. Retire its handle
          // immediately, while keeping the browser-style asynchronous error.
          sockets.delete(this.#id);
          if (this.#status < 2 && !this.#disposed)
            this.#timer = global.setTimeout(() => this.#fail(1006), 0);
        }
        return;
      }
      if (!notified) {
        notified = true;
        warn();
      }
      // One completion per failed connection. Plugin-initiated retry loops
      // cannot produce a busy-loop, even when a plugin retries immediately.
      this.#timer = global.setTimeout(() => this.#end(true), 600);
    }
    get readyState() { return this.#status; }
    get url() { return this.#address; }
    binaryType = "blob";
    get protocol() { return ""; }
    get extensions() { return ""; }
    get bufferedAmount() { return 0; }
    #emit(e) {
      if (disposed || installed.get(global) !== Socket || this.#disposed) return;
      this.dispatchEvent(e);
      if (disposed || installed.get(global) !== Socket || this.#disposed) return;
      this["on" + e.type]?.call(this, e);
    }
    #finish(code, clean, failed) {
      if (this.#status === 3 || this.#disposed) return;
      this.#status = 3;
      // Retire before callbacks: local close and failed open need no host
      // echo, and a reentrant receive must never see a terminal socket.
      if (this.#mode === "bridge") sockets.delete(this.#id);
      global.clearTimeout?.(this.#timer);
      try {
        if (failed) this.#emit(new Event("error"));
      } finally {
        this.#emit(event("close", {code, wasClean: clean}));
      }
    }
    #end(failed) {
      if (this.#status === 3 || (failed && this.#status !== 0)) return;
      this.#finish(1006, false, failed);
    }
    #fail(code = 1006) {
      if (this.#status === 2 || this.#status === 3 || this.#disposed) return;
      this.#finish(code, false, true);
    }
    #open() {
      if (this.#mode !== "bridge" || this.#status !== 0 || this.#disposed) return;
      this.#status = 1;
      this.#emit(new Event("open"));
    }
    #message(data) {
      if (this.#mode !== "bridge" || this.#status !== 1 || this.#disposed) return;
      this.#emit(event("message", {data}));
    }
    #closeFromHost(data) {
      // Local close wins, even if a host echo arrives before its queued
      // finish. Keep that socket registered until finish or view disposal.
      if (this.#mode !== "bridge" || this.#status >= 2 || this.#disposed) return;
      const code = Number.isInteger(data?.code) ? data.code : 1006;
      if (data?.clean === true) this.#finish(code, true, false);
      else this.#fail(code);
    }
    #dispose() {
      if (this.#disposed) return;
      this.#disposed = true;
      global.clearTimeout?.(this.#timer);
      if (this.#status !== 3) this.#status = 3;
    }
    send(data) {
      if (this.#status === 0) throw new DOMException("Not connected", "InvalidStateError");
      if (this.#mode === "bridge") {
        if (this.#status !== 1 || this.#disposed) throw new DOMException("Not connected", "InvalidStateError");
        if (typeof data !== "string") throw new TypeError("Only text messages are supported");
        bridge.send(this.#id, data);
      }
    }
    close() {
      if (this.#status >= 2) return;
      this.#status = 2;
      global.clearTimeout?.(this.#timer);
      if (this.#mode === "bridge") {
        try { bridge.close(this.#id); } catch {}
        if (!this.#disposed) this.#timer = global.setTimeout(() => this.#finish(1000, true, false), 0);
        return;
      }
      global.setTimeout(() => this.#end(false), 0);
    }
  }
  Object.assign(Socket, states);
  Object.assign(Socket.prototype, states);
  global.WebSocket = Socket;
  installed.set(global, Socket);
  return {
    receive(data) {
      if (disposed || !data || typeof data !== "object") return;
      const socket = sockets.get(data.id);
      if (!socket) return;
      if (data.event === "open") socket.open();
      else if (data.event === "message") socket.message(typeof data.data === "string" ? data.data : "");
      else if (data.event === "close") socket.hostClose(data);
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      for (const socket of sockets.values()) socket.dispose();
      sockets.clear();
    },
  };
}

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "[::1]"]);
const ALLOWED_HTTP_METHODS = new Set(["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"]);
const BLOCKED_LOOPBACK_PORT = 1337;
const MAX_ACTIVE_STREAMS = 8;

function parseLoopbackUrl(raw) {
  if (typeof raw !== "string" || !raw || raw.trim() !== raw) return null;
  let parsed;
  try {
    parsed = new URL(raw);
  } catch {
    return null;
  }
  if (parsed.protocol !== "http:" || parsed.username || parsed.password) return null;
  if (!LOOPBACK_HOSTS.has(parsed.hostname)) return null;
  if (!/^\d+$/.test(parsed.port)) return null;
  const port = Number(parsed.port);
  if (!Number.isInteger(port) || port < 1024 || port > 65535 || port === BLOCKED_LOOPBACK_PORT) {
    return null;
  }
  return parsed.href;
}

function makeAbortError(reason) {
  if (reason !== undefined) {
    if (reason instanceof Error || (typeof DOMException === "function" && reason instanceof DOMException)) {
      return reason;
    }
  }
  if (typeof DOMException === "function") {
    return new DOMException("The operation was aborted.", "AbortError");
  }
  const err = new Error("The operation was aborted.");
  err.name = "AbortError";
  return err;
}

function normalizeRequestHeaders(raw) {
  if (!raw || typeof raw !== "object") return undefined;
  let pairs;
  if (Array.isArray(raw)) {
    pairs = raw.filter(p => Array.isArray(p) && p.length >= 2);
  } else if (typeof raw.entries === "function") {
    pairs = [...raw.entries()];
  } else {
    pairs = Object.entries(raw);
  }
  const out = {};
  let count = 0;
  for (const [k, v] of pairs) {
    if (typeof k !== "string" || typeof v !== "string") continue;
    const key = k.trim();
    if (!key || /[\r\n]/.test(key) || /[\r\n]/.test(v)) continue;
    out[key] = v;
    count++;
  }
  return count > 0 ? out : undefined;
}

function makeResponseHeaders(raw) {
  let pairs = [];
  if (Array.isArray(raw)) {
    pairs = raw.filter(p => Array.isArray(p) && p.length >= 2 && typeof p[0] === "string" && typeof p[1] === "string");
  } else if (raw && typeof raw.entries === "function") {
    pairs = [...raw.entries()].filter(([k, v]) => typeof k === "string" && typeof v === "string");
  } else if (raw && typeof raw === "object") {
    pairs = Object.entries(raw).filter(([k, v]) => typeof k === "string" && typeof v === "string");
  }
  if (typeof Headers === "function") {
    try { return new Headers(pairs); } catch {}
  }
  const map = new Map();
  for (const [k, v] of pairs) {
    const key = k.toLowerCase();
    map.set(key, map.has(key) ? map.get(key) + ", " + v : v);
  }
  return {
    get: k => map.get(String(k).toLowerCase()) ?? null,
    has: k => map.has(String(k).toLowerCase()),
    entries: () => map.entries(),
    keys: () => map.keys(),
    values: () => map.values(),
    forEach(cb, thisArg) { for (const [k, v] of map) cb.call(thisArg, v, k, this); },
    [Symbol.iterator]: () => map.entries(),
  };
}

function createStaticStream(text) {
  const bytes = text ? new TextEncoder().encode(text) : null;
  return new ReadableStream({
    start(controller) {
      if (bytes && bytes.byteLength > 0) controller.enqueue(bytes);
      controller.close();
    },
  });
}

function concatChunks(chunks) {
  let total = 0;
  for (const chunk of chunks) total += chunk.byteLength;
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return merged;
}

function buildResponse({ status, statusText, headers, url, bodyStream, staticBody }) {
  const code = Number.isInteger(status) ? status : Number(status) || 0;
  const textStatus = typeof statusText === "string" ? statusText : "";
  const hdrs = makeResponseHeaders(headers);
  let stream = bodyStream;
  let used = false;

  async function readAllBytes() {
    if (used || stream.locked) {
      throw new TypeError("Body has already been consumed");
    }
    used = true;
    const reader = stream.getReader();
    const chunks = [];
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        if (value instanceof Uint8Array) {
          chunks.push(value);
        } else if (value !== undefined) {
          chunks.push(new Uint8Array(value));
        }
      }
    } finally {
      reader.releaseLock();
    }
    return concatChunks(chunks);
  }

  async function text() {
    const bytes = await readAllBytes();
    return new TextDecoder().decode(bytes);
  }

  async function json() {
    const raw = await text();
    return JSON.parse(raw);
  }

  async function arrayBuffer() {
    const bytes = await readAllBytes();
    return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
  }

  function clone() {
    if (used || stream.locked) {
      throw new TypeError("Body has already been consumed");
    }
    if (typeof staticBody === "string") {
      return buildResponse({
        status: code,
        statusText: textStatus,
        headers,
        url,
        bodyStream: createStaticStream(staticBody),
        staticBody,
      });
    }
    const [a, b] = stream.tee();
    stream = a;
    return buildResponse({
      status: code,
      statusText: textStatus,
      headers,
      url,
      bodyStream: b,
    });
  }

  return {
    ok: code >= 200 && code < 300,
    status: code,
    statusText: textStatus,
    headers: hdrs,
    url,
    redirected: false,
    type: "basic",
    get body() { return stream; },
    get bodyUsed() { return used || stream.locked; },
    text,
    json,
    arrayBuffer,
    clone,
  };
}

export function installLoopbackFetch(global, { request, warn } = {}) {
  const hadOwnFetch = Object.hasOwn(global, "fetch");
  const originalFetch = global.fetch;
  let disposed = false;
  let warned = false;
  let nextStreamId = 1;
  const activeStreams = new Map();

  function warnOnce() {
    if (warned) return;
    warned = true;
    if (typeof warn === "function") {
      try { warn(); } catch {}
    }
  }

  function rejectUnavailable() {
    warnOnce();
    return Promise.reject(new TypeError("Loopback fetch unavailable"));
  }

  function callRequest(method, args) {
    try {
      return Promise.resolve(request(method, args, "service"));
    } catch (err) {
      return Promise.reject(err);
    }
  }

  function loopbackFetch(input, init) {
    if (disposed || typeof request !== "function") {
      return rejectUnavailable();
    }

    let rawUrl = null;
    let reqObj = null;
    if (typeof input === "string") {
      rawUrl = input;
    } else if (input instanceof URL) {
      rawUrl = input.href;
    } else if (input && typeof input === "object" && typeof input.url === "string") {
      rawUrl = input.url;
      reqObj = input;
    }

    const url = parseLoopbackUrl(rawUrl);
    if (!url) {
      return rejectUnavailable();
    }

    const rawMethod = init?.method ?? reqObj?.method ?? "GET";
    if (typeof rawMethod !== "string") {
      return Promise.reject(new TypeError("Unsupported HTTP method"));
    }
    const method = rawMethod.trim().toUpperCase();
    if (!ALLOWED_HTTP_METHODS.has(method)) {
      return Promise.reject(new TypeError("Unsupported HTTP method"));
    }

    const headers = normalizeRequestHeaders(init?.headers ?? reqObj?.headers);

    const hasInitBody = init != null && typeof init === "object" && Object.hasOwn(init, "body");
    const rawBody = hasInitBody ? init.body : reqObj?.body;
    let body;
    let bodyPromise = null;
    if (rawBody !== undefined && rawBody !== null) {
      if (method === "GET" || method === "HEAD") {
        return Promise.reject(new TypeError("Request with GET/HEAD method cannot have body"));
      }
      if (typeof rawBody === "string") {
        body = rawBody;
      } else if (typeof URLSearchParams === "function" && rawBody instanceof URLSearchParams) {
        body = rawBody.toString();
      } else if (rawBody instanceof ArrayBuffer) {
        body = new TextDecoder().decode(new Uint8Array(rawBody));
      } else if (ArrayBuffer.isView(rawBody)) {
        body = new TextDecoder().decode(rawBody);
      } else if (!hasInitBody && reqObj && typeof reqObj.text === "function") {
        bodyPromise = Promise.resolve().then(() => reqObj.text());
      } else {
        return Promise.reject(new TypeError("Unsupported request body type"));
      }
    }

    const signal = init?.signal ?? reqObj?.signal ?? null;
    if (signal?.aborted) {
      return Promise.reject(makeAbortError(signal.reason));
    }

    if (bodyPromise) {
      return bodyPromise.then(resolvedBody => executeFetch(url, method, headers, resolvedBody, signal, init));
    }
    return executeFetch(url, method, headers, body, signal, init);
  }

  function executeFetch(url, method, headers, body, signal, init) {
    if (disposed) {
      return rejectUnavailable();
    }
    if (signal?.aborted) {
      return Promise.reject(makeAbortError(signal.reason));
    }

    const useStream = typeof init?.stream === "boolean"
      ? init.stream
      : (method === "GET" || method === "POST");

    if (!useStream) {
      const payload = { url, method };
      if (headers) payload.headers = headers;
      if (body !== undefined) payload.body = body;
      return new Promise((resolve, reject) => {
        let settled = false;
        const onAbort = () => {
          if (settled) return;
          settled = true;
          reject(makeAbortError(signal.reason));
        };
        if (signal && typeof signal.addEventListener === "function") {
          signal.addEventListener("abort", onAbort, { once: true });
        }
        callRequest("loopback_fetch", payload).then(
          res => {
            if (signal && typeof signal.removeEventListener === "function") {
              signal.removeEventListener("abort", onAbort);
            }
            if (settled) return;
            settled = true;
            if (disposed) {
              reject(new TypeError("Loopback fetch unavailable"));
              return;
            }
            const bodyText = typeof res?.body === "string" ? res.body : "";
            resolve(buildResponse({
              status: res?.status,
              statusText: res?.statusText,
              headers: res?.headers,
              url,
              bodyStream: createStaticStream(bodyText),
              staticBody: bodyText,
            }));
          },
          err => {
            if (signal && typeof signal.removeEventListener === "function") {
              signal.removeEventListener("abort", onAbort);
            }
            if (settled) return;
            settled = true;
            reject(err);
          },
        );
      });
    }

    if (activeStreams.size >= MAX_ACTIVE_STREAMS) {
      return Promise.reject(new TypeError("Too many active loopback streams"));
    }

    const streamId = nextStreamId++;
    const encoder = new TextEncoder();
    let controller = null;
    let streamClosed = false;
    let streamSettled = false;
    let closeSent = false;
    let openSettled = false;
    let rejectOpen = null;

    function detachAbort() {
      if (signal && typeof signal.removeEventListener === "function") {
        signal.removeEventListener("abort", onAbort);
      }
    }

    function sendRemoteClose() {
      activeStreams.delete(streamId);
      detachAbort();
      if (closeSent || streamClosed) return;
      closeSent = true;
      streamClosed = true;
      callRequest("loopback_stream_close", { streamId }).catch(() => {});
    }

    function finishStream(error) {
      activeStreams.delete(streamId);
      detachAbort();
      streamClosed = true;
      if (streamSettled) return;
      streamSettled = true;
      if (!controller) return;
      try {
        if (error) controller.error(error);
        else controller.close();
      } catch {}
    }

    function onAbort() {
      const err = makeAbortError(signal.reason);
      sendRemoteClose();
      finishStream(err);
      if (!openSettled && rejectOpen) {
        openSettled = true;
        rejectOpen(err);
      }
    }

    const bodyStream = new ReadableStream({
      start(c) {
        controller = c;
      },
      cancel() {
        streamSettled = true;
        sendRemoteClose();
      },
    });

    const entry = {
      enqueue(text) {
        if (streamSettled || !controller || typeof text !== "string" || !text.length) return;
        try {
          controller.enqueue(encoder.encode(text));
        } catch {}
      },
      finish(error) {
        finishStream(error);
      },
      dispose() {
        sendRemoteClose();
        finishStream(null);
        if (!openSettled && rejectOpen) {
          openSettled = true;
          rejectOpen(new TypeError("Loopback fetch unavailable"));
        }
      },
    };

    activeStreams.set(streamId, entry);
    if (signal && typeof signal.addEventListener === "function") {
      signal.addEventListener("abort", onAbort, { once: true });
    }

    const payload = { streamId, url, method };
    if (headers) payload.headers = headers;
    if (body !== undefined) payload.body = body;

    return new Promise((resolve, reject) => {
      rejectOpen = reject;
      callRequest("loopback_stream_open", payload).then(
        res => {
          if (openSettled) {
            sendRemoteClose();
            return;
          }
          if (disposed) {
            openSettled = true;
            sendRemoteClose();
            finishStream(null);
            reject(new TypeError("Loopback fetch unavailable"));
            return;
          }
          if (signal?.aborted) {
            openSettled = true;
            const err = makeAbortError(signal.reason);
            sendRemoteClose();
            finishStream(err);
            reject(err);
            return;
          }
          openSettled = true;
          if (typeof res?.body === "string" && res.body.length > 0) {
            entry.enqueue(res.body);
          }
          resolve(buildResponse({
            status: res?.status,
            statusText: res?.statusText,
            headers: res?.headers,
            url,
            bodyStream,
          }));
        },
        err => {
          activeStreams.delete(streamId);
          detachAbort();
          streamClosed = true;
          if (openSettled) return;
          openSettled = true;
          finishStream(err);
          reject(err);
        },
      );
    });
  }

  global.fetch = loopbackFetch;

  return {
    handleBridge(data) {
      if (disposed || !data || typeof data !== "object") return;
      if (data.kind !== "http_chunk" && data.kind !== "http_close") return;
      const entry = activeStreams.get(data.id);
      if (!entry) return;
      if (data.kind === "http_chunk") {
        if (typeof data.data === "string" && data.data.length > 0) {
          entry.enqueue(data.data);
        }
      } else if (data.kind === "http_close") {
        const errMsg = typeof data.error === "string" && data.error ? data.error : null;
        entry.finish(errMsg ? new Error(errMsg) : null);
      }
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      if (global.fetch === loopbackFetch) {
        if (hadOwnFetch) global.fetch = originalFetch;
        else delete global.fetch;
      }
      for (const entry of [...activeStreams.values()]) {
        entry.dispose();
      }
      activeStreams.clear();
    },
  };
}
