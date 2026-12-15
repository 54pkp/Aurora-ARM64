import {test} from "node:test";
import assert from "node:assert/strict";
import {contextsFor} from "./contexts.js";

test("K09 local bridge keeps UI navigation interactive while services stay read-only", () => {
  const bridge = Object.freeze({url: "ws://localhost:8887/", readOnly: true});
  const context = Object.freeze({name: "Wine Cellar", version: "0.1.7", readOnly: true, localBridge: bridge});
  const {ui, services} = contextsFor(context);
  assert.equal(ui.readOnly, false, "components/ui/runtime must allow focus, pointer, tabs and popups");
  assert.equal(services.readOnly, true, "services/bridge must reject SteamUI writes, external links and restarts");
  assert.equal(ui.localBridge, bridge);
  assert.equal(ui.name, "Wine Cellar");
  assert.equal(services.name, "Wine Cellar");
  assert.equal(services.localBridge, bridge);
  assert.notEqual(ui, context);
  assert.notEqual(services, context);
  assert.ok(Object.isFrozen(ui) && Object.isFrozen(services));
});

test("NPU, ordinary plugins and missing context keep the existing single context", () => {
  for (const context of [
    {name: "Odin3 NPU Power", readOnly: true},
    {name: "Some Other Plugin", readOnly: false},
    {name: "Wine Cellar", readOnly: true},
    {},
  ]) {
    const {ui, services} = contextsFor(context);
    assert.equal(ui, context);
    assert.equal(services, context);
    assert.equal(ui.readOnly, context.readOnly);
  }
  const empty = contextsFor(undefined);
  assert.equal(empty.ui, undefined);
  assert.equal(empty.services, undefined);
});
