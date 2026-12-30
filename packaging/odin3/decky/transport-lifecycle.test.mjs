import {test} from "node:test";
import assert from "node:assert/strict";
import {installTransport, installLoopbackFetch} from "./transport.js";

function fixture(t) {
  if (typeof globalThis.CloseEvent === "undefined") {
    globalThis.CloseEvent = class extends Event {
      constructor(type, init) {
        super(type);
        Object.assign(this, init);
      }
    };
    t.after(() => { delete globalThis.CloseEvent; });
  }
  let now = 0, serial = 0;
  const tasks = new Map();
  const scope = {
    WebSocket: class { constructor() { throw Error("unexpected network access"); } },
    setTimeout(fn, delay = 0) {
      const id = ++serial;
      tasks.set(id, {at: now + delay, fn});
      return id;
    },
    clearTimeout(id) { tasks.delete(id); },
  };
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
      assert.ok(count < 16, "timer loop");
      fn();
    }
  }
  const install = bridge => installTransport(scope, () => {}, bridge);
  install();
  return {scope, install, takeDue, drain, advance(ms) { now += ms; }};
}

function observe(socket) {
  const events = [];
  socket.onopen = () => events.push("open");
  socket.onmessage = () => events.push("message");
  socket.onerror = () => events.push("error");
  socket.onclose = e => events.push(["close", e.code, socket.readyState]);
  return events;
}

test("explicit close wins when the 600 ms failure callback is already queued", t => {
  const clock = fixture(t);
  const socket = new clock.scope.WebSocket("wss://fixture.invalid/a");
  const events = observe(socket);
  clock.advance(600);
  // A dequeued task can still run even if close clears the timer handle.
  const queuedFailure = clock.takeDue();
  assert.equal(typeof queuedFailure, "function");
  socket.close();
  socket.close();
  assert.equal(socket.readyState, socket.CLOSING);
  assert.deepEqual(events, []);
  queuedFailure();
  clock.drain();
  clock.advance(600);
  clock.drain();
  assert.deepEqual(events, [["close", 1006, socket.CLOSED]]);
  assert.equal(socket.readyState, socket.CLOSED);
});

test("reinstalling on the same global retires old callbacks without silencing the new socket", t => {
  const clock = fixture(t);
  const old = new clock.scope.WebSocket("wss://fixture.invalid/same");
  const oldEvents = observe(old);
  clock.advance(100);
  clock.install();
  const fresh = new clock.scope.WebSocket("wss://fixture.invalid/same");
  const freshEvents = observe(fresh);
  clock.advance(500);
  clock.drain();
  assert.deepEqual(oldEvents, [], "previous installation fired callbacks after replacement");
  assert.deepEqual(freshEvents, []);
  assert.equal(fresh.readyState, fresh.CONNECTING);
  clock.advance(100);
  clock.drain();
  assert.deepEqual(freshEvents, ["error", ["close", 1006, fresh.CLOSED]]);
  assert.deepEqual(oldEvents, []);
});

test("replacement during error dispatch suppresses stale callbacks and retries", t => {
  const clock = fixture(t);
  const Old = clock.scope.WebSocket;
  const socket = new Old("wss://fixture.invalid/a");
  socket.addEventListener("error", clock.install);
  const events = observe(socket);
  clock.advance(600);
  clock.drain();
  assert.deepEqual(events, []);
  const retired = new Old("wss://fixture.invalid/a");
  assert.equal(retired.readyState, retired.CLOSED);
});

test("explicit close wins clean host echo but view dispose retires a queued local terminal callback", t => {
  const clock = fixture(t);
  const opened = [], closed = [];
  const controller = clock.install({
    local: {url:"ws://localhost:8887/",readOnly:true},
    open: id => opened.push(id), send: () => {}, close: id => closed.push(id),
  });
  const socket = new clock.scope.WebSocket("ws://localhost:8887/");
  const events = observe(socket);
  const flags=[];
  socket.addEventListener("close", e => flags.push(e.wasClean));
  controller.receive({id: opened[0], event:"open"});
  socket.close();
  controller.receive({id: opened[0], event:"close",code:1001,clean:true});
  assert.equal(socket.readyState,socket.CLOSING);
  clock.drain();
  assert.deepEqual(events,["open",["close",1000,socket.CLOSED]]);
  assert.deepEqual(flags,[true]);

  const pending = new clock.scope.WebSocket("ws://localhost:8887/");
  const pendingEvents = observe(pending);
  controller.receive({id:opened[1],event:"open"});
  pending.close();
  controller.receive({id:opened[1],event:"close",code:1001,clean:true});
  const alreadyQueued=clock.takeDue();
  assert.equal(typeof alreadyQueued,"function");
  controller.dispose();
  alreadyQueued();
  clock.drain();
  assert.equal(pending.readyState,pending.CLOSED);
  assert.deepEqual(pendingEvents,["open"],"disposed view suppresses queued terminal callbacks");
  assert.deepEqual(closed,opened);
});

