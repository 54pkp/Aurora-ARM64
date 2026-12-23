import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

// Use the uncoloured Rust file logger, not journal snippets or messages
// containing a copy of the trace target in arbitrary log payloads.
const logTag = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})\s+INFO\s+aurora::qa::p02b05:\s+/;
const event = /^get_device_config view=(\d+) gen=(\d+) id=(\d+) seq=(\d+) stage=(?:"([a-z]+)"|([a-z]+)) class=(?:"([a-z-]+)"|([a-z-]+))$/;
const positive = value => Number.isSafeInteger(value) && value > 0;
const support = ["true", "false", "missing", "wrong-type", "not-object"];
const classes = {
  request: ["legacy-noargs", "positional-noargs", "other"],
  loader: [...support, "error", "timeout"],
  host: ["error"],
  renderer: [...support, "error", "invalid", "timeout"],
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
  for (const line of log.split(/\r?\n/)) {
    const tag = logTag.exec(line);
    if (!tag) continue;
    const match = event.exec(line.slice(tag.index + tag[0].length).trimEnd());
    if (!match) return result("malformed-trace");
    const [view, gen, id, n] = match.slice(1, 5).map(Number);
    if (![view, gen, id, n].every(positive)) return result("malformed-trace");
    if (view !== key.view) continue;
    const stage = match[5] ?? match[6];
    const kind = match[7] ?? match[8];
    // Log seq is contiguous within a view. A duplicate, gap, or generation
    // reversal means we cannot safely associate data from this view.
    if (n !== ++seq || gen < generation || !Object.hasOwn(classes, stage) || !classes[stage].includes(kind)) {
      return result("ambiguous-view");
    }
    generation = gen;
    const current = attempts.get(id);
    if (stage === "request") {
      if (current) return result("ambiguous-view");
      attempts.set(id, { gen, requestSeq: n, form: kind });
    } else {
      if (!current || current.gen !== gen || current.renderer) return result("ambiguous-view");
      if (stage === "renderer") {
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
  if (!a || a.gen !== key.gen) return result("request-unobserved");
  const receipts = {
    request: a.form,
    loader: a.native === "loader" ? a.nativeClass : null,
    host: a.native === "host" ? a.nativeClass : null,
    renderer: a.renderer ?? null,
    settledSeq: a.renderSeq ?? null,
  };
  const found = finding => result(finding, receipts);
  if (a.form === "other") return found("wrong-request-form");
  if (a.native === "host") return found("host-error");
  if (a.native !== "loader") return found("loader-unobserved");
  if (!a.renderer) return found("renderer-unobserved");
  if (!support.includes(a.nativeClass) || !support.includes(a.renderer)) return found("reply-failure");
  if (a.nativeClass !== a.renderer) return found("support-divergence");
  if (a.renderer !== "true") return found("same-nontrue-support");

  if (!frame) return found("ui-unobserved");
  if (!same(frame, key) || !positive(frame.afterSeq) || frame.afterSeq < a.renderSeq ||
      frame.afterSeq > seq) return found("ui-frame-not-linked");
  for (const [id, b] of attempts) {
    if (id !== key.id && b.requestSeq <= frame.afterSeq &&
        (b.requestSeq > a.requestSeq || (b.gen === a.gen && (!b.renderSeq || b.renderSeq > a.requestSeq)))) {
      return found("ui-frame-not-linked");
    }
  }
  if (![frame.device, frame.hasDeviceConfig, frame.row].every(value => typeof value === "boolean")) {
    return found("ui-state-unobserved");
  }
  if (!frame.device || !frame.hasDeviceConfig) return found(frame.row ? "row-vs-gate-conflict" : "ui-gate-closed");
  return found(frame.row ? "row-observed" : "inspect-row-render");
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
