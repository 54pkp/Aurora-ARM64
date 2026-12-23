import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { lstatSync, readFileSync } from "node:fs";
import { basename } from "node:path";
import { Script, createContext } from "node:vm";
import { requests } from "../../packaging/odin3/decky/requests.js";

// Execute only the reviewed component excerpts in the qa-dsh41 archive,
// not a caller-supplied module. A VM alone is not a sandbox for unknown code.
const archive = "01b-plugin-ui-insights.txt";
const expectedSha = "463aa9a828f393c3bece28497ce39f0121b1b34fbeacef8aa26424aeb8afc521";
const method = "get_device_config";

function sourceSections(path) {
  if (basename(path) !== archive) throw new Error("expected qa-dsh41 UI archive");
  const stat = lstatSync(path);
  if (!stat.isFile() || stat.size !== 47656) throw new Error("unexpected archive shape");
  const bytes = readFileSync(path);
  if (createHash("sha256").update(bytes).digest("hex") !== expectedSha) {
    throw new Error("qa-dsh41 archive hash mismatch");
  }
  const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes).replaceAll("\r\n", "\n");
  // The capture repeats the same source excerpt for nearby matches.
  const panel = [...new Set([...text.matchAll(/^function PanelCalibration\(\{ supported \}\) \{\n[\s\S]*?^}[ \t]*$/gm)].map(m => m[0]))];
  const settings = text.split("\n").filter(line =>
    line.startsWith("    return SP_JSX.jsxs(SP_JSX.Fragment, { children: [SP_JSX.jsx(ConfigSection,") &&
    line.includes("loaded: hasDeviceConfig") && line.includes("SP_JSX.jsx(PanelCalibration,"));
  assert.equal(panel.length, 1, "missing or ambiguous original PanelCalibration function");
  assert.equal(settings.length, 1, "missing or ambiguous original settings return");
  const cancel = [...new Set([...text.matchAll(/^    const cancel = async \(\) => \{\n[\s\S]*?^    \};[ \t]*$/gm)].map(m => m[0]))];
  assert.equal(cancel.length, 1, "missing or ambiguous original cancel callback");
  const excerpt = (re, label) => {
    const parts = [...new Set([...text.matchAll(re)].map(match => match[0]))];
    assert.equal(parts.length, 1, "missing or ambiguous original " + label);
    return parts[0];
  };
  // Use exactly the first read-only portion of the original modal, not the
  // omitted interactive operations (calibrate/step/save).
  const modalInit = excerpt(/^    const refresh = async \(\) => \{\n(?:(?!^--- ).*\n)*?^    \}, \[\]\);$/gm, "modal mount");
  const modalValues = excerpt(/^    const attr = rate\?\.attr \?\? null;\n    const live =[^\n]+\n    const fallback =[^\n]+$/gm, "modal values");
  const modalDisplay = excerpt(/^    const measured =[^\n]*\n[\s\S]*?^    const saveDisabled = controlsDisabled \|\| live == null;$/gm, "modal display");
  const modalReads = excerpt(/^const getPanelCalibration = \(\) => call\("get_panel_calibration"\);\nconst getPanelRate = \(\) => call\("get_panel_rate"\);$/gm, "modal getter wrappers");
  const formatHz = excerpt(/^const formatHz = \(hz\) => `\$\{hz\.toFixed\(2\)\} Hz`;$/gm, "modal Hz formatter");
  return { panel: panel[0], settings: settings[0], cancel: cancel[0], modalInit, modalValues, modalDisplay, modalReads, formatHz };
}

