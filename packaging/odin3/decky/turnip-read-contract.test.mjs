// Offline policy specimen only. No host import, request dispatch, or export.
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";

const SOURCE = "LSFG-VK + SGSR";
const TARGET = "Armada Control";
const ACTION = "read-turnip-selector";
const MAX_REVIEW_MS = 30_000;
const SCOPE = ["source", "target", "sourceInstance", "targetInstance", "configRevision", "account", "appid", "view", "generation"];
const opaque = value => typeof value === "string" && value.length > 0 && value.trim() === value;
const tick = value => Number.isSafeInteger(value) && value >= 0;

// Inputs "live" and "review" represent trusted host/native fixtures, never
// bridge payloads. A match is not a grant; this has no lifecycle or side effects.
function matchesReviewedRead({live, request, review, nowMs}) {
  if (live?.source !== SOURCE || live.target !== TARGET
      || !["sourceInstance", "targetInstance", "configRevision", "account", "view"].every(key => opaque(live[key]))
      || !Number.isInteger(live.appid) || live.appid < 1 || live.appid > 0xffffffff
      || !tick(live.generation) || live.generation === 0) return false;

  if (!request || Object.keys(request).length !== 3
      || !["method", "legacy", "args"].every(key => Object.hasOwn(request, key))
      || request.method !== "patch_tweaks" || request.legacy !== false
      || !Array.isArray(request.args) || request.args.length !== 1
      || !Array.isArray(request.args[0]) || request.args[0].length !== 0) return false;

  if (review?.kind !== "native-once" || review.action !== ACTION || review.unused !== true
      || !SCOPE.every(key => review.scope?.[key] === live[key])) return false;

  const {issuedMs, expiresMs} = review;
  return tick(nowMs) && tick(issuedMs) && tick(expiresMs)
    && expiresMs - issuedMs <= MAX_REVIEW_MS && issuedMs <= nowMs && nowMs < expiresMs;
}

const live = Object.freeze({
  source: SOURCE, target: TARGET, sourceInstance: "fixture-source", targetInstance: "fixture-target",
  configRevision: "fixture-overlay-pair-v1", account: "fixture-account", appid: 42, view: "fixture-view", generation: 1,
});
const request = Object.freeze({method: "patch_tweaks", legacy: false, args: Object.freeze([Object.freeze([])])});
const review = Object.freeze({
  kind: "native-once", action: ACTION, unused: true,
  scope: Object.freeze({...live}), issuedMs: 100, expiresMs: 1_100,
});
const check = (overrides = {}) => matchesReviewedRead({live, request, review, nowMs: 200, ...overrides});

test("exact empty-ops read matches only inside the synthetic review window", () => {
  assert.equal(check(), true);
  assert.equal(check({nowMs: review.issuedMs}), true);
  assert.equal(check({nowMs: review.expiresMs - 1}), true);
});

test("default denial: no review, non-native trust, wrong action or used review", () => {
  assert.equal(check({review: null}), false);
  for (const change of [
    {kind: "session-trust"}, {kind: "remember"}, {kind: "deny"},
    {action: "write-turnip-selector"}, {unused: false}, {unused: undefined}, {scope: null},
  ]) assert.equal(check({review: {...review, ...change}}), false);
});

test("only the exact source and target plugin roles may be reviewed", () => {
  for (const scope of [
    {...live, source: TARGET}, {...live, target: SOURCE},
    {...live, source: "lsfg-vk + sgsr"}, {...live, target: "Other Plugin"},
  ]) assert.equal(check({live: scope, review: {...review, scope}}), false);
});

test("deny write operands, other methods, legacy and self-declared request scope", () => {
  for (const change of [
    {args: [[{}]]}, {args: [[], []]}, {args: []}, {args: [null]}, {args: "[]"},
    {method: "get_initial_config"}, {legacy: true}, {legacy: undefined},
    {appid: 42}, {account: live.account}, {view: live.view},
  ]) assert.equal(check({request: {...request, ...change}}), false, JSON.stringify(change));
});