test("throwing open retires immediately and view dispose suppresses its queued failure and new opens", t => {
  const clock = fixture(t);
  let opens=0;
  const controller=clock.install({
    local:{url:"ws://localhost:8887/",readOnly:true},
    open:()=>{opens++;throw Error("mock channel failed");}, send:()=>{},close:()=>{},
  });
  const socket=new clock.scope.WebSocket("ws://localhost:8887/");
  const events=observe(socket);
  assert.equal(socket.readyState,socket.CONNECTING);
  const alreadyQueued=clock.takeDue();
  assert.equal(typeof alreadyQueued,"function");
  controller.dispose();
  alreadyQueued();
  clock.drain();
  assert.deepEqual(events,[]);
  assert.equal(socket.readyState,socket.CLOSED);
  const retired=new clock.scope.WebSocket("ws://localhost:8887/");
  assert.equal(retired.readyState,retired.CLOSED);
  assert.equal(opens,1);
});

test("loopback fetch AbortSignal and ReadableStream.cancel() immediately send loopback_stream_close", async () => {
  const closedIds = [];
  const openedIds = [];
  const scope = {};
  installLoopbackFetch(scope, {
    request(method, args, type) {
      assert.equal(type, "service");
      if (method === "loopback_stream_open") {
        openedIds.push(args.streamId);
        return Promise.resolve({status: 200, statusText: "OK", headers: {}});
      }
      if (method === "loopback_stream_close") {
        closedIds.push(args.streamId);
        return Promise.resolve({closed: true});
      }
      return Promise.resolve({});
    },
    warn: () => {},
  });

  // Pre-aborted signal never hits request().
  const pre = new AbortController();
  pre.abort();
  await assert.rejects(() => scope.fetch("http://127.0.0.1:9090/logs", {signal: pre.signal}), {name: "AbortError"});
  assert.equal(openedIds.length, 0);

  // Abort while reading stream triggers loopback_stream_close and rejects reader.read().
  const ac = new AbortController();
  const res1 = await scope.fetch("http://127.0.0.1:9090/logs", {signal: ac.signal});
  const reader1 = res1.body.getReader();
  const pendingRead = reader1.read();
  ac.abort();
  await assert.rejects(() => pendingRead, {name: "AbortError"});
  assert.deepEqual(closedIds, [openedIds[0]]);

  // ReadableStream.cancel() triggers loopback_stream_close once.
  const res2 = await scope.fetch("http://127.0.0.1:9090/traffic");
  const reader2 = res2.body.getReader();
  await reader2.cancel("user_left");
  assert.deepEqual(closedIds, [openedIds[0], openedIds[1]]);
});

test("loopback fetch aborts cleanly while loopback_stream_open is still pending", async () => {
  const closedIds = [];
  let resolveOpen;
  let pendingId = 0;
  const scope = {};
  installLoopbackFetch(scope, {
    request(method, args, type) {
      assert.equal(type, "service");
      if (method === "loopback_stream_open") {
        pendingId = args.streamId;
        return new Promise(resolve => { resolveOpen = resolve; });
      }
      if (method === "loopback_stream_close") {
        closedIds.push(args.streamId);
        return Promise.resolve({closed: true});
      }
      return Promise.resolve({});
    },
    warn: () => {},
  });

  const ac = new AbortController();
  const pendingFetch = scope.fetch("http://127.0.0.1:9090/slow", {signal: ac.signal});
  ac.abort();
  await assert.rejects(() => pendingFetch, {name: "AbortError"});
  assert.deepEqual(closedIds, [pendingId]);
  // Late open resolution does not emit duplicate close or throw.
  resolveOpen({status: 200, statusText: "OK", headers: {}});
  await Promise.resolve();
  assert.deepEqual(closedIds, [pendingId]);
});

test("loopback fetch enforces MAX_ACTIVE_STREAMS = 8 and cleans up all open streams on dispose()", async () => {
  const closedIds = [];
  const originalFetch = () => Promise.reject(new Error("original"));
  const scope = {fetch: originalFetch};
  const httpFetch = installLoopbackFetch(scope, {
    request(method, args, type) {
      assert.equal(type, "service");
      if (method === "loopback_stream_open") {
        return Promise.resolve({status: 200, statusText: "OK", headers: {}});
      }
      if (method === "loopback_stream_close") {
        closedIds.push(args.streamId);
        return Promise.resolve({closed: true});
      }
      return Promise.resolve({});
    },
    warn: () => {},
  });

  const responses = [];
  for (let i = 0; i < 8; i++) {
    responses.push(await scope.fetch(`http://127.0.0.1:9090/stream/${i}`));
  }

  // 9th concurrent stream must be rejected.
  await assert.rejects(
    () => scope.fetch("http://127.0.0.1:9090/stream/overflow"),
    {name: "TypeError", message: "Too many active loopback streams"},
  );

  // Closing one stream frees a slot.
  await responses[0].body.cancel();
  assert.equal(closedIds.length, 1);
  const replacement = await scope.fetch("http://127.0.0.1:9090/stream/replacement");
  const reader = replacement.body.getReader();

  // dispose() cancels all 8 remaining streams and restores original fetch.
  httpFetch.dispose();
  assert.equal(scope.fetch, originalFetch, "dispose must restore original global.fetch");
  assert.equal(closedIds.length, 9, "all active streams must receive loopback_stream_close");
  const end = await reader.read();
  assert.equal(end.done, true, "disposed stream terminates cleanly");

  // Repeated dispose() is a safe no-op and late bridge chunks are ignored.
  httpFetch.dispose();
  httpFetch.handleBridge({kind: "http_chunk", id: 9, data: "late"});
  assert.equal(closedIds.length, 9);
});
