import {test} from "node:test";
import assert from "node:assert/strict";
import {contextsFor} from "./contexts.js";

test("K09 strict local bridge keeps UI navigation interactive while services stay read-only", () => {
  const bridge = Object.freeze({url: "ws://localhost:8887/", readOnly: true});
  const context = Object.freeze({
    name: "Wine Cellar", version: "0.1.7", readOnly: true, strictConsent: true, localBridge: bridge,
  });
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

test("Wave52 default local bridge does not force services readOnly:true", () => {
  const bridge = Object.freeze({url: "ws://localhost:8887/", readOnly: true});
  const context = Object.freeze({
    name: "Wine Cellar", version: "0.1.7", readOnly: false, strictConsent: false, localBridge: bridge,
  });
  const {ui, services} = contextsFor(context);
  assert.equal(ui, context, "native ui context is preserved without a JS-side lock");
  assert.equal(services, context, "native service context keeps the host's readOnly decision");
  assert.equal(ui.readOnly, false);
  assert.equal(services.readOnly, false, "default full-local-allow services are writable");
  assert.equal(services.localBridge, bridge, "K09 local-bridge capability is still advertised separately");
});

test("Wave52 default keeps a host-authored readOnly and legacy hosts stay fail-closed", () => {
  const bridge = Object.freeze({url: "ws://localhost:8887/", readOnly: true});
  const locked = {name: "Sample", readOnly: true, strictConsent: false, localBridge: bridge};
  const normal = contextsFor(locked);
  assert.equal(normal.ui, locked);
  assert.equal(normal.services, locked);
  assert.equal(normal.services.readOnly, true, "contextsFor never overrides a native readOnly=true");

  const legacy = {name: "Sample", readOnly: true, localBridge: bridge};
  const old = contextsFor(legacy);
  assert.equal(old.ui.readOnly, false);
  assert.equal(old.services.readOnly, true, "missing strictConsent keeps the old K09 split");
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

test("contextsFor preserves Wave 23 themeCss and plugins metadata without mutation", () => {
  const plugins = Object.freeze(["Alpha", "Beta"]);
  const bridge = Object.freeze({url: "ws://localhost:8887/", readOnly: true});
  const context = Object.freeze({
    name: "Sample",
    version: "1.0.0",
    readOnly: true,
    localBridge: bridge,
    plugins,
    themeCss: ":root{--decky-accent:#1a9fff;}",
  });
  const {ui, services} = contextsFor(context);
  assert.equal(ui.plugins, plugins);
  assert.equal(services.plugins, plugins);
  assert.equal(ui.themeCss, ":root{--decky-accent:#1a9fff;}");
  assert.equal(services.themeCss, ":root{--decky-accent:#1a9fff;}");
});