function renderOriginal(original, result, loaded, linked = false) {
  const { panel, settings } = original;
  // Inject only serialized fixture data. All stubs live in the VM, with no
  // linked imports, host objects, timers, RPC, or React effects.
  const input = JSON.stringify(JSON.stringify({ result, loaded }));
  const context = createContext(Object.create(null), {
    codeGeneration: { strings: false, wasm: false }, microtaskMode: "afterEvaluate",
  });
  const script = new Script([
    "const {result, loaded} = JSON.parse(" + input + ");",
    "const jsx = (type, props) => ({type, props});",
    'const SP_JSX = {jsx, jsxs: jsx, Fragment: "fragment"};',
    'const DFL = {PanelSection: "section"};',
    'const ConfigSection = "opaque ConfigSection", ButtonRow = "button-row";',
    'const ToggleRow = "toggle-row", SliderEdit = "slider-edit";',
    'const config = {cpuDeviceClass:"synthetic"}, deviceState = {unmodelled:true};',
    "const t = key => key, hasExperimentalConfig = () => false;",
    'const PanelCalibrationModal = Symbol("opaque original modal");',
    'let modalCount = 0;',
    ...(linked ? [
      // The archive modal node can only enter this synthetic mount through
      // showArmadaModal below. No external object/function crosses into VM.
      'const readMethods = [], deferredReads = [];',
      'const call = (name, ...args) => {',
      '  if (!["get_panel_calibration", "get_panel_rate"].includes(name) || args.length)',
      '    throw new Error("only reviewed no-arg panel reads in this harness");',
      '  readMethods.push(name);',
      '  return new Promise((resolve, reject) => deferredReads.push({ resolve, reject }));',
      '};',
      original.modalReads,
      'let modalSnapshot = null;',
      'function mountReadOnlyModal() {',
      '  let state = null, rate, busy = null;',
      '  const setState = value => { state = value; };',
      '  const setRate = value => { rate = value; };',
      '  const setBusy = value => { busy = value; };',
      '  const busyRef = { current:false }, closing = { current:false };',
      '  const pending = { current:Promise.resolve() }, openedWith = { current:undefined };',
      '  const toaster = { toast: () => { throw new Error("unexpected modal warning"); } };',
      original.formatHz,
      '  const SP_REACT = { useEffect(effect) { effect(); } };',
      original.modalInit,
      '  modalSnapshot = () => {',
      original.modalValues,
      original.modalDisplay,
      '    return { attr, live, measured, controlsDisabled, saveDisabled };',
      '  };',
      '}',
      'function settleRead(index, receipt) {',
      '  const slot = deferredReads[index];',
      '  if (!slot) throw new Error("unknown or duplicate receipt");',
      '  deferredReads[index] = null;',
      '  if (receipt.ok) slot.resolve(receipt.result);',
      '  else slot.reject(new Error("synthetic read failure"));',
      '}',
    ] : []),
    'const showArmadaModal = node => {',
    '  if (node?.type !== PanelCalibrationModal) throw new Error("unexpected modal route");',
    '  modalCount++;',
    ...(linked ? ['  mountReadOnlyModal();'] : []),
    '};',
    panel,
    // This is just the captured return expression, not a recreation of the
    // async Settings component. ConfigSection's internals were not archived.
    "function capturedReturn(hasDeviceConfig, downloads, saving) {",
    settings,
    "}",
    "(() => {",
    "  const section = capturedReturn(loaded, {enabled:false}, false).props.children[0];",
    "  if (section.type !== ConfigSection || section.props.config !== config ||",
    "      section.props.state !== deviceState || section.props.loaded !== loaded)",
    '    throw new Error("unexpected original ConfigSection input");',
    '  const observe = row => ({ row, modalRouted: modalCount === 1 });',
    '  if (!loaded) return observe("loaded-false:child-not-evaluated");',
    '  if (!result || typeof result !== "object" || Array.isArray(result))',
    '    return observe("no-device-object:child-not-evaluated");',
    // Ask exactly the original child callback what it builds for this object.
    "  const display = section.props.children(result).props.children[0];",
    '  if (!display) return observe("child-no-row");',
    "  const child = display.props.children;",
    '  if (display.type !== DFL.PanelSection || display.props.title !== "settings.display" ||',
    "      child.type !== PanelCalibration || child.props.supported !== result.panelCalibrationSupported)",
    '    throw new Error("unexpected original display gate");',
    "  const row = child.type(child.props);",
    '  if (row?.type !== ButtonRow || row.props.label !== "display.label" ||',
    '      typeof row.props.onClick !== "function") throw new Error("unexpected original row");',
    // Report the original truthiness bug, but do not simulate a click unless
    // this exact reply supplied a boolean true. The guards are QA, not product.
    '  const supported = Object.hasOwn(result, "panelCalibrationSupported") && result.panelCalibrationSupported === true;',
    '  if (supported) row.props.onClick();',
    '  if (modalCount !== Number(supported)) throw new Error("unexpected modal dispatch count");',
    '  return observe("child-builds-refresh-row");',
    "})();",
  ].join("\n"), { filename: "qa-dsh41-captured-components.vm.js" });
  const observation = script.runInContext(context, { timeout: 250 });
  return linked ? { observation, context } : observation;
}

