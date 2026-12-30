import {test} from "node:test";
import assert from "node:assert/strict";
import {installTransport, installLoopbackFetch} from "./transport.js";

// Fake clock plus fake bridge callbacks. No WebSocket/network exists here: the
// host-side URL, authorization, backend ownership, protocol and limits are
// tested in Rust; these tests cover the page-facing socket contract and the
// "only the declared URL may reach the host" rule.
function fixture(local = {url: "ws://localhost:8887/", readOnly: true}, trackSockets = false) {
  let now = 0, serial = 0;
  const tasks = new Map();
  const scope = {
    WebSocket: class { constructor() { throw Error("no network"); } },
    setTimeout(fn, delay = 0) {
      const id = ++serial;
      tasks.set(id, {at: now + delay, fn});
      return id;
    },
    clearTimeout(id) { tasks.delete(id); },
  };
  const calls = {open: [], send: [], close: [], warn: 0};
  const bridge = local && {
    local,
    open: (id, url) => calls.open.push([id, url]),
    send: (id, data) => calls.send.push([id, data]),
    close: id => calls.close.push(id),
  };
  let sockets, controller;
  if (trackSockets) {
    // Observe the actual private registry without exposing any test API in
    // production. Scope the constructor substitution to this synchronous
    // install only; no asynchronous work runs with the global patched.
    const Original = globalThis.Map, maps = [];
    try {
      globalThis.Map = class extends Original {
        constructor(...args) { super(...args); maps.push(this); }
      };
      controller = installTransport(scope, () => { calls.warn++; }, bridge);
    } finally {
      globalThis.Map = Original;
    }
    assert.equal(maps.length, 1, "expected actual socket registry only");
    [sockets] = maps;
  } else {
    controller = installTransport(scope, () => { calls.warn++; }, bridge);
  }
  function takeDue() {
    const first = [...tasks].filter(([, task]) => task.at <= now)
      .sort(([a, x], [b, y]) => x.at - y.at || a - b)[0];
    if (!first) return undefined;
    tasks.delete(first[0]);
    return first[1].fn;
  }
  function drain() {
    for (let count = 0; ; count++) {
      const fn = takeDue();
      if (!fn) return;
      assert.ok(count < 32, "timer loop");
      fn();
    }
  }
  return {scope, bridge, calls, controller, sockets, drain, advance(ms) { now += ms; }};
}

function observe(socket) {
  const events = [];
  socket.onopen = () => events.push("open");
  socket.onmessage = e => events.push(["message", e.data]);
  socket.onerror = () => events.push("error");
  socket.onclose = e => events.push(["close", e.code, socket.readyState]);
  return events;
}

test("the declared loopback URL uses the host bridge lifecycle", () => {
  const {scope, calls, controller} = fixture();
  const socket = new scope.WebSocket("ws://localhost:8887");
  assert.equal(calls.open.length, 1);
  assert.equal(calls.open[0][1], "ws://localhost:8887/");
  const id = calls.open[0][0];
  assert.equal(socket.url, "ws://localhost:8887/");
  assert.equal(socket.readyState, socket.CONNECTING);
  assert.equal(socket.protocol, "");
  assert.equal(calls.warn, 0, "a declared bridge must not use the isolated warning");
  assert.throws(() => socket.send("x"), {name: "InvalidStateError"});

  const events = observe(socket);
  controller.receive({id, event: "open"});
  assert.equal(socket.readyState, socket.OPEN);
  assert.deepEqual(events, ["open"]);

  socket.send('{"type":"RequestState","available_compat_tools":[]}');
  assert.deepEqual(calls.send, [[id, '{"type":"RequestState","available_compat_tools":[]}']]);
  assert.throws(() => socket.send({not: "text"}), TypeError);

  controller.receive({id, event: "message", data: '{"type":"UpdateState","app_state":{}}'});
  controller.receive({id, event: "message", data: "second"});
  assert.deepEqual(events, ["open", ["message", '{"type":"UpdateState","app_state":{}}'], ["message", "second"]]);

  // Late/duplicate/unknown frames are ignored, including after a host close.
  controller.receive({id: 9999, event: "open"});
  controller.receive({id, event: "close", code: 1006, clean: false});
  assert.equal(socket.readyState, socket.CLOSED);
  assert.deepEqual(events, ["open", ["message", '{"type":"UpdateState","app_state":{}}'], ["message", "second"], "error", ["close", 1006, socket.CLOSED]]);
  const count = events.length;
  controller.receive({id, event: "message", data: "late"});
  controller.receive({id, event: "close", code: 1006, clean: false});
  controller.receive({id, event: "open"});
  assert.equal(events.length, count);
  assert.throws(() => socket.send("after close"), {name: "InvalidStateError"});
});

