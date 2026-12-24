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

function normalizeCollectionName(name) {
  return name.trim().replace(/\s+/g, " ").toLowerCase();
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
  const seenApps = new Set(), visible = new Set(), names = new Set(), records = new Map();
  for (const app of data.apps) {
    if (!app || !Object.hasOwn(app, "appid") || !Object.hasOwn(app, "display_name")) return;
    const id = app.appid;
    if (!Number.isInteger(id) || !appId(id) || seenApps.has(id) || app.hidden || app.private ||
        (app.app_type !== undefined && !Number.isInteger(app.app_type)) ||
        typeof app.display_name !== "string") return;
    seenApps.add(id);
    if (!app.display_name.trim()) continue;
    visible.add(id);
  }
  for (const row of data.collections) {
    if (!row || typeof row !== "object" ||
        !Object.hasOwn(row, "id") || !Object.hasOwn(row, "name") || !Object.hasOwn(row, "appids")) continue;
    const {id, name, dynamic, appids} = row;
    const normalizedName = typeof name === "string" ? normalizeCollectionName(name) : "";
    if (typeof id !== "string" || !id || id.trim() !== id || /\p{Cc}/u.test(id) || records.has(id) ||
        typeof name !== "string" || !name || name.trim() !== name || /\p{Cc}/u.test(name) ||
        [...name].length > MAX_COLLECTION_NAME_LEN || !normalizedName || names.has(normalizedName) ||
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
    names.add(normalizedName);
    records.set(id, {id, name, members, disclosed: true});
  }
  return {records, visible};
}

export function createCollections(bridge, apps, scope, hasLogin = () => false) {
  let active = true, records, visible, nextProvisional = 0, cachedAllGames = null;
  const operations = new Map(), deleted = new Map();
  const allowedId = value => {
    const id = extractAppId(value);
    return id && visible?.has(id) ? id : undefined;
  };
  const keyFor = normalizeCollectionName;
  // Share only an identical, still-pending request for this projection. Never
  // convert a staged proposal/denial into a successful durable receipt.
  function submit(source, name, method, appids, validate) {
    if (source !== records || !canWrite()) throw bridge.failure("collectionStore");
    const key = keyFor(name);
    const signature = JSON.stringify([method, appids && [...appids].sort((a, b) => a - b)]);
    const other = operations.get(key);
    if (other) {
      if (other.source === source && other.signature === signature) return other.promise;
      throw bridge.failure("collectionStore");
    }
    const args = appids ? {name, appids} : {name};
    const promise = bridge.write(method, args, validate).then(result => {
      if (source !== records || !canWrite()) throw bridge.failure("collectionStore");
      return result;
    });
    const entry = {source, signature, promise};
    operations.set(key, entry);
    const finish = () => { if (operations.get(key) === entry) operations.delete(key); };
    promise.then(finish, finish);
    return promise;
  }
  function receipt(result, name, id, count, removal = false) {
    if (result === true) return id !== undefined || removal; // legacy explicit acknowledgement
    if (!result || typeof result !== "object" || result.ok !== true || result.saved === false ||
        result.requiresNativeReview === true || (result.name !== undefined && result.name !== name)) return false;
    if (result.id !== undefined && (typeof result.id !== "string" || !result.id.trim() ||
        result.id.trim() !== result.id || /\p{Cc}/u.test(result.id) || (id !== undefined && result.id !== id))) return false;
    if (count !== undefined && result.count !== undefined && result.count !== count) return false;
    if (removal) return result.deleted !== false || result.alreadyAbsent === true;
    return id !== undefined || typeof result.id === "string";
  }
  function ready() {
    if (!records) throw bridge.failure("collectionStore");
    return records;
  }

  function canWrite() {
    return active && bridge.live !== false && bridge.readOnly !== true;
  }

  function open({id, name, members}, readOnlyRow = false, provisionalId = undefined) {
    const source = records;
    const staged = new Set();
    const removed = new Set();
    let persisted = id !== undefined;
    let currentId = id ?? provisionalId;
    let currentMembers = members, edits = 0;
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
        if (readOnlyRow || !canWrite() || !Array.isArray(additions) || additions.length > MAX_SYNC_APPIDS * 2) {
          throw bridge.failure("collectionStore.AddApps");
        }
        const validated = [];
        for (const item of additions) {
          const parsed = allowedId(item);
          if (!parsed) throw bridge.failure("collectionStore.AddApps");
          validated.push(parsed);
        }
        const combined = new Set([...currentMembers, ...staged]);
        for (const idToDrop of removed) combined.delete(idToDrop);
        for (const parsed of validated) combined.add(parsed);
        if (combined.size > MAX_SYNC_APPIDS) {
          throw bridge.failure("collectionStore.AddApps");
        }
        edits++;
        for (const parsed of validated) {
          removed.delete(parsed);
          staged.add(parsed);
        }
      },
      RemoveApps(removals) {
        current();
        if (readOnlyRow || !canWrite() || !Array.isArray(removals) || removals.length > MAX_SYNC_APPIDS * 2) {
          throw bridge.failure("collectionStore.RemoveApps");
        }
        const validated = [];
        for (const item of removals) {
          const parsed = allowedId(item);
          if (!parsed) throw bridge.failure("collectionStore.RemoveApps");
          validated.push(parsed);
        }
        edits++;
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
        if (persisted && !source.has(currentId)) throw bridge.failure("collectionStore.Save");
        const key = keyFor(cleanName);
        const known = !persisted ? [...source.values()].find(row => keyFor(row.name) === key) : source.get(currentId);
        // A complete host snapshot can prove this is already the desired
        // shelf. A prior staged/local optimistic projection cannot.
        if (!operations.has(key) && known?.disclosed && known.members.size === appids.length &&
            appids.every(value => known.members.has(value))) {
          currentId = known.id; persisted = true; currentMembers = known.members; staged.clear(); removed.clear();
          return true;
        }
        const revision = edits;
        const expectedId = persisted ? currentId : undefined;
        const res = await submit(source, cleanName, "collection_sync_local", appids, result => {
          if (!receipt(result, cleanName, expectedId, appids.length)) return false;
          const target = source.get(result?.id ?? expectedId);
          return !target || keyFor(target.name) === key;
        });
        current();
        if (res && typeof res === "object" && typeof res.id === "string") {
          currentId = res.id;
          persisted = true;
        }
        currentMembers = new Set(appids);
        // Do not drop edits made while confirmation was open.
        if (edits === revision) { staged.clear(); removed.clear(); }
        deleted.delete(keyFor(cleanName));
        if (persisted && currentId !== undefined && records) {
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
        if (!persisted || currentId === undefined) throw bridge.failure("collectionStore.Delete");
        const key = keyFor(cleanName);
        if (!source.has(currentId)) {
          if (deleted.get(key)?.id === currentId) return true;
          throw bridge.failure("collectionStore.Delete");
        }
        await submit(source, cleanName, "collection_delete_local", undefined,
          result => receipt(result, cleanName, currentId, undefined, true));
        current();
        records.delete(currentId);
        deleted.set(key, {id: currentId, name: cleanName});
        staged.clear();
        removed.clear();
        currentMembers = new Set();
        return true;
      },
    });
  }

  const store = bridge.api("collectionStore", {
    get allGamesCollection() {
      if (!(records || (scope === undefined && hasLogin())) || !apps.loaded) return undefined;
      const rows = apps.publicForCollections ? apps.publicForCollections() : apps.all();
      if (cachedAllGames && cachedAllGames.records === records && cachedAllGames.visible === visible && cachedAllGames.rows === rows) {
        return cachedAllGames.value;
      }
      const allApps = Object.freeze(rows.filter(row => (!visible || visible.has(row.appid))
        && typeof row.display_name === "string" && row.display_name.trim()));
      const value = Object.freeze({allApps});
      cachedAllGames = {records, visible, rows, value};
      return value;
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
      const map = ready(), clean = validateCollectionName(name);
      return clean ? [...map.values()].filter(row => keyFor(row.name) === keyFor(clean)).map(row => open(row)) : [];
    },
    NewUnsavedCollection(name, filter, initialApps) {
      ready();
      const cleanName = validateCollectionName(name);
      if (!canWrite() || !cleanName) {
        throw bridge.failure("collectionStore.NewUnsavedCollection");
      }
      if (initialApps != null && (!Array.isArray(initialApps) || initialApps.length > MAX_SYNC_APPIDS * 2)) {
        throw bridge.failure("collectionStore.NewUnsavedCollection");
      }
      // Materialize only the bounded, static public predicates we can evaluate.
      // Unknown dynamic Steam filters never become an unfiltered writable shelf.
      let selected;
      if (filter != null) {
        if (typeof filter !== "object" || Array.isArray(filter) ||
            ![null, Object.prototype].includes(Object.getPrototypeOf(filter)) ||
            Object.keys(filter).some(k => !["appids", "app_type", "installed"].includes(k)) ||
            (Object.hasOwn(filter,"app_type") && !Number.isInteger(filter.app_type)) ||
            (Object.hasOwn(filter,"installed") && typeof filter.installed !== "boolean") ||
            (Object.hasOwn(filter,"appids") && (!Array.isArray(filter.appids) || filter.appids.length > MAX_SYNC_APPIDS ||
              !filter.appids.every(allowedId)))) throw bridge.failure("collectionStore.NewUnsavedCollection");
        if (Object.keys(filter).length) {
          const wanted = filter.appids && new Set(filter.appids.map(allowedId));
          const publicRows = apps.publicForCollections ? apps.publicForCollections() : apps.all();
          selected = new Set(publicRows.filter(row => visible.has(row.appid) && (!wanted || wanted.has(row.appid)) &&
            (filter.app_type === undefined || row.app_type === filter.app_type) &&
            (filter.installed === undefined || row.GetPerClientData?.("local")?.installed === filter.installed))
            .map(row => row.appid));
        }
      }
      const members = new Set();
      const inputs = initialApps ?? (selected ? [...selected] : []);
      if (Array.isArray(inputs)) {
        for (const item of inputs) {
          const parsed = allowedId(item);
          if (!parsed) throw bridge.failure("collectionStore.NewUnsavedCollection");
          if (selected && !selected.has(parsed)) continue;
          members.add(parsed);
          if (members.size > MAX_SYNC_APPIDS) {
            throw bridge.failure("collectionStore.NewUnsavedCollection");
          }
        }
      }
      return open({id: undefined, name: cleanName, members}, false, `aurora-local-pending-${++nextProvisional}`);
    },
    async RemoveAppsFromCollection(name, removals) {
      ready();
      const cleanName = validateCollectionName(name);
      if (!canWrite() || !cleanName || !Array.isArray(removals) || !removals.length || removals.length > MAX_SYNC_APPIDS * 2) {
        throw bridge.failure("collectionStore.RemoveAppsFromCollection");
      }
      const appids = [];
      for (const item of removals) {
        const parsed = allowedId(item);
        if (!parsed) throw bridge.failure("collectionStore.RemoveAppsFromCollection");
        appids.push(parsed);
      }
      const source = records;
      const matches = [...source.values()].find(row => keyFor(row.name) === keyFor(cleanName));
      if (!matches) throw bridge.failure("collectionStore.RemoveAppsFromCollection");
      const distinct = [...new Set(appids)];
      const res = await submit(source, matches.name, "collection_remove_apps", distinct,
        result => receipt(result, matches.name, matches.id));
      if (records) {
        for (const row of records.values()) {
          if (keyFor(row.name) === keyFor(cleanName)) {
            const members = new Set(row.members);
            for (const id of distinct) members.delete(id);
            records.set(row.id, {...row, members, disclosed: false});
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
      const key = keyFor(idOrName.trim());
      const row = map.get(idOrName) ?? [...map.values()].find(r => keyFor(r.name) === key);
      if (!row) {
        if (deleted.has(key) || [...deleted.values()].some(r => r.id === idOrName)) return true;
        throw bridge.failure("collectionStore.DeleteCollection");
      }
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
        operations.clear(); deleted.clear(); cachedAllGames = null;
        const result = snapshot(data, scope);
        records = result?.records; visible = result?.visible;
      }
    },
    dispose() { active = false; records = visible = cachedAllGames = undefined; operations.clear(); deleted.clear(); },
  };
}
