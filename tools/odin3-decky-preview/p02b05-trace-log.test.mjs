import { test } from "node:test";
import assert from "node:assert/strict";
import { inspectPanelLog } from "./p02b05-trace-log.mjs";

const key = { view: 12, gen: 2, id: 93 };
const record = (seq, stage, kind, { view, gen, id } = key) =>
  ["2026-01-01T00:00:00.000000Z  INFO aurora::qa::p02b05: get_device_config",
   "view=" + view, "gen=" + gen, "id=" + id, "seq=" + seq,
   "stage=" + JSON.stringify(stage), "class=" + JSON.stringify(kind)].join(" ");
const request = record(1, "request", "legacy-noargs");
const loader = record(2, "loader", "true");
const renderer = record(3, "renderer", "true");
const run = (...lines) => lines.join("\r\n");
const trace = run(request, loader, renderer);
const frame = { ...key, afterSeq: 3, device: true, hasDeviceConfig: true, row: true };

test("actual-format trace separates transport, shape and gate outcomes", () => {
  assert.equal(inspectPanelLog(request, key).finding, "loader-unobserved");
  assert.equal(inspectPanelLog(run(request, loader), key).finding, "renderer-unobserved");
  assert.equal(inspectPanelLog(run(request, record(2, "host", "error")), key).finding, "host-error");
  assert.equal(inspectPanelLog(run(request, record(2, "loader", "timeout"), record(3, "renderer", "error")), key).finding, "reply-failure");
  for (const kind of ["false", "missing", "wrong-type", "not-object"]) {
    const reply = record(3, "renderer", kind);
    assert.equal(inspectPanelLog(run(request, loader, reply), key).finding, "support-divergence");
    const paired = inspectPanelLog(run(request, record(2, "loader", kind), reply), key, frame);
    assert.equal(paired.finding, "same-nontrue-support");
    assert.equal(paired.loader, kind);
    assert.equal(paired.renderer, kind);
  }
  assert.equal(inspectPanelLog(run(record(1, "request", "other"), loader, renderer), key).finding, "wrong-request-form");
});

test("rejects repeated or missing data, unrelated generations, and unrecognized formats", () => {
  assert.equal(inspectPanelLog(run(trace, trace), key).finding, "ambiguous-view");
  assert.equal(inspectPanelLog(run(request, renderer), key).finding, "ambiguous-view");
  assert.equal(inspectPanelLog(run(request, loader, record(3, "renderer", "true", { ...key, gen: 3 })), key).finding, "ambiguous-view");
  assert.equal(inspectPanelLog(run(request, loader, record(3, "renderer", "true", { ...key, id: 7 })), key).finding, "ambiguous-view");
  assert.equal(inspectPanelLog(run(request, loader, renderer, record(4, "renderer", "true")), key).finding, "ambiguous-view");
  const escaped = record(2, "loader", "not a category");
  assert.deepEqual(inspectPanelLog(run(request, escaped), key), { ...key, finding: "malformed-trace" });
  assert.equal(inspectPanelLog("2026-01-01T00:00:01Z  INFO aurora::other: " + request, key).finding, "request-unobserved");
  assert.equal(inspectPanelLog(run(request, loader, renderer.replace('class="true"', 'class=true"')), key).finding, "malformed-trace");
  assert.equal(inspectPanelLog(trace.replaceAll('"', ""), key).finding, "ui-unobserved");
  const secondView = { ...key, view: 42 };
  assert.equal(inspectPanelLog(run(trace, record(1, "request", "legacy-noargs", secondView)), key, frame).finding, "row-observed");
  assert.equal(inspectPanelLog(trace, secondView, frame).finding, "request-unobserved");
});

test("does not infer UI state from a successful renderer receipt", () => {
  assert.equal(inspectPanelLog(trace, key).finding, "ui-unobserved");
  assert.equal(inspectPanelLog(trace, key, { ...frame, afterSeq: 2 }).finding, "ui-frame-not-linked");
  assert.equal(inspectPanelLog(trace, key, { ...frame, afterSeq: 4 }).finding, "ui-frame-not-linked");
  assert.equal(inspectPanelLog(trace, key, { ...frame, gen: 1 }).finding, "ui-frame-not-linked");
  assert.equal(inspectPanelLog(trace, key, { ...frame, hasDeviceConfig: null }).finding, "ui-state-unobserved");
  assert.equal(inspectPanelLog(trace, key, { ...frame, device: false }).finding, "row-vs-gate-conflict");
  assert.equal(inspectPanelLog(trace, key, { ...frame, hasDeviceConfig: false, row: false }).finding, "ui-gate-closed");
  assert.equal(inspectPanelLog(trace, key, { ...frame, row: false }).finding, "inspect-row-render");
  assert.equal(inspectPanelLog(trace, key, frame).finding, "row-observed");
});