test("literal Wine Cellar aliases choose the unchanged declared endpoint only", () => {
  for (const alias of ["ws://127.0.0.1:8887", "ws://127.0.0.1:8887/"]) {
    const {scope, calls} = fixture();
    new scope.WebSocket(alias);
    assert.deepEqual(calls.open, [[1, "ws://localhost:8887/"]]);
    const other = fixture({url: "ws://localhost:9999/", readOnly: true});
    new other.scope.WebSocket(alias);
    assert.deepEqual(other.calls.open, []);
  }
});

test("only the exact declared URL reaches the host; everything else stays isolated", () => {
  const {scope, calls, controller, drain, advance} = fixture();
  for (const url of [
    "ws://localhost:8888/",
    "ws://127.0.0.1:8887/path", "ws://127.0.0.1:08887/", "ws://127.1:8887/",
    "ws://127.0.0.1:8887/?", "ws://127.0.0.1:8887/#", "wss://127.0.0.1:8887/",
    "ws://localhost:8887/path",
    "ws://localhost:8887/?x=1",
    "ws://localhost:8887/#frag",
    "wss://localhost:8887/",
    "ws://user@localhost:8887/",
    "ws://LOCALHOST:8887/",
    "ws://localhost:08887/",
    "ws://localhost:8887/ ",
    " ws://localhost:8887/",
  ]) {
    let socket;
    try {
      socket = new scope.WebSocket(url);
    } catch {
      continue; // e.g. wss with credentials is parsed by URL then kept isolated below
    }
    const events = observe(socket);
    assert.equal(socket.readyState, socket.CONNECTING, url);
    advance(600);
    drain();
    assert.deepEqual(events, ["error", ["close", 1006, socket.CLOSED]], url);
    controller.receive({id: 1, event: "open"});
  }
  assert.deepEqual(calls.open, []);
  assert.ok(calls.warn >= 1);
  assert.throws(() => new scope.WebSocket("file:///x"), {name: "SyntaxError"});
});

test("without a declaration the old isolated failure is unchanged", () => {
  const {scope, calls, drain, advance} = fixture(null);
  const socket = new scope.WebSocket("ws://localhost:8887/");
  const events = observe(socket);
  assert.equal(socket.readyState, socket.CONNECTING);
  advance(600);
  drain();
  assert.deepEqual(events, ["error", ["close", 1006, socket.CLOSED]]);
  assert.deepEqual(calls.open, []);
  assert.equal(calls.warn, 1);
});

test("two sockets get distinct handles, local close wins and late frames are dropped", () => {
  const {scope, calls, controller, drain} = fixture();
  const first = new scope.WebSocket("ws://localhost:8887/");
  const second = new scope.WebSocket("ws://localhost:8887");
  assert.equal(calls.open.length, 2);
  const [id1] = calls.open[0], [id2] = calls.open[1];
  assert.notEqual(id1, id2);
  const a = observe(first), b = observe(second);
  controller.receive({id: id1, event: "open"});
  controller.receive({id: id2, event: "open"});
  assert.deepEqual(a, ["open"]);
  assert.deepEqual(b, ["open"]);

  first.close();
  assert.equal(first.readyState, first.CLOSING);
  first.close();
  controller.receive({id: id1, event: "message", data: "late"});
  controller.receive({id: id1, event: "close", code: 1006, clean: false});
  drain();
  assert.deepEqual(calls.close, [id1]);
  assert.deepEqual(a, ["open", ["close", 1000, first.CLOSED]], "explicit close has no error event");
  assert.deepEqual(b, ["open"], "the other socket is untouched");

  // A host-side failure on the second socket reports error then close.
  controller.receive({id: id2, event: "close", code: 1006, clean: false});
  assert.deepEqual(b, ["open", "error", ["close", 1006, second.CLOSED]]);
  assert.deepEqual(calls.close, [id1]);
});

