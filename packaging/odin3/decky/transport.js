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
export function installTransport(global, warn, bridge = null) {
  const states = {CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3};
  let notified = false, nextId = 1, disposed = false;
  // Copy the one trusted URL at install time; the page cannot retarget it by
  // mutating the boot object later. The Rust side validates it again anyway.
  const localUrl = typeof bridge?.local?.url === "string" ? bridge.local.url : null;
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
      if (installed.get(global) !== Socket) {
        this.#status = 3;
        return;
      }
      // The host advertises at most one canonical local URL. A plugin URL is
      // only a lookup key for that declaration; it can never choose a target.
      // Match the raw spelling too: URL normalization would otherwise accept
      // case/leading-zero variants that the host declaration rejects.
      if (localUrl && bridge && (raw === localUrl || raw === localUrl.replace(/\/$/, ""))) {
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
          bridge.open(this.#id, parsed.href);
        } catch {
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
      if (installed.get(global) !== Socket || this.#disposed) return;
      this.dispatchEvent(e);
      if (installed.get(global) !== Socket || this.#disposed) return;
      this["on" + e.type]?.call(this, e);
    }
    #finish(code, clean, failed) {
      if (this.#status === 3 || this.#disposed) return;
      this.#status = 3;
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
      global.clearTimeout?.(this.#timer);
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
      if (this.#mode !== "bridge") return;
      const code = Number.isInteger(data?.code) ? data.code : 1006;
      this.#fail(code);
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
      else if (data.event === "close") {
        sockets.delete(data.id);
        socket.hostClose(data);
      }
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      for (const socket of sockets.values()) socket.dispose();
      sockets.clear();
    },
  };
}
