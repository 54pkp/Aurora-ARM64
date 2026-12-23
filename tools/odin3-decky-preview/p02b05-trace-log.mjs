import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

// Use the uncoloured Rust file logger, not journal snippets or messages
// containing a copy of the trace target in arbitrary log payloads.
const logTag = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})\s+INFO\s+aurora::qa::p02b05:\s+/;
// The current Rust 2024 code emits generation=; older archives used gen=.
const event = /^get_device_config view=(\d+) (gen|generation)=(\d+) id=(\d+) seq=(\d+) stage=(?:"([a-z]+)"|([a-z]+)) class=(?:"([a-z-]+)"|([a-z-]+))$/;
const positive = value => Number.isSafeInteger(value) && value > 0;
const support = ["true", "false", "missing", "wrong-type", "not-object"];
// ArmadaQaTrace::request records at most 16 calls per native view; later
// requests invalidate its UI witness without advancing the log sequence.
const maxTrackedRequests = 16;
const classes = {
  request: ["legacy-noargs", "positional-noargs", "other"],
  loader: [...support, "error", "timeout"],
  host: ["error", "queue-capacity", "access-denied", "prior-denial", "review-unavailable"],
  renderer: [...support, "error", "invalid", "timeout"],
  ui: ["loaded-true", "loaded-false", "loaded-other", "panel-true", "panel-false",
    "panel-other", "row-built", "row-layout-present"],
};
const same = (a, b) => a?.view === b.view && a.gen === b.gen && a.id === b.id;

