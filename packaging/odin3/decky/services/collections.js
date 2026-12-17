import {appId} from "./bridge.js";

const MAX_COLLECTION_NAME_LEN = 128;
const MAX_COLLECTIONS = 256;
const MAX_SYNC_APPIDS = 4096;

function validateCollectionName(raw) {
  if (typeof raw !== "string" || /\p{Cc}/u.test(raw)) return undefined;
  const trimmed = raw.trim();
  if (!trimmed || [...trimmed].length > MAX_COLLECTION_NAME_LEN) return undefined;
  return trimmed;
}

function extractAppId(entry) {
  if (entry && typeof entry === "object" && Object.hasOwn(entry, "appid")) {
    return appId(entry.appid);
  }
  return appId(entry);
}

// Only a complete, account-bound projection may back the collection API.
// Individual apps with empty display_name and malformed collection rows are
// skipped instead of discarding the entire collectionStore.
function snapshot(data, scope) {
  if (typeof scope !== "string" || !/^[A-Za-z0-9_-]{1,128}$/.test(scope) ||
      !Object.hasOwn(data, "accountScope") || data.accountScope !== scope ||
      !Object.hasOwn(data, "apps") || !Object.hasOwn(data, "collections") || !Array.isArray(data.apps) ||
      !Array.isArray(data.collections) || data.collections.length > MAX_COLLECTIONS) return;
  const visible = new Set(), names = new Set(), records = new Map();
  for (const app of data.apps) {
    if (!app || !Object.hasOwn(app, "appid") || !Object.hasOwn(app, "display_name")) return;
    const id = app.appid;
    if (!Number.isInteger(id) || !appId(id) || visible.has(id) || app.hidden || app.private ||
        (app.app_type !== undefined && !Number.isInteger(app.app_type)) ||
        typeof app.display_name !== "string") return;
    if (!app.display_name.trim()) continue;
    visible.add(id);
  }
  for (const row of data.collections) {
    if (!row || typeof row !== "object" ||
        !Object.hasOwn(row, "id") || !Object.hasOwn(row, "name") || !Object.hasOwn(row, "appids")) continue;
    const {id, name, dynamic, appids} = row;
    if (typeof id !== "string" || !id || id.trim() !== id || /\p{Cc}/u.test(id) || records.has(id) ||
        typeof name !== "string" || !name || name.trim() !== name || /\p{Cc}/u.test(name) ||
        [...name].length > MAX_COLLECTION_NAME_LEN || names.has(name.toLowerCase()) ||
        (dynamic !== undefined && dynamic !== false) || !Array.isArray(appids)) continue;
    const members = new Set(appids);
    if (members.size !== appids.length) continue;
    let validMembers = true;
    for (const value of members) {
      if (!Number.isInteger(value) || !visible.has(value)) {
        validMembers = false;
        break;
      }
    }
    if (!validMembers) continue;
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

  function canWrite() {
    return active && bridge.live !== false && bridge.readOnly !== true;
  }

  function open({id, name, members}, readOnlyRow = false) {
    const source = records;
    const staged = new Set();
    const removed = new Set();
    let currentId = id;
    let currentMembers = members;
    function current() {
      if (source !== records) throw bridge.failure("collectionStore");
    }
    return Object.freeze({
      get id() { current(); return currentId; },
      get displayName() { current(); return name; },
      bIsDynamic: false,
      apps: Object.freeze({
        has(value) {
          current();
          return !removed.has(value) && (currentMembers.has(value) || staged.has(value));
        },
      }),
      AddApps(additions) {
        current();
        if (readOnlyRow || !canWrite() || !Array.isArray(additions)) {
          throw bridge.failure("collectionStore.AddApps");
        }
        const validated = [];
        for (const item of additions) {
          const parsed = extractAppId(item);
          if (!parsed) throw bridge.failure("collectionStore.AddApps");
          validated.push(parsed);
        }
        const combined = new Set([...currentMembers, ...staged]);
        for (const idToDrop of removed) combined.delete(idToDrop);
        for (const parsed of validated) combined.add(parsed);
        if (combined.size > MAX_SYNC_APPIDS) {
          throw bridge.failure("collectionStore.AddApps");
        }
        for (const parsed of validated) {
          removed.delete(parsed);
          staged.add(parsed);
        }
      },
      RemoveApps(removals) {
        current();
        if (readOnlyRow || !canWrite() || !Array.isArray(removals)) {
          throw bridge.failure("collectionStore.RemoveApps");
        }
        const validated = [];
        for (const item of removals) {
          const parsed = extractAppId(item);
          if (!parsed) throw bridge.failure("collectionStore.RemoveApps");
          validated.push(parsed);
        }
        for (const parsed of validated) {
          staged.delete(parsed);
          removed.add(parsed);
        }
      },
      async Save() {
        current();
        const cleanName = validateCollectionName(name);
        if (readOnlyRow || !canWrite() || !cleanName) {
          throw bridge.failure("collectionStore.Save");
        }
        const appids = [...new Set([...currentMembers, ...staged])].filter(id => !removed.has(id));
        if (appids.length > MAX_SYNC_APPIDS) {
          throw bridge.failure("collectionStore.Save");
        }
        const res = await bridge.write(
          "collection_sync_local",
          {name: cleanName, appids},
          result =>
            result === true ||
            (!!result &&
              typeof result === "object" &&
              result.ok === true &&
              typeof result.id === "string" &&
              result.id.trim().length > 0),
        );
        current();
        if (res && typeof res === "object" && typeof res.id === "string") {
          currentId = res.id.trim();
        }
        currentMembers = new Set(appids);
        staged.clear();
        removed.clear();
        if (currentId !== undefined && records) {
          records.set(currentId, {id: currentId, name: cleanName, members: currentMembers});
        }
        return true;
      },
      async Delete() {
        current();
        const cleanName = validateCollectionName(name);
        if (readOnlyRow || !canWrite() || !cleanName) {
          throw bridge.failure("collectionStore.Delete");
        }
        await bridge.write(
          "collection_delete_local",
          {name: cleanName},
          result => result === true || (!!result && typeof result === "object" && result.ok === true),
        );
        current();
        if (currentId !== undefined && records) {
          records.delete(currentId);
        }
        staged.clear();
        removed.clear();
        currentMembers = new Set();
        return true;
      },
    });
  }

  const store = bridge.api("collectionStore", {
    get allGamesCollection() {
      return (records || (scope === undefined && hasLogin())) && apps.loaded ? {allApps: apps.all()} : undefined;
    },
    get userCollections() {
      return records ? Object.freeze([...records.values()].map(row => open(row))) : Object.freeze([]);
    },
    get allCollections() {
      return records ? Object.freeze([...records.values()].map(row => open(row))) : Object.freeze([]);
    },
    GetCollection(id) {
      const row = ready().get(id);
      return row && open(row);
    },
    GetUserCollectionsByName(name) {
      return [...ready().values()].filter(row => row.name === name).map(row => open(row));
    },
    NewUnsavedCollection(name, _filter, initialApps = []) {
      ready();
      const cleanName = validateCollectionName(name);
      if (!canWrite() || !cleanName) {
        throw bridge.failure("collectionStore.NewUnsavedCollection");
      }
      if (initialApps !== undefined && initialApps !== null && !Array.isArray(initialApps)) {
        throw bridge.failure("collectionStore.NewUnsavedCollection");
      }
      const members = new Set();
      if (Array.isArray(initialApps)) {
        for (const item of initialApps) {
          const parsed = extractAppId(item);
          if (!parsed) throw bridge.failure("collectionStore.NewUnsavedCollection");
          members.add(parsed);
          if (members.size > MAX_SYNC_APPIDS) {
            throw bridge.failure("collectionStore.NewUnsavedCollection");
          }
        }
      }
      return open({id: undefined, name: cleanName, members}, false);
    },
    async RemoveAppsFromCollection(name, removals) {
      ready();
      const cleanName = validateCollectionName(name);
      if (!canWrite() || !cleanName || !Array.isArray(removals) || removals.length === 0) {
        throw bridge.failure("collectionStore.RemoveAppsFromCollection");
      }
      const appids = [];
      for (const item of removals) {
        const parsed = extractAppId(item);
        if (!parsed) throw bridge.failure("collectionStore.RemoveAppsFromCollection");
        appids.push(parsed);
      }
      const res = await bridge.write(
        "collection_remove_apps",
        {name: cleanName, appids},
        result => result === true || (!!result && typeof result === "object" && result.ok === true),
      );
      if (records) {
        for (const row of records.values()) {
          if (row.name.toLowerCase() === cleanName.toLowerCase()) {
            for (const id of appids) row.members.delete(id);
          }
        }
      }
      return res;
    },
    async DeleteCollection(idOrName) {
      const map = ready();
      if (!canWrite() || typeof idOrName !== "string" || !idOrName.trim()) {
        throw bridge.failure("collectionStore.DeleteCollection");
      }
      const row = map.get(idOrName) ?? [...map.values()].find(r => r.name === idOrName);
      if (!row) throw bridge.failure("collectionStore.DeleteCollection");
      return open(row, false).Delete();
    },
  });

  return {
    store,
    // Local adapter only. Do not advertise a new SteamUI or Decky method.
    preview() { return Object.freeze([...ready().values()].map(row => open(row, true))); },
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