test("fresh host snapshot must still match the reviewed account, game and view", () => {
  for (const change of [{account: "other"}, {appid: 43}, {view: "other"}, {generation: 2}]) {
    assert.equal(check({live: {...live, ...change}}), false);
  }
});

test("a replaced source, target or config revision cannot inherit the old review", () => {
  for (const key of ["sourceInstance", "targetInstance", "configRevision"]) {
    assert.equal(check({live: {...live, [key]: "replacement"}}), false);
  }
});

test("missing or invalid live scope cannot be approved, even if it matches the fixture", () => {
  for (const change of [
    {account: ""}, {view: null}, {sourceInstance: ""}, {targetInstance: undefined},
    {configRevision: undefined}, {configRevision: " "},
    {appid: 0}, {appid: -1}, {appid: "42"}, {appid: 0x100000000}, {generation: 0},
  ]) {
    const scope = {...live, ...change};
    assert.equal(check({live: scope, review: {...review, scope}}), false);
  }
});

test("deny expiry boundary, future grants, malformed ticks and overlong TTL", () => {
  for (const nowMs of [99, 1_100, 1_101, "200", NaN, Infinity]) assert.equal(check({nowMs}), false);
  for (const change of [
    {issuedMs: -1}, {expiresMs: 100}, {expiresMs: 99}, {expiresMs: "1100"},
    {expiresMs: review.issuedMs + MAX_REVIEW_MS + 1},
  ]) assert.equal(check({review: {...review, ...change}}), false);
});


// Test-only lifecycle trace. The injected clock, scope, native receipt and
// selector result are synthetic. No renderer bridge, storage or transport.
function simulateOneShot(nativeReview, samples, prepareFixture) {
  let unused = nativeReview;
  let cancelled = false;
  return {
    cancel() {
      cancelled = true;
      unused = null;
    },
    async read(intent) {
      const before = samples();
      const receipt = unused;
      if (before.open !== true
          || !matchesReviewedRead({live: before.live, request: intent, review: receipt, nowMs: before.nowMs})) {
        return undefined;
      }
      // Take once before preflight, but do not read content based on the
      // host snapshot alone. The provider binds the actual prepared inputs.
      unused = null;
      const appid = receipt.scope.appid;
      const matches = seen => seen?.appid === appid
        && seen.targetInstance === receipt.scope.targetInstance
        && seen.configRevision === receipt.scope.configRevision;
      const current = (sample, minTick) => !cancelled && sample.open === true
        && sample.nowMs >= minTick
        && matchesReviewedRead({live: sample.live, request: intent, review: receipt, nowMs: sample.nowMs});
      let result, atRead;
      try {
        const prepared = prepareFixture(appid);
        atRead = samples();
        if (!matches(prepared?.observedBefore) || typeof prepared.read !== "function"
            || !current(atRead, before.nowMs)) return undefined;
        result = await prepared.read();
      } catch {
        // Failed/cancelled requests never restore a consumed receipt.
        return undefined;
      }
      const after = samples();
      if (!current(after, atRead.nowMs) || !matches(result?.observedAfter)) return undefined;
      const projected = result.selector;
      // Typed specimen only; not an alternative production projector.
      if (!projected || Object.keys(projected).length !== 3 || !Object.hasOwn(projected, "appid")
          || !Object.hasOwn(projected, "mode") || !Object.hasOwn(projected, "enabled")
          || projected.appid !== appid || !["auto", "sysmem", "gmem"].includes(projected.mode)
          || typeof projected.enabled !== "boolean") return undefined;
      return {appid, mode: projected.mode, enabled: projected.enabled};
    },
  };
}

const selector = Object.freeze({appid: live.appid, mode: "gmem", enabled: true});
const observed = Object.freeze({appid: live.appid, targetInstance: live.targetInstance, configRevision: live.configRevision});
const readback = Object.freeze({observedBefore: observed, observedAfter: observed, selector});
function trace({receipt = review, snapshot = {}, result = readback, duringPrepare = {}} = {}) {
  let current = {open: true, live, nowMs: 200, ...snapshot};
  let finish;
  const preflights = [], reads = [];
  const recent = simulateOneShot(receipt, () => current, appid => {
    preflights.push(appid);
    current = {...current, ...duringPrepare};
    return {
      observedBefore: result?.observedBefore,
      read() {
        reads.push(appid);
        return new Promise(resolve => { finish = resolve; });
      },
    };
  });
  return {
    ...recent, preflights, reads,
    change: fields => { current = {...current, ...fields}; },
    finish: () => finish?.(result),
  };
}

