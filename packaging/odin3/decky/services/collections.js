import {requireId, string} from "./bridge.js";

// The scope is a host-provided opaque local identifier. Never use a login
// name, Steam credential or a made-up fallback for the plugin's local ledger.
export function createCollections(bridge, apps, scope) {
  let active = true, records;
  function ready() {
    if (!active || !scope || !records) throw bridge.failure("collectionStore");
  }

  function open(row, create = false) {
    const {id, name} = row;
    const members = new Set(row.appids);
    const additions = new Set(create ? members : []);
    let saving = false;
    function writable() {
      ready();
      const current = records.get(id);
      if (saving || row.dynamic || (create ? current : !current || current.dynamic || current.name !== name)) {
        throw bridge.failure("save_collection");
      }
    }
    return {
      id, displayName: name, bIsDynamic: !!row.dynamic,
      apps: members,
      AddApps(items) {
        writable();
        for (const app of items) {
          const appid = requireId(app?.appid);
          if (!members.has(appid)) additions.add(appid);
          members.add(appid);
        }
      },
      async Save() {
        writable();
        if (create && [...records.values()].some(item => item.name === name)) {
          throw bridge.failure("save_collection");
        }
        const appids = [...additions];
        if (appids.some(id => !apps.has(id))) throw bridge.failure("save_collection");
        saving = true;
        const previous = records;
        try {
          await bridge.write("save_collection", {id, name, appids, create, scope});
          ready();
          // A newer native snapshot takes precedence over our acknowledgement.
          if (records === previous) {
            const stored = records.get(id)?.appids ?? [];
            records.set(id, {id, name, appids: [...new Set([...stored, ...appids])]});
          }
          create = false;
          additions.clear();
        } finally { saving = false; }
      },
    };
  }

  const store = bridge.api("collectionStore", {
    get allGamesCollection() { return active && apps.loaded ? {allApps: apps.all()} : undefined; },
    GetCollection(id) {
      ready();
      const row = records.get(id);
      return row && open(row);
    },
    GetUserCollectionsByName(name) {
      ready();
      return [...records.values()].filter(row => row.name === name).map(row => open(row));
    },
    NewUnsavedCollection(name, filter, items = []) {
      ready();
      string(name);
      if (filter != null || this.GetUserCollectionsByName(name).length) throw bridge.failure("save_collection");
      if (!globalThis.crypto?.getRandomValues) throw bridge.failure("collectionStore.NewUnsavedCollection");
      const bytes = crypto.getRandomValues(new Uint8Array(16));
      const id = Array.from(bytes, x => x.toString(16).padStart(2, "0")).join("");
      return open({id, name, appids: items.map(item => requireId(item?.appid))}, true);
    },
  });

  return {
    store,
    update(items) {
      records = undefined;
      if (!Array.isArray(items)) return;
      const next = new Map();
      for (const row of items) {
        if (typeof row?.id !== "string" || !row.id || typeof row.name !== "string" ||
            !Array.isArray(row.appids) || next.has(row.id)) return;
        next.set(row.id, row);
      }
      records = next;
    },
    dispose() { active = false; records = undefined; },
  };
}