function replayOriginalCancel(cancel, scenario) {
  // The original callback runs on in-memory state and mocked I/O only. The
  // rest of the modal, including mount, calibration and save, is not executed.
  const input = JSON.stringify(JSON.stringify(scenario));
  const context = createContext(Object.create(null), {
    codeGeneration: { strings: false, wasm: false }, microtaskMode: "afterEvaluate",
  });
  new Script([
    "const { baseline, live, reject } = JSON.parse(" + input + ");",
    "const openedWith = { current: baseline }, closing = { current: false };",
    "let resume, reads = 0, closed = 0;",
    "const pending = { current: new Promise(resolve => { resume = resolve; }) };",
    "const writes = [], warnings = [];",
    "const getPanelCalibration = async () => { reads++; return { live }; };",
    "const setPanel = async (name, value) => {",
    "  writes.push([name, value]);",
    '  if (name === reject) throw new Error("synthetic refusal");',
    "  live[name] = value;",
    "};",
    "const t = key => key;",
    "const toaster = { toast: msg => warnings.push(msg.body) };",
    "const closeModal = () => { closed++; };",
    cancel,
    "void cancel(); void cancel();",
    'if (reads || writes.length || closed) throw new Error("cancel ignored pending action");',
    "resume();",
  ].join("\n"), { filename: "qa-dsh41-captured-cancel.vm.js" }).runInContext(context, { timeout: 250 });
  return JSON.parse(new Script("JSON.stringify({ live, reads, writes, warnings, closed })")
    .runInContext(context, { timeout: 250 }));
}

function replayOriginalModal(original, scenario) {
  // Archive excerpts only: mount/read, derived display state and cancel.
  // No device/React imports. All callbacks live inside the VM, never in
  // the production host. Resolve status and rate independently to verify
  // that one response alone cannot enable the archived modal controls.
  const input = JSON.stringify(JSON.stringify(scenario));
  const context = createContext(Object.create(null), {
    codeGeneration: { strings: false, wasm: false }, microtaskMode: "afterEvaluate",
  });
  new Script([
    "const { status, rateReply, failRead, cancelRead } = JSON.parse(" + input + ");",
    "let state = null, rate, busy = null, closed = 0;",
    "const setState = value => { state = value; };",
    "const setRate = value => { rate = value; };",
    "const setBusy = value => { busy = value; };",
    "const busyRef = { current:false }, closing = { current:false };",
    "const pending = { current:Promise.resolve() }, openedWith = { current:undefined };",
    "const reads = [], writes = [], warnings = [];",
    "let resStatus, rejStatus, resRate, rejRate;",
    "const getPanelCalibration = () => {",
    '  reads.push("get_panel_calibration");',
    '  if (reads.length > 2) return cancelRead === "error"',
    '    ? Promise.reject(new Error("synthetic read failure")) : Promise.resolve(status);',
    "  return new Promise((resolve, reject) => { resStatus = resolve; rejStatus = reject; });",
    "};",
    "const getPanelRate = () => {",
    '  reads.push("get_panel_rate");',
    "  return new Promise((resolve, reject) => { resRate = resolve; rejRate = reject; });",
    "};",
    'const setPanel = async (name, value) => { writes.push([name, value]); };',
    "const closeModal = () => { closed++; };",
    "const t = key => key, formatHz = hz => hz.toFixed(2) + ' Hz';",
    "const toaster = { toast: msg => warnings.push(msg.body) };",
    "const SP_REACT = { useEffect(effect) { effect(); } };",
    original.modalInit,
    original.cancel,
    "function snapshot() {",
    original.modalValues,
    original.modalDisplay,
    "  return { attr, live, measured, controlsDisabled, saveDisabled };",
    "}",
    "const first = snapshot();",
    'if (failRead === "rate") rejRate(new Error("synthetic rate failure"));',
    "else resRate(rateReply);",
  ].join("\n"), { filename: "qa-dsh41-captured-modal.vm.js" }).runInContext(context, { timeout: 250 });
  new Script([
    "const afterRateOnly = snapshot();",
    'if (failRead === "status") rejStatus(new Error("synthetic status failure"));',
    "else resStatus(status);",
  ].join("\n")).runInContext(context, { timeout: 250 });
  new Script("const ready = snapshot(); void cancel();").runInContext(context, { timeout: 250 });
  const result = new Script("JSON.stringify({ first, afterRateOnly, ready, reads, writes, warnings, closed })")
    .runInContext(context, { timeout: 250 });
  return JSON.parse(result);
}