test("terminal local close and throwing open release actual socket registry without host echo", () => {
  const {scope, bridge, calls, controller, sockets, drain} = fixture(undefined, true);
  const keep = new scope.WebSocket("ws://localhost:8887/");
  const [keepId] = calls.open[0];
  controller.receive({id: keepId, event: "open"});
  for (let i = 0; i < 12; i++) {
    const socket = new scope.WebSocket("ws://localhost:8887/");
    const [id] = calls.open.at(-1);
    const events = observe(socket);
    controller.receive({id, event: "open"});
    assert.equal(sockets.size, 2);
    socket.close();
    drain();
    assert.deepEqual(events, ["open", ["close", 1000, socket.CLOSED]]);
    assert.equal(sockets.size, 1, "no host close echo is required to release a terminal closure");
    assert.ok(sockets.has(keepId));
    controller.receive({id, event: "open"});
    controller.receive({id, event: "message", data: "late"});
    assert.equal(events.length, 2);
  }
  bridge.open = id => { calls.open.push([id]); throw Error("mock channel failed"); };
  for (let i = 0; i < 12; i++) {
    const socket = new scope.WebSocket("ws://localhost:8887/");
    const [id] = calls.open.at(-1);
    const events = observe(socket);
    assert.equal(sockets.size, 1, "throw must release the registry immediately, before asynchronous failure");
    controller.receive({id, event: "open"});
    controller.receive({id, event: "message", data: "late"});
    assert.deepEqual(events, []);
    drain();
    assert.deepEqual(events, ["error", ["close", 1006, socket.CLOSED]]);
    assert.equal(sockets.size, 1);
  }
  keep.close();
  drain();
  assert.equal(sockets.size, 0);
});

test("host clean close has no error and reports exact wasClean; nonboolean clean stays failed", () => {
  const {scope, calls, controller, sockets, drain} = fixture(undefined, true);
  for (const clean of [true, false, "true", undefined]) {
    const socket = new scope.WebSocket("ws://localhost:8887/");
    const [id] = calls.open.at(-1);
    const events = observe(socket);
    const cleanFlags = [];
    socket.addEventListener("close", e => {
      cleanFlags.push(e.wasClean);
      assert.equal(sockets.has(id), false, "registry retired before callback/reentry");
      controller.receive({id, event: "open"});
    });
    controller.receive({id, event: "open"});
    controller.receive({id, event: "close", code: 1001, clean});
    controller.receive({id, event: "close", code: 1006, clean: false});
    drain();
    assert.deepEqual(events, clean === true
      ? ["open", ["close", 1001, socket.CLOSED]]
      : ["open", "error", ["close", 1001, socket.CLOSED]]);
    assert.deepEqual(cleanFlags, [clean === true]);
    assert.equal(sockets.size, 0);
  }
});

test("page dispose closes sockets without events and drops late frames and timers", () => {
  const {scope, calls, controller, drain, advance} = fixture();
  const socket = new scope.WebSocket("ws://localhost:8887/");
  const events = observe(socket);
  controller.receive({id: calls.open[0][0], event: "open"});
  controller.dispose();
  assert.equal(socket.readyState, socket.CLOSED);
  assert.deepEqual(events, ["open"], "dispose must not emit synthetic close/error events");
  controller.receive({id: calls.open[0][0], event: "message", data: "late"});
  controller.receive({id: calls.open[0][0], event: "close", code: 1006, clean: false});
  advance(1000);
  drain();
  assert.deepEqual(events, ["open"]);
  assert.deepEqual(calls.close, [], "the host tears the bridge down with the view");
  assert.throws(() => socket.send("x"), {name: "InvalidStateError"});
});

