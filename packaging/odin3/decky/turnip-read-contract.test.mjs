// Offline policy specimen only. No host import, request dispatch, or export.
import assert from "node:assert/strict";
import {test} from "node:test";

const SOURCE = "LSFG-VK + SGSR";
const TARGET = "Armada Control";
const ACTION = "read-turnip-selector";
const MAX_REVIEW_MS = 30_000;
const SCOPE = ["source", "target", "sourceInstance", "targetInstance", "account", "appid", "view", "generation"];
const opaque = value => typeof value === "string" && value.length > 0 && value.trim() === value;
const tick = value => Number.isSafeInteger(value) && value >= 0;

// Inputs "live" and "review" represent trusted host/native fixtures, never
// bridge payloads. A match is not a grant; this has no lifecycle or side effects.
function matchesReviewedRead({live, request, review, nowMs}) {
  if (live?.source !== SOURCE || live.target !== TARGET
      || !["sourceInstance", "targetInstance", "account", "view"].every(key => opaque(live[key]))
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
  account: "fixture-account", appid: 42, view: "fixture-view", generation: 1,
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

test("a replaced source or target instance cannot inherit the old review", () => {
  for (const key of ["sourceInstance", "targetInstance"]) {
    assert.equal(check({live: {...live, [key]: "replacement"}}), false);
  }
});

test("missing or invalid live scope cannot be approved, even if it matches the fixture", () => {
  for (const change of [
    {account: ""}, {view: null}, {sourceInstance: ""}, {targetInstance: undefined},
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