// Callers must supply one process log, from the start of the selected view.
// The numeric keys are process-local, not globally unique.
export function inspectPanelLog(log, key, frame) {
  if (!key || ![key.view, key.gen, key.id].every(positive)) return { finding: "invalid-key" };
  const result = (finding, evidence = {}) => ({ view: key.view, gen: key.gen, id: key.id, ...evidence, finding });
  const attempts = new Map();
  let seq = 0;
  let generation = 0;
  let generationField = null;
  let traceCapSeq = null;
  for (const line of log.split(/\r?\n/)) {
    const tag = logTag.exec(line);
    if (!tag) continue;
    const match = event.exec(line.slice(tag.index + tag[0].length).trimEnd());
    if (!match) return result("malformed-trace");
    const view = Number(match[1]);
    const generationName = match[2];
    const [gen, id, n] = match.slice(3, 6).map(Number);
    if (![view, gen, id, n].every(positive)) return result("malformed-trace");
    if (view !== key.view) continue;
    // A single process/view cannot change its statically named trace field.
    // Do not let backwards compatibility bless a splice of two builds.
    if (generationField !== null && generationField !== generationName) return result("ambiguous-view");
    generationField = generationName;
    const stage = match[6] ?? match[7];
    const kind = match[8] ?? match[9];
    // Log seq is contiguous within a view. A duplicate, gap, or generation
    // reversal means we cannot safely associate data from this view.
    if (n !== ++seq || gen < generation || !Object.hasOwn(classes, stage) || !classes[stage].includes(kind)) {
      return result("ambiguous-view");
    }
    generation = gen;
    const current = attempts.get(id);
    if (stage === "request") {
      if (current || attempts.size >= maxTrackedRequests) return result("ambiguous-view");
      attempts.set(id, { gen, requestSeq: n, form: kind });
      if (attempts.size === maxTrackedRequests) traceCapSeq = n;
    } else if (stage === "ui") {
      if (!current || current.gen !== gen || current.form === "other" ||
          current.native !== "loader" || current.nativeClass !== "true" || current.renderer !== "true") {
        return result("ambiguous-view");
      }
      for (const [otherId, other] of attempts) {
        if (otherId !== id && (other.requestSeq > current.requestSeq ||
            (other.gen === gen && (!other.renderSeq || other.renderSeq > current.requestSeq)))) {
          return result("ambiguous-view");
        }
      }
      const observed = current.ui ?? (current.ui = []);
      if (observed.includes(kind) ||
          (kind.startsWith("panel-") && !observed.includes("loaded-true")) ||
          (kind === "row-built" && !observed.includes("panel-true")) ||
          (kind === "row-layout-present" && !observed.includes("row-built"))) {
        return result("ambiguous-view");
      }
      observed.push(kind);
    } else {
      if (!current || current.gen !== gen || current.renderer) return result("ambiguous-view");
      if (stage === "renderer") {
        // Native trace accepts support categories only after a Loader value;
        // errors/timeouts can settle without a native result. Never combine
        // a terminal host rejection with a positive support hint.
        if (support.includes(kind) &&
            (current.native !== "loader" || !support.includes(current.nativeClass))) {
          return result("ambiguous-view");
        }
        current.renderer = kind;
        current.renderSeq = n;
      } else {
        if (current.native) return result("ambiguous-view");
        current.native = stage;
        current.nativeClass = kind;
      }
    }
  }
  const a = attempts.get(key.id);
  if (!a || a.gen !== key.gen) return result("request-unobserved", { nextCheck: "observe-natural-exact-request" });
  const receipts = {
    request: a.form,
    loader: a.native === "loader" ? a.nativeClass : null,
    host: a.native === "host" ? a.nativeClass : null,
    renderer: a.renderer ?? null,
    settledSeq: a.renderSeq ?? null,
    ...(a.ui ? { uiObservations: [...a.ui] } : {}),
  };
  const found = (finding, nextCheck) => result(finding, nextCheck ? { ...receipts, nextCheck } : receipts);
  // W52AD: recommend the earliest evidenced boundary to inspect; neither a
  // standalone helper nor an absent renderer event establishes a device cause.
  if (a.form === "other") return found("wrong-request-form", "observe-natural-exact-request");
  if (a.native === "host") return found("host-error", "verify-host-outcome");
  if (a.native !== "loader") return found("loader-unobserved", "collect-loader-receipt");
  const loaderSettled = support.includes(a.nativeClass);
  if (!a.renderer) return found("renderer-unobserved", loaderSettled ? "collect-renderer-receipt" : "verify-loader-outcome");
  if (!loaderSettled) return found("reply-failure", "verify-loader-outcome");
  if (!support.includes(a.renderer)) return found("reply-failure", "verify-renderer-settlement");
  if (a.nativeClass !== a.renderer) return found("support-divergence", "inspect-first-reply-divergence");
  if (a.renderer !== "true") {
    return found("same-nontrue-support", a.renderer === "false" ? "verify-same-call-helper" : "verify-exact-getter-shape");
  }

  const awaitFrame = finding => found(finding, "observe-independent-frame");

  if (!frame) {
    // Positive renderer hints, not physical-screen verification. In particular,
    // no event never means a row is absent; a different locale or code shape
    // may prevent observation. Keep the older independent-frame path intact.
    const ui = a.ui ?? [];
    if (ui.includes("row-layout-present")) return awaitFrame("row-layout-observed");
    if (ui.includes("row-built")) return awaitFrame("row-built-layout-unobserved");
    if (ui.includes("panel-true")) return awaitFrame("panel-gate-passed-row-unobserved");
    if (ui.includes("panel-false") || ui.includes("panel-other")) return awaitFrame("panel-prop-nontrue-observed");
    if (ui.includes("loaded-true")) return awaitFrame("config-loaded-panel-unobserved");
    if (ui.includes("loaded-false")) return awaitFrame("config-loaded-false-observed");
    if (ui.length) return awaitFrame("ui-state-unobserved");
    return awaitFrame("ui-unobserved");
  }
  if (!same(frame, key) || !positive(frame.afterSeq) || frame.afterSeq < a.renderSeq ||
      frame.afterSeq > seq) return awaitFrame("ui-frame-not-linked");
  // Once the cap is reached the native log cannot distinguish a frame
  // after the 16th receipt from one after an unlogged 17th request. Even
  // an unchanged view/generation/afterSeq is insufficient. Historical
  // receipts and frames before the cap still have their original meaning.
  if (traceCapSeq !== null && frame.afterSeq >= traceCapSeq) {
    return found("ui-frame-not-linked", "observe-fresh-view-before-trace-cap");
  }
  for (const [id, b] of attempts) {
    if (id !== key.id && b.requestSeq <= frame.afterSeq &&
        (b.requestSeq > a.requestSeq || (b.gen === a.gen && (!b.renderSeq || b.renderSeq > a.requestSeq)))) {
      return awaitFrame("ui-frame-not-linked");
    }
  }
  if (![frame.device, frame.hasDeviceConfig, frame.row].every(value => typeof value === "boolean")) {
    return awaitFrame("ui-state-unobserved");
  }
  if (!frame.device || !frame.hasDeviceConfig) {
    return frame.row ? awaitFrame("row-vs-gate-conflict") : found("ui-gate-closed", "inspect-stock-config-state");
  }
  return frame.row ? found("row-observed") : found("inspect-row-render", "inspect-stock-row-render-focus");
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  const [logPath, view, gen, id, framePath, ...extra] = process.argv.slice(2);
  if (!logPath || ![view, gen, id].every(value => /^[1-9]\d*$/.test(value ?? "") && positive(Number(value))) || extra.length) {
    console.error("Usage: node p02b05-trace-log.mjs <single-process-log> <view> <gen> <id> [independent-frame.json]");
    process.exitCode = 2;
  } else {
    try {
      const frame = framePath ? JSON.parse(readFileSync(framePath, "utf8")) : undefined;
      const diagnosis = inspectPanelLog(readFileSync(logPath, "utf8"), {
        view: Number(view), gen: Number(gen), id: Number(id),
      }, frame);
      console.log(JSON.stringify(diagnosis, null, 2));
    } catch {
      // Do not echo the file paths, malformed JSON, or raw log/observation.
      console.error("Could not read the log or independent frame observation.");
      process.exitCode = 2;
    }
  }
}
