import { test } from "node:test";
import assert from "node:assert/strict";
import { createCollections } from "./collections.js";

const scope = "synthetic-scope";
const game = { appid: 11, display_name: "Example" };
const first = { id: "9007199254740993", name: "Zulu", appids: [11] };
const second = { id: "0", name: "Alpha", appids: [] };
const snapshot = (collections = [first, second]) => ({
  accountScope: scope, apps: [game], collections,
});

function harness(t) {
  const calls = [];
  const record = (...args) => { calls.push(args); return true; };
  const bridge = {
    api: (_name, target) => target,
    failure: method => new Error(method),
    read: record, write: record, send: record, request: record,
  };
  const apps = { loaded: true, all: () => [game] };
  const adapter = createCollections(bridge, apps, scope);
  t.after(() => {
    adapter.dispose();
    assert.deepEqual(calls, [], "collection preview must stay local");
  });
  assert.equal("preview" in adapter.store, false);
  return adapter;
}

function assertRevoked(row) {
  assert.throws(() => row.id);
  assert.throws(() => row.displayName);
  assert.throws(() => row.apps.has(11));
}

test("private preview distinguishes unavailable from an authenticated empty shelf", t => {
  const api = harness(t);
  assert.throws(() => api.preview());
  api.update(snapshot([]));
  const empty = api.preview();
  assert.ok(Array.isArray(empty));
  assert.ok(Object.isFrozen(empty));
  assert.deepEqual(empty, []);
  assert.throws(() => empty.push(first));
  assert.equal(api.store.GetCollection("0"), undefined);
});

test("private preview preserves source order and exposes existing read-only rows", async t => {
  const api = harness(t);
  api.update(snapshot());
  const rows = api.preview();
  assert.ok(Array.isArray(rows));
  assert.ok(Object.isFrozen(rows));
  assert.deepEqual(rows.map(row => [row.id, row.displayName, row.bIsDynamic, row.apps.has(11)]), [
    ["9007199254740993", "Zulu", false, true],
    ["0", "Alpha", false, false],
  ]);
  assert.throws(() => rows.reverse());
  for (const row of rows) {
    assert.ok(Object.isFrozen(row));
    assert.ok(Object.isFrozen(row.apps));
    assert.equal(row.apps.has("11"), false);
    assert.equal(api.store.GetCollection(row.id).displayName, row.displayName);
    assert.equal(api.store.GetUserCollectionsByName(row.displayName)[0].id, row.id);
    assert.throws(() => row.AddApps([game]));
    await assert.rejects(row.Save());
  }
});

test("same-scope replacement and disposal revoke even matching IDs and saved membership handles", t => {
  const api = harness(t);
  api.update(snapshot());
  const [old] = api.preview();
  const oldApps = old.apps;
  const queried = api.store.GetCollection(first.id);
  api.update({ language: "french" });
  assert.equal(old.id, first.id);
  api.update(snapshot([{ ...first, name: "Changed", appids: [] }]));
  assertRevoked(old);
  assertRevoked(queried);
  assert.throws(() => oldApps.has(11));
  const [fresh] = api.preview();
  assert.equal(fresh.displayName, "Changed");
  assert.equal(fresh.apps.has(11), false);
  api.dispose();
  assertRevoked(fresh);
  assert.throws(() => api.preview());
  api.update(snapshot());
  assert.throws(() => api.preview());
});

const invalid = [
  ["missing scope", { apps: [game], collections: [first] }],
  ["missing apps", { accountScope: scope, collections: [first] }],
  ["missing collections", { accountScope: scope, apps: [game] }],
  ["different scope", { ...snapshot(), accountScope: "other-scope" }],
  ["null collections", snapshot(null)],
  ["private app", { ...snapshot(), apps: [{ ...game, private: true }] }],
];

for (const [reason, data] of invalid) {
  test("private preview rejects initial and replacement data with " + reason, t => {
    const initial = harness(t);
    initial.update(data);
    assert.throws(() => initial.preview());
    assert.equal(initial.account, undefined);
    const api = harness(t);
    api.update(snapshot());
    const [old] = api.preview();
    api.update(data);
    assert.throws(() => api.preview());
    assert.equal(api.account, undefined);
    assertRevoked(old);
    assert.throws(() => api.store.GetCollection(first.id));
  });
}

test("private preview filters malformed individual rows and empty-name apps without dropping valid shelves", t => {
  const api = harness(t);
  const inherited = ["id", "name", "appids"].map(field => {
    const row = { ...first };
    delete row[field];
    Object.setPrototypeOf(row, { [field]: first[field] });
    return row;
  });
  const longValidName = "A".repeat(128);
  const tooLongName = "B".repeat(129);
  api.update({
    accountScope: scope,
    apps: [game, { appid: 22, display_name: "   " }],
    collections: [
      first,
      { ...second, id: first.id }, // duplicate ID -> filtered
      { id: "bad-member", name: "Unavailable", appids: [99] }, // unavailable member -> filtered
      { id: "too-long", name: tooLongName, appids: [11] }, // >128 chars -> filtered
      { id: "long-ok", name: longValidName, appids: [11] }, // 128 chars -> kept
      ...inherited, // inherited fields -> filtered
      second,
    ],
  });
  const rows = api.preview();
  assert.deepEqual(rows.map(row => [row.id, row.displayName]), [
    [first.id, first.name],
    ["long-ok", longValidName],
    [second.id, second.name],
  ]);
});

test("private preview deduplicates whitespace/case-equivalent shelf names like Rust normalized_shelf_name", t => {
  const api = harness(t);
  api.update({
    accountScope: scope,
    apps: [game],
    collections: [
      { id: "1", name: "Graphics  API", appids: [11] },
      { id: "2", name: "graphics api", appids: [11] }, // duplicate after whitespace collapse + case-fold
      { id: "3", name: "Steam Deck", appids: [11] },
    ],
  });
  const rows = api.preview();
  assert.deepEqual(rows.map(row => [row.id, row.displayName]), [
    ["1", "Graphics  API"],
    ["3", "Steam Deck"],
  ]);
  assert.equal(api.store.GetUserCollectionsByName("  graphics   api ").length, 1);
  assert.equal(api.store.GetUserCollectionsByName("  graphics   api ")[0].id, "1");
});