test("a bridge open failure reports asynchronously once", () => {
  const {scope, drain} = fixture();
  // Reinstall with a bridge callback that throws before the plugin attaches handlers.
  const calls = {open: 0};
  installTransport(scope, () => {}, {
    local: {url: "ws://localhost:8887/", readOnly: true},
    open: () => { calls.open++; throw Error("host channel closed"); },
    send: () => {},
    close: () => {},
  });
  const socket = new scope.WebSocket("ws://localhost:8887/");
  const events = observe(socket);
  assert.equal(calls.open, 1);
  assert.equal(socket.readyState, socket.CONNECTING);
  drain();
  assert.deepEqual(events, ["error", ["close", 1006, socket.CLOSED]]);
});

test("loopback fetch handles one-shot GET and PATCH over service envelope with Headers and Request", async () => {
  const calls = [];
  const scope = {};
  const httpFetch = installLoopbackFetch(scope, {
    request(method, args, type) {
      calls.push({method, args, type});
      if (method === "loopback_fetch") {
        return Promise.resolve({
          status: 204,
          statusText: "No Content",
          headers: [["X-Daemon", "clash"], ["Content-Type", "application/json"]],
          body: '{"updated":true}',
        });
      }
      if (method === "loopback_stream_open") {
        queueMicrotask(() => {
          httpFetch.handleBridge({kind: "http_chunk", id: args.streamId, data: '{"mode":'});
          httpFetch.handleBridge({kind: "http_chunk", id: args.streamId, data: '"rule"}'});
          httpFetch.handleBridge({kind: "http_close", id: args.streamId});
        });
        return Promise.resolve({
          status: 200,
          statusText: "OK",
          headers: {"Content-Type": "application/json"},
        });
      }
      return Promise.resolve({closed: true});
    },
    warn: () => assert.fail("valid loopback fetch must not warn"),
  });

  // One-shot GET via stream collected by .json()
  const getRes = await scope.fetch("http://127.0.0.1:9090/configs", {
    headers: new Headers({"Authorization": "Bearer secret-token"}),
  });
  assert.equal(getRes.ok, true);
  assert.equal(getRes.status, 200);
  assert.equal(getRes.statusText, "OK");
  assert.equal(getRes.url, "http://127.0.0.1:9090/configs");
  assert.equal(getRes.headers.get("content-type"), "application/json");
  assert.deepEqual(await getRes.json(), {mode: "rule"});
  assert.equal(calls[0].method, "loopback_stream_open");
  assert.equal(calls[0].type, "service");
  assert.equal(calls[0].args.method, "GET");
  assert.equal(calls[0].args.headers.authorization, "Bearer secret-token");

  // One-shot PATCH via loopback_fetch
  const patchReq = new Request("http://[::1]:9090/configs", {
    method: "PATCH",
    headers: {"Content-Type": "application/json"},
    body: JSON.stringify({mode: "global"}),
  });
  const patchRes = await scope.fetch(patchReq);
  assert.equal(patchRes.ok, true);
  assert.equal(patchRes.status, 204);
  assert.equal(patchRes.headers.get("x-daemon"), "clash");
  const cloned = patchRes.clone();
  assert.deepEqual(await patchRes.json(), {updated: true});
  assert.equal(await cloned.text(), '{"updated":true}');
  assert.equal(calls[1].method, "loopback_fetch");
  assert.equal(calls[1].type, "service");
  assert.equal(calls[1].args.method, "PATCH");
  assert.equal(calls[1].args.body, '{"mode":"global"}');
});

