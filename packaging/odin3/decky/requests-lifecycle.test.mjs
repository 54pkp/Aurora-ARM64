import { test } from "node:test";
import assert from "node:assert/strict";
import { requests } from "./requests.js";

function harness() {
  const timers = new Map();
  const sent = [];
  let next = 0;
  const clock = {
    setTimeout(fn, ms) {
      const id = ++next;
      timers.set(id, { fn, ms });
      return id;
    },
    clearTimeout(id) { timers.delete(id); },
  };
  const open = () => requests(message => sent.push(message), clock);
  return { open, timers, sent };
}

// Attach both handlers before dispose. A missing settlement must fail the test
// without waiting for the real 30s/110s timeout or a permanently pending task.
function observe(task) {
  const events = [];
  task.then(
    value => events.push({ status: "fulfilled", value }),
    reason => events.push({ status: "rejected", reason }),
  );
  return events;
}

function assertRejected(events) {
  assert.equal(events.length, 1, "dispose must settle each outstanding request once");
  assert.equal(events[0].status, "rejected");
  assert.ok(events[0].reason instanceof Error);
}

test("dispose rejects plugin and service requests without replay or late cancellation", async () => {
  const { open, timers, sent } = harness();
  const api = open();
  const plugin = observe(api.request("work", [1]));
  const service = observe(api.request("get_info", {}, "service"));
  const stale = Array.from(timers.values(), job => job.fn);
  assert.equal(stale.length, 2);
  api.dispose();
  await Promise.resolve();
  assertRejected(plugin);
  assertRejected(service);
  assert.equal(timers.size, 0);

  api.dispose();
  api.reply({ id: 1, result: true });
  api.reply({ id: 2, error: "late" });
  for (const fn of stale) fn();
  await assert.rejects(api.request("work", [1]));
  await assert.rejects(api.request("get_info", {}, "service"));
  assertRejected(plugin);
  assertRejected(service);
  assert.deepEqual(sent.map(m => [m.type, m.method]), [
    ["call", "work"], ["service", "get_info"],
  ]);
  assert.equal(timers.size, 0);
});

test("old reply, timer and dispose closures cannot settle or cancel a replacement bridge", async () => {
  const { open, timers, sent } = harness();
  const old = open();
  const before = observe(old.request("work", []));
  const oldReply = old.reply;
  const oldTimer = timers.values().next().value.fn;
  const oldId = sent[0].id;
  old.dispose();
  await Promise.resolve();
  assertRejected(before);

  const fresh = open();
  const after = observe(fresh.request("get_info", {}, "service"));
  const freshId = sent[1].id;
  assert.equal(timers.size, 1);
  // Dispatch through the original closure even when both bridges use id 1.
  // Misrouting old messages to fresh.reply must be prevented by the host.
  oldReply({ id: oldId, result: "stale" });
  oldTimer();
  old.dispose();
  await Promise.resolve();
  assert.deepEqual(after, []);
  assert.equal(timers.size, 1);
  fresh.reply({ id: freshId, result: "current" });
  await Promise.resolve();
  assert.deepEqual(after, [{ status: "fulfilled", value: "current" }]);
  assertRejected(before);
  assert.equal(timers.size, 0);
  assert.deepEqual(sent.map(m => m.type), ["call", "service"]);
  fresh.dispose();
});

test("same sender replacement retires work and cannot reuse an id after disposal", async () => {
  const sent = [];
  const send = m => sent.push(m);
  const clock = {setTimeout() {}, clearTimeout() {}};
  const old = requests(send, clock);
  const pending = observe(old.request("work", [1]));
  const next = requests(send, clock);
  await Promise.resolve();
  assertRejected(pending);
  await assert.rejects(old.request("work", [2]));
  const read = next.request("get_info", {}, "service");
  next.reply({id: sent[0].id, result: "stale"});
  next.reply({id: sent[1].id, result: "current"});
  assert.equal(await read, "current");
  next.dispose();
  const current = requests(send, clock);
  const task = current.request("work", [3]);
  current.reply({id: sent[1].id, error: "late"});
  current.reply({id: sent[2].id, result: null});
  assert.equal(await task, null);
  assert.deepEqual(sent.map(m => m.id), [1, 2, 3]);
});

test("malformed replies never report success and valid false results survive", async () => {
  const {open, timers, sent} = harness();
  const api = open();
  api.reply(null);
  for (const data of [{}, {error:""}, {error:1}, {result:true,error:"conflict"}]) {
    const task = api.request("work", []);
    const {id} = sent.at(-1);
    api.reply({id, ...data});
    api.reply({id, result:true});
    await assert.rejects(task, /Invalid Decky reply/);
  }
  const task = api.request("work", []);
  api.reply({id: sent.at(-1).id, result:false});
  assert.equal(await task, false);
  assert.equal(timers.size, 0);
});

test("cancel on a broken pipe never resubmits the operation", async () => {
  const sent = [];
  let fire;
  const api = requests(m => {
    sent.push(m.type);
    if (m.type === "cancel") throw Error("closed");
  }, {setTimeout(fn) { fire = fn; }, clearTimeout() {}});
  const task = api.request("work", []);
  fire(); fire(); api.dispose();
  await assert.rejects(task, /Check the result/);
  assert.deepEqual(sent, ["call", "cancel"]);
});