test("current Rust generation= logger and older gen= archives are both parsed; never mix formats", () => {
  const current = trace.replaceAll(" gen=", " generation=");
  assert.equal(inspectPanelLog(current, key).finding, "ui-unobserved");
  assert.equal(inspectPanelLog(current, key, frame).finding, "row-observed");
  const ui = run(trace, record(4,"ui","loaded-true"), record(5,"ui","panel-true"),
    record(6,"ui","row-built"), record(7,"ui","row-layout-present"));
  assert.equal(inspectPanelLog(ui.replaceAll(" gen=", " generation="),key).finding,"row-layout-observed");
  assert.equal(inspectPanelLog(run(request,loader.replace(" gen=", " generation="),renderer),key).finding,"ambiguous-view");
  assert.equal(inspectPanelLog(current.replaceAll("generation=", "generation_other="),key).finding,"malformed-trace");
  assert.equal(inspectPanelLog(current.replaceAll("generation=", "generation=0x"),key).finding,"malformed-trace");
});

test("P02b.05 exact opt-in UI breadcrumbs do not claim a physical frame", () => {
  const loadedFalse = record(4, "ui", "loaded-false");
  assert.equal(inspectPanelLog(run(trace, loadedFalse), key).finding, "config-loaded-false-observed");
  const loaded = record(5, "ui", "loaded-true");
  assert.equal(inspectPanelLog(run(trace, loadedFalse, loaded), key).finding, "config-loaded-panel-unobserved");
  const panel = record(6, "ui", "panel-true");
  const row = record(7, "ui", "row-built");
  const dom = record(8, "ui", "row-layout-present");
  assert.equal(inspectPanelLog(run(trace, loadedFalse, loaded, panel), key).finding, "panel-gate-passed-row-unobserved");
  assert.equal(inspectPanelLog(run(trace, loadedFalse, loaded, panel, row), key).finding, "row-built-layout-unobserved");
  const whole = run(trace, loadedFalse, loaded, panel, row, dom);
  const diagnosis = inspectPanelLog(whole, key);
  assert.equal(diagnosis.finding, "row-layout-observed");
  assert.deepEqual(diagnosis.uiObservations, ["loaded-false","loaded-true","panel-true","row-built","row-layout-present"]);
  assert.equal(inspectPanelLog(whole, key, {...frame, afterSeq: 8}).finding, "row-observed");
});

test("P02b.05 rejects out-of-order, raced and nontrue UI receipts", () => {
  assert.equal(inspectPanelLog(run(trace, record(4,"ui","row-layout-present")),key).finding,"ambiguous-view");
  assert.equal(inspectPanelLog(run(trace, record(4,"ui","loaded-true"), record(5,"ui","loaded-true")),key).finding,"ambiguous-view");
  assert.equal(inspectPanelLog(run(request, record(2,"loader","false"),record(3,"renderer","false"),record(4,"ui","loaded-true")),key).finding,"ambiguous-view");
  assert.equal(inspectPanelLog(run(trace, record(4,"request","legacy-noargs",{...key,id:94}),record(5,"ui","loaded-true")),key).finding,"ambiguous-view");
});

test("a racing or superseding config request leaves the frame unlinked", () => {
  const other = { ...key, id: 94 };
  const racing = run(request, record(2, "request", "positional-noargs", other), record(3, "loader", "true"), record(4, "renderer", "true"));
  assert.equal(inspectPanelLog(racing, key, { ...frame, afterSeq: 4 }).finding, "ui-frame-not-linked");
  const superseded = run(trace, record(4, "request", "legacy-noargs", { ...other, gen: 3 }));
  assert.equal(inspectPanelLog(superseded, key, { ...frame, afterSeq: 4 }).finding, "ui-frame-not-linked");
  const previous = run(record(1, "request", "legacy-noargs", other), record(2, "loader", "false", other),
    record(3, "renderer", "false", other), record(4, "request", "legacy-noargs"),
    record(5, "loader", "true"), record(6, "renderer", "true"));
  assert.equal(inspectPanelLog(previous, key, { ...frame, afterSeq: 6 }).finding, "row-observed");
});

test("W52AD routes by the first observed getter boundary, never by a standalone helper", () => {
  const route = (...lines) => inspectPanelLog(run(...lines), key).nextCheck;
  assert.equal(route("standalone status supported=true, no same-call trace"), "observe-natural-exact-request");
  assert.equal(route(record(1, "request", "other"), loader, renderer), "observe-natural-exact-request");
  assert.equal(route(request), "collect-loader-receipt");
  assert.equal(route(request, record(2, "host", "error")), "verify-host-outcome");
  assert.equal(route(request, loader), "collect-renderer-receipt");
  assert.equal(route(request, record(2, "loader", "timeout"), record(3, "renderer", "error")), "verify-loader-outcome");
  for (const rendererClass of ["error", "invalid", "timeout"]) {
    assert.equal(route(request, loader, record(3, "renderer", rendererClass)), "verify-renderer-settlement");
  }
  assert.equal(route(request, loader, record(3, "renderer", "false")), "inspect-first-reply-divergence");
  const nativeFalse = record(2, "loader", "false");
  const rendererFalse = record(3, "renderer", "false");
  assert.equal(route(request, nativeFalse, rendererFalse), "verify-same-call-helper");
  assert.equal(route(request, nativeFalse, record(3, "renderer", "false", { ...key, id: 94 })), undefined);
  for (const kind of ["missing", "wrong-type", "not-object"]) {
    assert.equal(route(request, record(2, "loader", kind), record(3, "renderer", kind)), "verify-exact-getter-shape");
  }
});