test("missing native approval, unverified instances or closed view schedule zero reads", async () => {
  for (const f of [
    trace({receipt: null}),
    trace({receipt: {...review, kind: "session-trust"}}),
    trace({snapshot: {live: {...live, targetInstance: ""}}}),
    trace({snapshot: {live: {...live, sourceInstance: "replaced"}}}),
    trace({snapshot: {live: {...live, configRevision: undefined}}}),
    trace({snapshot: {live: {...live, configRevision: "v2"}}}),
    trace({snapshot: {open: false}}),
    trace({snapshot: {nowMs: review.expiresMs}}),
  ]) {
    assert.equal(await f.read(request), undefined);
    assert.deepEqual(f.preflights, []);
    assert.deepEqual(f.reads, []);
  }
});

test("one native receipt schedules one current-game fixture read even during a replay race", async () => {
  const f = trace();
  assert.equal(await f.read({...request, args: [[{remove: true}]]}), undefined);
  assert.deepEqual(f.reads, []);
  const first = f.read(request);
  assert.equal(await f.read(request), undefined);
  assert.deepEqual(f.reads, [live.appid]);
  f.finish();
  assert.deepEqual(await first, selector);
  assert.equal(await f.read(request), undefined);
  assert.deepEqual(f.reads, [live.appid]);
});

test("drop in-flight receipt on cancel, expiry, rollback of clock or view close", async () => {
  for (const change of [
    f => f.cancel(), f => f.change({nowMs: review.expiresMs}),
    f => f.change({nowMs: 199}), f => f.change({open: false}),
  ]) {
    const f = trace();
    const pending = f.read(request);
    change(f);
    f.finish();
    assert.equal(await pending, undefined);
    assert.equal(await f.read(request), undefined);
    assert.deepEqual(f.reads, [live.appid]);
  }
});

test("never reply into another account/game/view/instance or after the context returns", async () => {
  for (const change of [
    {account: "other"}, {appid: 43}, {view: "other"}, {generation: 3},
    {sourceInstance: "replacement-source"}, {targetInstance: "replacement-target"}, {configRevision: "v2"},
  ]) {
    const f = trace();
    const pending = f.read(request);
    if (change.generation === 3) f.change({live: {...live, appid: 43, generation: 2}});
    f.change({live: {...live, ...change}});
    f.finish();
    assert.equal(await pending, undefined);
    assert.deepEqual(f.reads, [live.appid]);
  }
});

test("wrong-game, raw, invalid or unavailable selector replies never leave the fixture", async () => {
  for (const result of [
    {...selector, appid: 43}, {...selector, env: {}}, {...selector, mode: "ambiguous"},
    {...selector, enabled: "true"}, null,
  ]) {
    const f = trace({result: {...readback, selector: result}});
    const pending = f.read(request);
    f.finish();
    assert.equal(await pending, undefined);
    assert.equal(await f.read(request), undefined);
    assert.deepEqual(f.reads, [live.appid]);
  }
});

test("wrong prepared inputs deny content reads, and late mismatches deny replies", async () => {
  for (const edge of ["observedBefore", "observedAfter"]) {
    for (const seen of [
      undefined, {...observed, appid: 43}, {...observed, targetInstance: "other"},
      {...observed, configRevision: undefined}, {...observed, configRevision: "v2"},
    ]) {
      const f = trace({result: {...readback, [edge]: seen}});
      const pending = f.read(request);
      f.finish();
      assert.equal(await pending, undefined, edge);
      assert.equal(await f.read(request), undefined, edge);
      assert.deepEqual(f.preflights, [live.appid]);
      assert.deepEqual(f.reads, edge === "observedBefore" ? [] : [live.appid]);
    }
  }
});

