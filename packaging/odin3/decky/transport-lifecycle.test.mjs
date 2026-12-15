import {test} from "node:test";
import assert from "node:assert/strict";
import {installTransport} from "./transport.js";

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
  const install = () => installTransport(scope, () => {});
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