test("W52AD routes stock UI only after independent same-view state and row evidence", () => {
  const whole = run(trace, record(4, "ui", "loaded-true"), record(5, "ui", "panel-true"),
    record(6, "ui", "row-built"), record(7, "ui", "row-layout-present"));
  const layout = inspectPanelLog(whole, key);
  assert.equal(layout.finding, "row-layout-observed");
  assert.equal(layout.nextCheck, "observe-independent-frame");
  const classify = partial => inspectPanelLog(whole, key, { ...frame, afterSeq: 7, ...partial }).nextCheck;
  assert.equal(classify({ id: 94, row: false }), "observe-independent-frame");
  assert.equal(classify({ hasDeviceConfig: null, row: false }), "observe-independent-frame");
  assert.equal(classify({ device: false, row: true }), "observe-independent-frame");
  assert.equal(classify({ device: false, row: false }), "inspect-stock-config-state");
  assert.equal(classify({ hasDeviceConfig: false, row: false }), "inspect-stock-config-state");
  assert.equal(classify({ row: false }), "inspect-stock-row-render-focus");
  assert.equal(classify({}), undefined);
});

test("W52AG separates actual host admission rejections from unobserved Loader receipts", () => {
  for (const kind of ["queue-capacity", "access-denied", "prior-denial", "review-unavailable"]) {
    const blocked = run(request, record(2, "host", kind), record(3, "renderer", "error"));
    const diagnosis = inspectPanelLog(blocked, key);
    assert.equal(diagnosis.finding, "host-error");
    assert.equal(diagnosis.host, kind);
    assert.equal(diagnosis.loader, null);
    assert.equal(diagnosis.nextCheck, "verify-host-outcome");
    assert.equal(inspectPanelLog(run(request, record(2, "host", kind), renderer), key).finding, "ambiguous-view");
  }
  assert.equal(inspectPanelLog(run(request, record(2, "renderer", "error")), key).finding, "loader-unobserved");
  assert.equal(inspectPanelLog(run(request, record(2, "renderer", "true")), key).finding, "ambiguous-view");
  assert.equal(inspectPanelLog(run(request, record(2, "loader", "timeout"), renderer), key).finding, "ambiguous-view");
  assert.equal(inspectPanelLog(run(request, record(2, "host", "arbitrary-error-text")), key).finding, "ambiguous-view");
});


test("W52AH the silent native request cap cannot link a newer frame to the final recorded reply", () => {
  const lines = [];
  for (let id = 1; id <= 16; id++) {
    const k = { ...key, id };
    lines.push(record(lines.length + 1, "request", "legacy-noargs", k),
      record(lines.length + 2, "loader", "true", k), record(lines.length + 3, "renderer", "true", k));
  }
  const last = { ...key, id: 16 }, previous = { ...key, id: 15 };
  const frameAt = (k, afterSeq) => ({ ...frame, ...k, afterSeq });
  const capped = run(...lines);
  // At seq 48 the diagnostic can no longer prove that a 17th getter did
  // not happen before this independent frame, even with identical IDs.
  const uncertain = inspectPanelLog(capped, last, frameAt(last, 48));
  assert.equal(uncertain.finding, "ui-frame-not-linked");
  assert.equal(uncertain.nextCheck, "observe-fresh-view-before-trace-cap");
  assert.equal(uncertain.loader, "true");
  assert.equal(uncertain.renderer, "true");
  assert.equal(inspectPanelLog(capped, last).finding, "ui-unobserved");
  assert.equal(inspectPanelLog(capped, previous, frameAt(previous, 45)).finding, "row-observed");
  assert.equal(inspectPanelLog(run(...lines.slice(0, 45)), previous, frameAt(previous, 45)).finding, "row-observed");
  const lastFalse = run(...lines.slice(0, 46), record(47, "loader", "false", last), record(48, "renderer", "false", last));
  assert.equal(inspectPanelLog(lastFalse, last, frameAt(last, 48)).finding, "same-nontrue-support");
  const invisible = { ...key, id: 17 };
  assert.equal(inspectPanelLog(capped, invisible).finding, "request-unobserved");
  assert.equal(inspectPanelLog(run(capped, record(49, "request", "legacy-noargs", invisible)), invisible).finding, "ambiguous-view");
});