async function rendererReply(scenario, guard = false) {
  let fire;
  const sent = [];
  const rpc = requests(msg => sent.push(msg), {
    setTimeout(fn) { fire = fn; return 1; }, clearTimeout() { fire = undefined; },
  });
  if (guard) rpc.requireTypedArmadaPanelSupport();
  try {
    const promise = rpc.request(method, []).then(
      result => ({ status: "ok", result }),
      () => ({ status: scenario.timeout ? "timeout" : "error" }),
    );
    assert.deepEqual(sent, [{ type: "call", id: 1, method, args: [] }]);
    const id = sent[0].id;
    if (scenario.timeout) {
      // Wrong-ID data must not create a device object for a missing reply.
      rpc.reply({ id: id + 1, result: { panelCalibrationSupported: true } });
      fire();
      assert.deepEqual(sent.slice(1), [{ type: "cancel", id }]);
    } else {
      // Model the reviewed *generic* Rust hand-off only. Loader's already
      // unwrapped value is serialized into runtime.rs's action/data envelope;
      // the JS requests parser below is production code, Rust is not running.
      const data = scenario.error ? { id, error: "synthetic failure" } : { id, result: scenario.result };
      const wire = JSON.parse(JSON.stringify({ action: "reply", data }));
      rpc.reply(wire.data);
    }
    return await promise;
  } finally {
    rpc.dispose();
  }
}