test("expiry or context change during preflight allows zero content reads", async () => {
  for (const duringPrepare of [
    {nowMs: review.expiresMs}, {nowMs: 199}, {open: false},
    {live: {...live, account: "another"}}, {live: {...live, generation: 2}},
    {live: {...live, configRevision: "changed"}},
  ]) {
    const f = trace({duringPrepare});
    const pending = f.read(request);
    f.finish();
    assert.equal(await pending, undefined);
    assert.equal(await f.read(request), undefined);
    assert.deepEqual(f.preflights, [live.appid]);
    assert.deepEqual(f.reads, []);
  }
});

test("failed fixture read cannot restore or replay the native receipt", async () => {
  let calls = 0;
  const f = simulateOneShot(review, () => ({open: true, live, nowMs: 200}), () => ({
    observedBefore: observed,
    async read() {
      calls += 1;
      throw new Error("fixture unavailable");
    },
  }));
  assert.equal(await f.read(request), undefined);
  assert.equal(await f.read(request), undefined);
  assert.equal(calls, 1);
});


test("production ingress stays hard-disabled and reserved attempts stop before Loader", () => {
  const base = "../../../apps/desktop/src/bigpicture/quick_access/decky/host/";
  const runtime = readFileSync(new URL(base + "runtime.rs", import.meta.url), "utf8");
  const gate = readFileSync(new URL(base + "runtime/turnip_read_ingress.rs", import.meta.url), "utf8");
  assert.match(gate, /const RESERVE_TURNIP_READ_FOR_REVIEW: bool = false;/);
  assert.match(runtime, /mod turnip_read_ingress;/);
  const start = runtime.indexOf('if method == "call_plugin_method" {');
  const normalize = runtime.indexOf('let Some(obj) = msg["args"].as_object()', start);
  const genericRpc = runtime.indexOf('rpc(s, req, Approval::Allow, plugin, &info)', start);
  const reserve = runtime.indexOf('turnip_read_ingress::ingress(allow_all, plugin_name, &msg["args"], &fence)', start);
  assert.ok(start >= 0 && start < reserve && reserve < normalize && normalize < genericRpc);
  assert.match(runtime.slice(reserve, normalize), /Ingress::Unchanged => \{\},\s+turnip_read_ingress::Ingress::Denied\s+\| turnip_read_ingress::Ingress::AwaitingVerifiedNativeProof => \{\s+reply\(write, id, Err\(t!\("Permission denied"\)\)\)\.await\?;\s+continue;/);
});

test("native Turnip proof broker stays test-only and the reservation exposes no data", () => {
  const base = "../../../apps/desktop/src/bigpicture/quick_access/decky/host/";
  const runtime = readFileSync(new URL(base + "runtime.rs", import.meta.url), "utf8");
  const gate = readFileSync(new URL(base + "runtime/turnip_read_ingress.rs", import.meta.url), "utf8");
  assert.match(runtime, /^#\[cfg\(test\)\]\r?\nmod turnip_read_opt_in;$/m);
  assert.equal((runtime.match(/\bturnip_read_opt_in\b/g) ?? []).length, 1);
  assert.doesNotMatch(gate, /\b(?:read_armada_selector|call_plugin|spawn_blocking|OptIn)\b/);
});

// Wire-shape specimen for the finite typed observation. This is not a
// native identity provider, ingress, approval, effective-mode resolver, or
// transport. It never accesses configuration other than these fixtures.
function typedProjectionFixture(appid, projection) {
  const exact = (obj, keys) => !!obj && typeof obj === "object" && !Array.isArray(obj)
    && Object.keys(obj).length === keys.length && keys.every(k => Object.hasOwn(obj, k));
  const leaf = env => {
    if (exact(env, [])) return "missing";
    if (!exact(env, ["TU_DEBUG"])) return undefined;
    const v = env.TU_DEBUG;
    if (v === null) return "null";
    if (v === "") return "empty";
    return v === "sysmem" || v === "gmem" ? v : undefined;
  };
  if (!exact(projection, ["read_only", "selector_only", "tweaks"])
      || projection.read_only !== true || projection.selector_only !== true
      || !exact(projection.tweaks, ["global", "games"])
      || !exact(projection.tweaks.global, ["env"])) return undefined;
  const global = leaf(projection.tweaks.global.env);
  const games = projection.tweaks.games;
  if (global === undefined) return undefined;
  if (exact(games, [])) return {appid, global, game: null};
  if (!exact(games, [String(appid)])) return undefined;
  const row = games[String(appid)];
  if (!exact(row, ["enabled", "env"]) || typeof row.enabled !== "boolean") return undefined;
  const mode = leaf(row.env);
  if (mode === undefined) return undefined;
  return {appid, global, game: {enabled: row.enabled, leaf: mode}};
}

test("typed selector specimen distinguishes missing, null and empty; rejects leakage and other games", () => {
  const wire = (env, games = {}) => ({read_only: true, selector_only: true, tweaks: {global: {env}, games}});
  for (const [env, global] of [
    [{}, "missing"], [{TU_DEBUG: null}, "null"], [{TU_DEBUG: ""}, "empty"],
    [{TU_DEBUG: "sysmem"}, "sysmem"], [{TU_DEBUG: "gmem"}, "gmem"],
  ]) {
    assert.deepEqual(typedProjectionFixture(42, wire(env)), {appid: 42, global, game: null});
  }
  assert.deepEqual(typedProjectionFixture(42, wire({}, {"42": {enabled: false, env: {TU_DEBUG: null}}})),
    {appid: 42, global: "missing", game: {enabled: false, leaf: "null"}});
  for (const invalid of [
    {...wire({}), proof: "private"}, {...wire({}), read_only: false},
    wire({OTHER: "private"}), wire({TU_DEBUG: "gmem", OTHER: "private"}),
    wire({TU_DEBUG: "ambiguous"}), wire({TU_DEBUG: ["gmem"]}),
    wire({}, {"43": {enabled: true, env: {}}}),
    wire({}, {"42": {enabled: "true", env: {}}}),
    wire({}, {"42": {enabled: true, env: {}, extra: "private"}}),
  ]) assert.equal(typedProjectionFixture(42, invalid), undefined);
});

test("native sheet and typed receipt remain fixture-only, explicit answer and readback proof are separate", () => {
  const base = "../../../apps/desktop/src/bigpicture/quick_access/decky/host/";
  const runtime = readFileSync(new URL(base + "runtime.rs", import.meta.url), "utf8");
  const gate = readFileSync(new URL(base + "runtime/turnip_read_ingress.rs", import.meta.url), "utf8");
  const broker = readFileSync(new URL(base + "runtime/turnip_read_opt_in.rs", import.meta.url), "utf8");
  assert.match(runtime, /^#\[cfg\(test\)\]\r?\nmod turnip_read_opt_in;$/m);
  assert.match(gate, /const RESERVE_TURNIP_READ_FOR_REVIEW: bool = false;/);
  assert.doesNotMatch(runtime + gate, /\b(?:open_native_review|accept_native_answer|NativeSheet|SelectorReceipt)\b/);
  assert.match(broker, /fn open_native_review\([\s\S]+?\) -> Option<NativeSheet>/);
  assert.match(broker, /fn accept_native_answer\(&mut self, answer: NativeAnswer,[\s\S]+?if expected != answer\.binding/);
  assert.match(broker, /fn deliver\([^\n]+Option<SelectorReceipt>/);
  assert.match(broker, /if before != review\.scope\.read \|\| after != before[\s\S]+?SelectorReceipt::from_projection\(before\.appid, &projected\)/);
  assert.doesNotMatch(broker, /#\[derive\([^\]]*(?:Serialize|Deserialize)|impl\s+(?:Serialize|Deserialize)\b/);
});

test("native attempt-local seal binds sheet and acquisition delivery without a production handle", () => {
  const base = "../../../apps/desktop/src/bigpicture/quick_access/decky/host/";
  const runtime = readFileSync(new URL(base + "runtime.rs", import.meta.url), "utf8");
  const gate = readFileSync(new URL(base + "runtime/turnip_read_ingress.rs", import.meta.url), "utf8");
  const broker = readFileSync(new URL(base + "runtime/turnip_read_opt_in.rs", import.meta.url), "utf8");
  assert.match(runtime, /^#\[cfg\(test\)\]\r?\nmod turnip_read_opt_in;$/m);
  assert.match(gate, /const RESERVE_TURNIP_READ_FOR_REVIEW: bool = false;/);
  assert.doesNotMatch(runtime + gate, /\b(?:AttemptSeal|NativeAnswer|AcquiredRead|SelectorReceipt)\b/);
  assert.match(broker, /struct AttemptSeal\(Arc<\(\)>\)/);
  assert.match(broker, /Arc::ptr_eq\(&self\.0, &other\.0\)/);
  assert.match(broker, /if expected != answer\.binding\s+\|\| !self\.1\.as_ref\(\)\.is_some_and\(\|seal\| seal\.matches\(&answer\.seal\)\)/);
  assert.match(broker, /Some\(AcquiredRead \{ key, seal, readback \}\)/);
  assert.match(broker, /if !self\.1\.as_ref\(\)\.is_some_and\(\|seal\| seal\.matches\(&acquired\.seal\)\)/);
  assert.match(broker, /fn cancel\(&mut self\) \{\s+self\.0 = Phase::Spent;\s+self\.1 = None;/);
  assert.match(broker, /fn turnip_native_sheet_and_readback_do_not_cross_attempts_on_equal_fixture_ids_and_ticks\(\)/);
});

test("fixture ingress reuses host classification and fence without linking the broker in production", () => {
  const base = "../../../apps/desktop/src/bigpicture/quick_access/decky/host/";
  const runtime = readFileSync(new URL(base + "runtime.rs", import.meta.url), "utf8");
  const gate = readFileSync(new URL(base + "runtime/turnip_read_ingress.rs", import.meta.url), "utf8");
  const broker = readFileSync(new URL(base + "runtime/turnip_read_opt_in.rs", import.meta.url), "utf8");
  assert.match(runtime, /^#\[cfg\(test\)\]\r?\nmod turnip_read_opt_in;$/m);
  assert.match(gate, /const RESERVE_TURNIP_READ_FOR_REVIEW: bool = false;/);
  assert.match(gate, /^#\[cfg\(test\)\]\r?\npub\(super\) fn ingress_for_review_fixture\(/m);
  assert.match(gate, /classify\(true, allow_all, source, envelope, fence\)/);
  assert.doesNotMatch(runtime, /\b(?:ingress_for_review_fixture|open_review_from_fixture_ingress)\b/);
  assert.match(broker, /ingress_for_review_fixture\(allow_all, source, envelope, fence\)[\s\S]+?broker\.open_native_review\(key, &observe_fixture_fence\(fence, proof\)/);
  assert.match(broker, /fence\.apply_page_transition\([\s\S]+?assert_ne!\(current\.context_gen, initial\.context_gen\)/);
});

test("the existing reviewed selector rejects incomplete or changed inputs before projecting", () => {
  const base = "../../../apps/desktop/src/bigpicture/quick_access/decky/host/";
  const runtime = readFileSync(new URL(base + "runtime.rs", import.meta.url), "utf8");
  const start = runtime.indexOf("fn read_armada_selector(appid:");
  const end = runtime.indexOf("fn armada_selector(appid:", start);
  assert.ok(start >= 0 && end > start);
  const reader = runtime.slice(start, end);
  const opened = reader.indexOf("same_armada_selector_file(&meta, &f.metadata().ok()?)");
  const read = reader.indexOf("take(LIMIT + 1).read_to_end(&mut buf)");
  const length = reader.indexOf("buf.len() as u64 != meta.len()", read);
  const descriptor = reader.indexOf("same_armada_selector_file(&meta, &f.metadata().ok()?)", read);
  const pathname = reader.indexOf("same_armada_selector_file(&meta, &path.symlink_metadata().ok()?)", read);
  const parse = reader.indexOf("serde_json::from_slice(&buf)");
  assert.ok(opened >= 0 && opened < read && read < length && length < descriptor
    && descriptor < pathname && pathname < parse);
  assert.match(reader.slice(length, parse), /return None;/);
  assert.doesNotMatch(reader, /call_plugin|create\(|write_all|set_len|set_modified/);
});
