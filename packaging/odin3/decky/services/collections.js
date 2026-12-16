import {appId} from "./bridge.js";

// Only a complete, account-bound projection may back the collection API.
// A shelf ID is an opaque string (including "0"), never a numeric owner ID.
function snapshot(data, scope) {
  if (typeof scope !== "string" || !/^[A-Za-z0-9_-]{1,128}$/.test(scope) || /^\d+$/.test(scope) ||
      !Object.hasOwn(data, "accountScope") || data.accountScope !== scope ||
      !Object.hasOwn(data, "apps") || !Object.hasOwn(data, "collections") || !Array.isArray(data.apps) ||
      !Array.isArray(data.collections) || data.collections.length > 64) return;
  const visible = new Set(), names = new Set(), records = new Map();
  for (const app of data.apps) {
    if (!app || !Object.hasOwn(app, "appid") || !Object.hasOwn(app, "display_name")) return;
    const id = app.appid;
    if (!Number.isInteger(id) || !appId(id) || visible.has(id) || app.hidden || app.private ||
        (app.app_type !== undefined && !Number.isInteger(app.app_type)) ||
        typeof app.display_name !== "string" || !app.display_name.trim()) return;
    visible.add(id);
  }
  for (const row of data.collections) {
    if (!row || !Object.hasOwn(row, "id") || !Object.hasOwn(row, "name") || !Object.hasOwn(row, "appids")) return;
    const {id, name, dynamic, appids} = row;
    if (typeof id !== "string" || !id || id.trim() !== id || /\p{Cc}/u.test(id) || records.has(id) ||
        typeof name !== "string" || !name || name.trim() !== name || /\p{Cc}/u.test(name) ||
        [...name].length > 40 || names.has(name.toLowerCase()) ||
        (dynamic !== undefined && dynamic !== false) || !Array.isArray(appids)) return;
    const members = new Set(appids);
    if (members.size !== appids.length) return;
    for (const value of members) if (!visible.has(value)) return;
    names.add(name.toLowerCase());
    records.set(id, {id, name, members});
  }
  return records;
}

export function createCollections(bridge, apps, scope, hasLogin = () => false) {
  let active = true, records;
  function ready() {
    if (!records) throw bridge.failure("collectionStore");
    return records;
  }

  function open({id, name, members}) {
    const source = records;
    function current() {
      if (source !== records) throw bridge.failure("collectionStore");
    }
    return Object.freeze({
      get id() { current(); return id; },
      get displayName() { current(); return name; },
      bIsDynamic: false,
      apps: Object.freeze({
        has(value) {
          current();
          return members.has(value);
        },
      }),
      AddApps() { throw bridge.failure("collectionStore.AddApps"); },
      async Save() { throw bridge.failure("collectionStore.Save"); },
    });
  }

  const store = bridge.api("collectionStore", {
    get allGamesCollection() {
      return (records || (scope === undefined && hasLogin())) && apps.loaded ? {allApps: apps.all()} : undefined;
    },
    GetCollection(id) {
      const row = ready().get(id);
      return row && open(row);
    },
    GetUserCollectionsByName(name) {
      return [...ready().values()].filter(row => row.name === name).map(open);
    },
    NewUnsavedCollection() { throw bridge.failure("collectionStore.NewUnsavedCollection"); },
  });

  return {
    store,
    // Local adapter only. Do not advertise a new SteamUI or Decky method.
    preview() { return Object.freeze([...ready().values()].map(open)); },
    get account() { return records ? scope : undefined; },
    update(data) {
      if (!active) return;
      if ("apps" in data || "collections" in data || "accountScope" in data) {
        records = undefined;
        records = snapshot(data, scope);
      }
    },
    dispose() { active = false; records = undefined; },
  };
}