// Link the archived row's actual onClick to its archived read-only mount,
// then use one production requests.js instance for the natural config
// getter and both modal getters. Only serialized synthetic receipts cross
// the VM boundary; no Loader, UI process or real display API is contacted.
async function replayLinkedReadOnlyChain(original, scenario) {
  const sent = [];
  const timers = new Map();
  let timerSeq = 0;
  const rpc = requests(message => sent.push(message), {
    setTimeout(fn) { timers.set(++timerSeq, fn); return timerSeq; },
    clearTimeout(id) { timers.delete(id); },
  });
  rpc.requireTypedArmadaPanelSupport();
  const receive = data => rpc.reply(JSON.parse(JSON.stringify({ action:"reply", data })).data);
  const call = name => rpc.request(name, []).then(result => ({ ok:true, result }), () => ({ ok:false }));
  try {
    const config = call(method);
    assert.deepEqual(sent, [{ type:"call", id:1, method, args:[] }], scenario.name);
    receive(scenario.configError ? { id:1, error:"synthetic config failure" } : { id:1, result:scenario.config });
    const reply = await config;
    if (!reply.ok) {
      assert.equal(scenario.configError, true, scenario.name);
      assert.equal(sent.length, 1);
      assert.equal(timers.size, 0);
      return { case:scenario.name, modalRouted:false, requestCount:1, writeRequests:0, outcome:"config-error" };
    }
    const { observation, context } = renderOriginal(original, reply.result, scenario.loaded, true);
    const evalVM = body => new Script(body).runInContext(context, { timeout:250 });
    const get = expr => JSON.parse(evalVM("JSON.stringify(" + expr + ")"));
    if (!observation.modalRouted) {
      assert.equal(scenario.noModal, true, scenario.name);
      assert.deepEqual(get("readMethods"), []);
      assert.equal(sent.length, 1);
      assert.equal(timers.size, 0);
      return { case:scenario.name, modalRouted:false, requestCount:1, writeRequests:0, outcome:observation.row };
    }
    assert.notEqual(scenario.noModal, true, scenario.name);
    assert.equal(observation.row, "child-builds-refresh-row", scenario.name);
    const reads = get("readMethods");
    assert.deepEqual(reads, ["get_panel_calibration", "get_panel_rate"], scenario.name);
    const expected = [method, ...reads].map((name, i) => ({ type:"call", id:i+1, method:name, args:[] }));
    const pending = reads.map(call);
    assert.deepEqual(sent, expected, scenario.name);

    const snap = () => get("modalSnapshot()");
    const initial = { attr:null, live:null, measured:"display.measuring", controlsDisabled:true, saveDisabled:true };
    assert.deepEqual(snap(), initial, scenario.name);
    // Old config and unknown reply IDs must not settle either read.
    receive({ id:1, result:scenario.status });
    receive({ id:99, result:scenario.rate });
    assert.equal(timers.size, 2, scenario.name);
    assert.deepEqual(snap(), initial, scenario.name);

    const deliver = async index => {
      const receipt = await pending[index];
      evalVM("settleRead(" + index + ", JSON.parse(" + JSON.stringify(JSON.stringify(receipt)) + "))");
    };
    const readReply = index => receive(scenario.failRead === index
      ? { id:index+2, error:"synthetic read failure" }
      : { id:index+2, result:index === 0 ? scenario.status : scenario.rate });
    if (scenario.retire) {
      rpc.dispose();
      // Simulate late replies after retiring this exact view's queue.
      readReply(0); readReply(1);
      await deliver(0); await deliver(1);
    } else {
      const order = scenario.rateFirst ? [1, 0] : [0, 1];
      readReply(order[0]); await deliver(order[0]);
      if (scenario.failRead !== order[0]) assert.deepEqual(snap(), initial, scenario.name);
      readReply(order[1]); await deliver(order[1]);
    }
    const ready = snap();
    const unavailable = scenario.retire || scenario.failRead !== undefined || scenario.rate === null;
    assert.deepEqual(ready, unavailable
      ? { attr:null, live:null, measured:"display.unavailable", controlsDisabled:true, saveDisabled:true }
      : { attr:scenario.rate.attr, live:scenario.status.live[scenario.rate.attr],
          measured:scenario.rate.hz.toFixed(2)+" Hz", controlsDisabled:false, saveDisabled:false }, scenario.name);
    // Only three reads, even for retired/error scenarios. No Cancel callback
    // (archived Cancel can attempt writes), control activation, or setter.
    assert.deepEqual(sent, expected, scenario.name);
    assert.equal(timers.size, 0, scenario.name);
    return { case:scenario.name, modalRouted:true, requestCount:sent.length,
      attr:ready.attr, measured:ready.measured, writeRequests:0 };
  } finally {
    rpc.dispose();
  }
}

function support(result) {
  if (!result || typeof result !== "object" || Array.isArray(result)) return "no-object";
  if (!Object.hasOwn(result, "panelCalibrationSupported")) return "missing";
  const bit = result.panelCalibrationSupported;
  return typeof bit === "boolean" ? String(bit) : "wrong-type";
}

