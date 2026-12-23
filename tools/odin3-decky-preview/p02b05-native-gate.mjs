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
  return { panel: panel[0], settings: settings[0], cancel: cancel[0] };
}

function renderOriginal({ panel, settings }, result, loaded) {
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
    'const showArmadaModal = node => {',
    '  if (node?.type !== PanelCalibrationModal) throw new Error("unexpected modal route");',
    '  modalCount++;',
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
  return script.runInContext(context, { timeout: 250 });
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
  console.log(JSON.stringify({ evidence: "archived-original-excerpts+synthetic-replies",
    archiveSha256: expectedSha, cases: observations, guardedCases: guarded,
    cancellation, uiAcceptance: "BLOCKED" }, null, 2));
}

try {
  if (process.argv.length !== 3) throw new Error("usage");
  await run(process.argv[2]);
} catch {
  console.error("P02b.05 replay failed: supply the exact qa-dsh41 UI archive and run on Node.js 20+.");
  process.exitCode = 1;
}