test("loopback fetch streams NDJSON chunks through response.body.getReader() and propagates host errors", async () => {
  const scope = {};
  let openedId = 0;
  const httpFetch = installLoopbackFetch(scope, {
    request(method, args, type) {
      assert.equal(type, "service");
      if (method === "loopback_stream_open") {
        openedId = args.streamId;
        return Promise.resolve({
          status: 200,
          statusText: "OK",
          headers: {"Content-Type": "application/x-ndjson"},
        });
      }
      return Promise.resolve({closed: true});
    },
    warn: () => assert.fail("unexpected warn"),
  });

  const res = await scope.fetch(new URL("http://localhost:9090/logs?level=info"));
  assert.equal(res.ok, true);
  assert.ok(res.body instanceof ReadableStream);

  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  const lines = [];

  httpFetch.handleBridge({kind: "http_chunk", id: openedId, data: '{"up":12,"down":34}\n'});
  const first = await reader.read();
  assert.equal(first.done, false);
  assert.ok(first.value instanceof Uint8Array);
  lines.push(decoder.decode(first.value));

  httpFetch.handleBridge({kind: "http_chunk", id: openedId, data: '{"up":56,"down":78}\n'});
  // Unrelated bridge frames and unknown stream IDs are ignored.
  httpFetch.handleBridge({event: "message", id: openedId, data: "ws-frame"});
  httpFetch.handleBridge({kind: "http_chunk", id: 9999, data: "wrong"});
  const second = await reader.read();
  assert.equal(second.done, false);
  lines.push(decoder.decode(second.value));

  httpFetch.handleBridge({kind: "http_close", id: openedId});
  const end = await reader.read();
  assert.equal(end.done, true);
  assert.deepEqual(lines, ['{"up":12,"down":34}\n', '{"up":56,"down":78}\n']);

  // Host error mid-stream rejects reader.read() cleanly.
  const errRes = await scope.fetch("http://127.0.0.1:9090/traffic");
  const errReader = errRes.body.getReader();
  httpFetch.handleBridge({kind: "http_close", id: openedId, error: "daemon_reset"});
  await assert.rejects(() => errReader.read(), {message: "daemon_reset"});
});

test("B2 generalized loopback WS proxy honors allowLoopbackProxy while blocking 1337, privileged ports and non-loopback", () => {
  const {scope, calls, controller, drain, advance} = fixture({
    url: null,
    readOnly: false,
    allowLoopbackProxy: true,
  });

  // Allowed loopback WS targets
  const s1 = new scope.WebSocket("ws://127.0.0.1:9090/traffic?token=abc");
  const s2 = new scope.WebSocket("ws://localhost:8887/events");
  assert.equal(calls.open.length, 2);
  assert.equal(calls.open[0][1], "ws://127.0.0.1:9090/traffic?token=abc");
  assert.equal(calls.open[1][1], "ws://localhost:8887/events");
  assert.equal(calls.warn, 0);

  const ev1 = observe(s1);
  controller.receive({id: calls.open[0][0], event: "open"});
  controller.receive({id: calls.open[0][0], event: "message", data: '{"up":10}'});
  assert.deepEqual(ev1, ["open", ["message", '{"up":10}']]);

  // Blocked targets stay isolated and never reach bridge.open
  for (const bad of [
    "ws://127.0.0.1:1337/ws",
    "ws://localhost:1337/",
    "ws://127.0.0.1:80/ws",
    "ws://127.0.0.1:1023/ws",
    "ws://127.0.0.1:09090/ws",
    "ws://LOCALHOST:9090/ws",
    "wss://127.0.0.1:9090/ws",
    "ws://192.168.1.5:9090/ws",
    "ws://example.com:9090/ws",
    "ws://user@127.0.0.1:9090/ws",
    "ws://127.0.0.1:9090/ws#frag",
  ]) {
    let sock;
    try {
      sock = new scope.WebSocket(bad);
    } catch {
      continue;
    }
    const ev = observe(sock);
    advance(600);
    drain();
    assert.deepEqual(ev, ["error", ["close", 1006, sock.CLOSED]], bad);
  }
  assert.equal(calls.open.length, 2, "blocked WS URLs must never reach host bridge");
  assert.equal(calls.warn, 1);
  s1.close();
  s2.close();
});