async function run(path) {
  const original = sourceSections(path);
  const yes = { panelCalibrationSupported: true };
  const trueRow = "child-builds-refresh-row", noRow = "child-no-row";
  // Do not take loader return values from a device or print fixture bodies.
  const preview = JSON.parse(readFileSync(new URL("./fixtures.json", import.meta.url), "utf8"));
  const cases = [
    { name: "boolean-true", result: yes, loaded: true, bit: "true", row: trueRow },
    { name: "boolean-false-preview", result: preview["Armada Control"][method], loaded: true, bit: "false", row: noRow },
    { name: "missing", result: {}, loaded: true, bit: "missing", row: noRow },
    { name: "wrapped-true-not-a-top-level-bit", result: { data: yes }, loaded: true, bit: "missing", row: noRow },
    { name: "truthy-string-false", result: { panelCalibrationSupported: "false" }, loaded: true, bit: "wrong-type", row: trueRow },
    { name: "falsy-number-zero", result: { panelCalibrationSupported: 0 }, loaded: true, bit: "wrong-type", row: noRow },
    { name: "no-device", result: null, loaded: true, bit: "no-object", row: "no-device-object:child-not-evaluated" },
    { name: "true-with-unloaded-section", result: yes, loaded: false, bit: "true", row: "loaded-false:child-not-evaluated" },
    { name: "explicit-error", error: true, status: "error" },
    { name: "missing-reply", timeout: true, status: "timeout" },
  ];
  const observations = [];
  for (const scenario of cases) {
    const reply = await rendererReply(scenario);
    assert.equal(reply.status, scenario.status ?? "ok", scenario.name);
    if (reply.status !== "ok") {
      observations.push({ case: scenario.name, reply: reply.status, row: "child-not-evaluated", modalRouted: false });
      continue;
    }
    assert.deepEqual(reply.result, scenario.result, scenario.name);
    const bit = support(reply.result);
    assert.equal(bit, scenario.bit, scenario.name);
    const outcome = renderOriginal(original, reply.result, scenario.loaded);
    assert.equal(outcome.row, scenario.row, scenario.name);
    assert.equal(outcome.modalRouted, scenario.name === "boolean-true", scenario.name);
    observations.push({ case: scenario.name, bit, ...outcome });
  }
  const guarded = [];
  for (const scenario of cases) {
    const reply = await rendererReply(scenario, true);
    assert.equal(reply.status, scenario.status ?? "ok", scenario.name);
    if (reply.status !== "ok") {
      guarded.push({ case: scenario.name, reply: reply.status, row: "child-not-evaluated", modalRouted: false });
      continue;
    }
    const expected = scenario.bit === "wrong-type" ? {} : scenario.result;
    assert.deepEqual(reply.result, expected, scenario.name);
    const outcome = renderOriginal(original, reply.result, scenario.loaded);
    assert.equal(outcome.row, scenario.bit === "wrong-type" ? noRow : scenario.row, scenario.name);
    assert.equal(outcome.modalRouted, scenario.name === "boolean-true", scenario.name);
    guarded.push({ case: scenario.name, bit: support(reply.result), ...outcome });
  }
  const baseline = { frame_len_60: 2006, frame_len_120: 56 };
  const cancelCases = [
    { name: "unchanged", live: { ...baseline }, writes: [] },
    { name: "restore-60", live: { ...baseline, frame_len_60: 2007 }, writes: [["frame_len_60", 2006]] },
    { name: "restore-120", live: { ...baseline, frame_len_120: 57 }, writes: [["frame_len_120", 56]] },
    { name: "restore-refused", live: { ...baseline, frame_len_120: 57 }, writes: [["frame_len_120", 56]], reject: "frame_len_120" },
  ];
  const cancellation = cancelCases.map(({ name, live, writes, reject }) => {
    const got = replayOriginalCancel(original.cancel, { baseline, live, reject });
    assert.deepEqual(got, {
      live: reject ? live : baseline, reads: 1, writes,
      warnings: reject ? ["display.errorRestore"] : [], closed: 1,
    }, name);
    const restored = Object.entries(baseline).every(([key, value]) => got.live[key] === value);
    return { case: name, simulatedRestoreWrites: got.writes.length, restored, closed: got.closed === 1 };
  });
  // The mode is independently supplied by the fixture, just like an
  // approved display UI switch must be observed independently in real QA.
  // The archived Modal only reads the current attr/Hz and does not switch.
  assert.equal(guarded.find(row => row.case === "boolean-true")?.modalRouted, true);
  const initStatus = { live: baseline, defaults: baseline };
  const modalCases = [
    { name:"active-60", rateReply:{ attr:"frame_len_60", hz:60.01 }, attr:"frame_len_60", measured:"60.01 Hz" },
    { name:"active-120", rateReply:{ attr:"frame_len_120", hz:120.08 }, attr:"frame_len_120", measured:"120.08 Hz" },
    { name:"no-rate", rateReply:null, attr:null, measured:"display.unavailable" },
    { name:"rate-read-error", failRead:"rate", attr:null, measured:"display.unavailable" },
    { name:"status-read-error", failRead:"status", rateReply:{ attr:"frame_len_60", hz:60.01 },
      attr:null, measured:"display.unavailable" },
    // The original cancel callback compares unknown readback against both
    // old values. Pin as a defect witness, not as safe rollback behavior.
    { name:"cancel-read-error-original-replays-values", rateReply:{ attr:"frame_len_120", hz:120.08 },
      attr:"frame_len_120", measured:"120.08 Hz", cancelRead:"error", unsafeCancel:true },
  ];
  const modalReadout = modalCases.map(scenario => {
    const got = replayOriginalModal(original, { ...scenario, status:initStatus });
    const initial = { attr:null, live:null, measured:"display.measuring", controlsDisabled:true, saveDisabled:true };
    assert.deepEqual(got.first, initial, scenario.name);
    if (scenario.failRead !== "rate") assert.deepEqual(got.afterRateOnly, initial, scenario.name);
    assert.deepEqual(got.reads, ["get_panel_calibration", "get_panel_rate", "get_panel_calibration"], scenario.name);
    assert.deepEqual(got.ready, {
      attr:scenario.attr, live:baseline[scenario.attr] ?? null, measured:scenario.measured,
      controlsDisabled:scenario.attr === null, saveDisabled:scenario.attr === null,
    }, scenario.name);
    assert.deepEqual(got.writes, scenario.unsafeCancel ? Object.entries(baseline) : [], scenario.name);
    assert.deepEqual(got.warnings, [], scenario.name);
    assert.equal(got.closed, 1, scenario.name);
    return { case:scenario.name, attr:got.ready.attr, measured:got.ready.measured,
      simulatedWrites:got.writes.length, observedSyntheticZeroWrites:!scenario.unsafeCancel && !scenario.failRead && scenario.attr !== null };
  });
  const linkedDefaults = { config:yes, loaded:true, status:{ ...initStatus, supported:true },
    rate:{ attr:"frame_len_60", hz:60.01 } };
  const linkedCases = [
    { name:"linked-active-60-status-first" },
    { name:"linked-active-120-rate-first", rateFirst:true, rate:{ attr:"frame_len_120", hz:120.08 } },
    { name:"linked-false", config:{ panelCalibrationSupported:false }, noModal:true },
    { name:"linked-missing", config:{}, noModal:true },
    { name:"linked-malformed", config:{ panelCalibrationSupported:"false" }, noModal:true },
    { name:"linked-unloaded", loaded:false, noModal:true },
    { name:"linked-config-error", configError:true, noModal:true },
    { name:"linked-status-error", rateFirst:true, failRead:0 },
    { name:"linked-rate-error", failRead:1 },
    { name:"linked-no-rate", rate:null },
    { name:"linked-retired-view", retire:true },
  ];
  const linkedReadOnly = [];
  for (const scenario of linkedCases) {
    linkedReadOnly.push(await replayLinkedReadOnlyChain(original, { ...linkedDefaults, ...scenario }));
  }
  console.log(JSON.stringify({ evidence: "archived-original-excerpts+synthetic-replies",
    archiveSha256: expectedSha, cases: observations, guardedCases: guarded,
    cancellation, modalReadout, linkedReadOnly, uiAcceptance: "BLOCKED" }, null, 2));
}

try {
  if (process.argv.length !== 3) throw new Error("usage");
  await run(process.argv[2]);
} catch {
  console.error("P02b.05 replay failed: supply the exact qa-dsh41 UI archive and run on Node.js 20+.");
  process.exitCode = 1;
}
