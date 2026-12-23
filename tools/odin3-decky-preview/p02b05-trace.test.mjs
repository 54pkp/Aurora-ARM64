import { test } from "node:test";
import assert from "node:assert/strict";
import { requests } from "../../packaging/odin3/decky/requests.js";

// P02b.05 evidence fixture, not product instrumentation. UI observations below
// are synthetic records, never computed from the reply or used to enable a row.
const method = "get_device_config";
const bits = ["true", "false", "missing", "wrong-type", "bad-result"];
const statuses = ["ok", "error", "timeout"];
const positive = value => Number.isSafeInteger(value) && value > 0;
const tri = value => value === true || value === false || value === null;
function supportOf(result) {
  if (!result || typeof result !== "object" || Array.isArray(result)) return "bad-result";
  if (!Object.hasOwn(result, "panelCalibrationSupported")) return "missing";
  const bit = result.panelCalibrationSupported;
  return typeof bit === "boolean" ? String(bit) : "wrong-type";
}
function replyValid({ status, bit }) {
  return statuses.includes(status) && (status === "ok" ? bits.includes(bit) : bit === null);
}

function inspect({ request, loader, renderer, frame }) {
  if (!request) return "request-unobserved";
  if (!positive(request.view) || !positive(request.id) ||
      request.method !== method || request.form !== "no-args") return "wrong-request";
  const later = [loader, renderer, frame].filter(event => event != null);
  if (later.some(event => event.view !== request.view || event.id !== request.id ||
      event.method !== request.method)) return "mixed-attempt";
  const order = [request, ...later].map(event => event.seq);
  if (order.some((seq, i) => !positive(seq) || (i > 0 && order[i - 1] >= seq))) return "bad-order";
  if (!loader || !renderer) return "reply-unobserved";
  if (!replyValid(loader) || !replyValid(renderer)) return "invalid-reply-category";
  if (loader.status !== "ok" || renderer.status !== "ok") {
    return `reply-outcome:${loader.status}/${renderer.status}`;
  }
  if (loader.bit !== renderer.bit) return "support-divergence";
  if (renderer.bit !== "true") return `same-reply:${renderer.bit}`;
  if (!frame || ![frame.device, frame.hasDeviceConfig, frame.row].every(tri) ||
      [frame.device, frame.hasDeviceConfig, frame.row].includes(null)) return "ui-unobserved";
  if (!frame.device || !frame.hasDeviceConfig) return frame.row ? "row-vs-gate-conflict" : "ui-gate-closed";
  return frame.row ? "row-observed" : "inspect-row-render";
}

function attempt(view = 1, id = 1) {
  const key = { view, id, method };
  return {
    request: { ...key, seq: 1, form: "no-args" },
    loader: { ...key, seq: 2, status: "ok", bit: "true" },
    renderer: { ...key, seq: 3, status: "ok", bit: "true" },
    frame: { ...key, seq: 4, device: true, hasDeviceConfig: true, row: false },
  };
}

test("P02b.05 does not borrow a different view, request, or method", () => {
  for (const stage of ["loader", "renderer", "frame"]) {
    for (const patch of [{ view: 2 }, { id: 2 }, { method: "get_initial_config" }]) {
      const trace = attempt();
      Object.assign(trace[stage], patch);
      assert.equal(inspect(trace), "mixed-attempt");
    }
  }
  const trace = attempt();
  assert.equal(inspect({ ...trace, request: null }), "request-unobserved");
  for (const patch of [{ method: "get_initial_config" }, { form: "other" }]) {
    assert.equal(inspect({ ...trace, request: { ...trace.request, ...patch } }), "wrong-request");
  }
});

test("P02b.05 does not reuse a pre-settlement or unobserved UI snapshot", () => {
  const trace = attempt();
  assert.equal(inspect({ ...trace, frame: { ...trace.frame, seq: 3 } }), "bad-order");
  assert.equal(inspect({ ...trace, loader: null }), "reply-unobserved");
  assert.equal(inspect({ ...trace, renderer: null }), "reply-unobserved");
  assert.equal(inspect({ ...trace, frame: null }), "ui-unobserved");
  assert.equal(inspect({ ...trace, frame: { ...trace.frame, hasDeviceConfig: null } }), "ui-unobserved");
});

test("P02b.05 separates agreed support values from changed or failed replies", () => {
  for (const [body, bit] of [
    [{ panelCalibrationSupported: false }, "false"],
    [{}, "missing"],
    [{ panelCalibrationSupported: "true" }, "wrong-type"],
    [null, "bad-result"],
  ]) {
    assert.equal(supportOf(body), bit);
    const trace = attempt();
    trace.renderer.bit = bit;
    assert.equal(inspect(trace), "support-divergence");
    trace.loader.bit = bit;
    assert.equal(inspect(trace), `same-reply:${bit}`);
  }
  const trace = attempt();
  trace.loader = { ...trace.loader, status: "error", bit: null };
  trace.renderer = { ...trace.renderer, status: "timeout", bit: null };
  assert.equal(inspect(trace), "reply-outcome:error/timeout");
  trace.renderer.bit = "true";
  assert.equal(inspect(trace), "invalid-reply-category");
});

test("P02b.05 distinguishes local UI gating from an unexplained absent row", () => {
  const trace = attempt();
  assert.equal(inspect(trace), "inspect-row-render");
  trace.frame.hasDeviceConfig = false;
  assert.equal(inspect(trace), "ui-gate-closed");
  trace.frame.row = true;
  assert.equal(inspect(trace), "row-vs-gate-conflict");
  trace.frame.hasDeviceConfig = true;
  trace.frame.device = false;
  assert.equal(inspect(trace), "row-vs-gate-conflict");
  trace.frame.device = true;
  assert.equal(inspect(trace), "row-observed");
});

test("P02b.05 old renderer closure and a reused numeric ID are not same-view proof", async () => {
  function open() {
    const sent = [];
    const api = requests(message => sent.push(message), { setTimeout() {}, clearTimeout() {} });
    return { api, sent };
  }
  const old = open();
  const retired = old.api.request(method, []);
  const rejected = assert.rejects(retired, /session closed/);
  old.api.dispose();
  const fresh = open();
  let result;
  const current = fresh.api.request(method, []).then(value => { result = supportOf(value); });
  assert.deepEqual(old.sent, [{ type: "call", id: 1, method, args: [] }]);
  assert.deepEqual(fresh.sent, old.sent);
  old.api.reply({ id: 1, result: { panelCalibrationSupported: true } });
  await rejected;
  assert.equal(result, undefined);
  const trace = attempt(2, 1);
  assert.equal(inspect({ ...trace, loader: attempt(1, 1).loader }), "mixed-attempt");
  fresh.api.reply({ id: 1, result: { panelCalibrationSupported: false } });
  await current;
  assert.equal(result, "false");
  trace.loader.bit = trace.renderer.bit = result;
  assert.equal(inspect({ ...trace, frame: null }), "same-reply:false");
  fresh.api.dispose();
});
