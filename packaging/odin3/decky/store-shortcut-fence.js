// Stock Store ordering only. A verified native document guard selects this
// adapter; it does not grant operations, which still reach native checks.
export function storeShortcutFence(approved, now = () => performance.now()) {
  let live = true, visible = true, epoch = 0, serial = 0, adding = 0, clearing = 0;
  let known = false, statusTask = null, observedAt = -Infinity;
  // Stock polls once per second and invokes clear synchronously after removal.
  const fresh = () => known && now() - observedAt <= 5000;
  let shortcuts = new Map(), pending = new Set(), installed = new Set();
  const removals = new Map(), tainted = new Set();
  let unknownRemoval = false;
  const validId = x => Number.isInteger(x) && x > 0 && x <= 0xffffffff;
  const validApp = x => typeof x === "string" && /^[A-Za-z0-9][A-Za-z0-9_.:-]{0,191}$/.test(x) && !x.includes("..");
  const object = obj => obj !== null && typeof obj === "object" && !Array.isArray(obj);
  const error = () => new Error("Store shortcut removal not verified. Retain the Store record and check the current shortcut before retrying.");
  const active = () => approved === true && live && visible;

  function invalidate() {
    known = false; observedAt = -Infinity; epoch++; serial++;
    shortcuts.clear(); pending.clear(); installed.clear(); removals.clear();
    statusTask = null;
  }
  function setVisible(value) {
    if (!value) invalidate();
    visible = !!value;
  }
  function status(value) {
    const obj = value?.shortcuts, queued = value?.pending, apps = value?.installed;
    if (!object(obj) || !Array.isArray(queued) || !object(apps)
        || Object.keys(obj).length > 4096 || queued.length > 4096
        || Object.keys(apps).length > 4096) return null;
    const map = new Map(), seen = new Set(), queue = new Set(), ready = new Set();
    for (const [app, id] of Object.entries(obj)) {
      if (!validApp(app) || !validId(id) || seen.has(id)) return null;
      map.set(app, id); seen.add(id);
    }
    for (const app of queued) {
      if (!validApp(app) || queue.has(app)) return null;
      queue.add(app);
    }
    for (const [app, row] of Object.entries(apps)) {
      if (!validApp(app) || !object(row) || typeof row.installed !== "boolean") return null;
      if (row.installed) ready.add(app);
    }
    return {map, queue, ready};
  }
  function observe(dispatch) {
    const seq = ++serial, start = epoch;
    let operation;
    try { operation = dispatch(); } catch (reason) { invalidate(); throw reason; }
    const task = Promise.resolve(operation).then(value => {
      if (active() && start === epoch && seq === serial) {
        const next = status(value);
        if (!next) invalidate();
        else {
          for (const [app, item] of removals) {
            if (next.map.get(app) !== item.id || (item.keep && !next.queue.has(app))) removals.delete(app);
          }
          shortcuts = next.map; pending = next.queue; installed = next.ready;
          observedAt = now(); known = true;
        }
      }
      return value;
    }, reason => {
      if (active() && start === epoch && seq === serial) invalidate();
      throw reason;
    });
    statusTask = task;
    const done = () => { if (statusTask === task) statusTask = null; };
    task.then(done, done);
    return task;
  }
  const exact = (app, item) => active() && fresh() && !adding && item.epoch === epoch && now() <= item.deadline
    && removals.get(app) === item && shortcuts.get(app) === item.id;
  function ownedRows(rows) {
    // The service has already validated full native row shapes. Reject
    // any other owner, duplicate, or malformed AppID here as well.
    if (!Array.isArray(rows) || rows.length > 4096) throw error();
    const map = new Map();
    for (const row of rows) {
      if (!row || row.plugin !== "Armada Store" || !validId(row.appid) || map.has(row.appid)) throw error();
      map.set(row.appid, JSON.stringify(row));
    }
    return map;
  }
  function remove(id, dispatch, readOwned) {
    const app = [...shortcuts].find(([, value]) => value === id)?.[0];
    if (!app && approved === true) unknownRemoval = true;
    if (!active() || !fresh() || adding || clearing || !validId(id) || !app
        || typeof readOwned !== "function") {
      if (app && tainted.size < 4096) tainted.add(app);
      throw error();
    }
    const prior = removals.get(app);
    if (prior && !prior.claimed) return prior.promise;
    if (prior) throw error();
    if (removals.size) { if (tainted.size < 4096) tainted.add(app); throw error(); }
    // Stock catches errors before its best-effort uninstall. An uncertain
    // attempt may not enter that route, even after losing its mapping.
    if (tainted.size >= 4096 && !tainted.has(app)) throw error();
    tainted.add(app);
    const started = now();
    const item = {id, epoch, claimed: false, keep: false, promise: null,
      claimUntil: started + 1000, deadline: started + 120000};
    removals.set(app, item);
    item.promise = (async () => {
      let outstanding = statusTask;
      if (outstanding) await outstanding;
      if (!exact(app, item) || statusTask) throw error();
      const before = ownedRows(await readOwned());
      outstanding = statusTask;
      if (outstanding) await outstanding;
      if (!exact(app, item) || statusTask || !before.has(id)) throw error();
      if (await dispatch() !== true || !exact(app, item)) throw error();
      const after = ownedRows(await readOwned());
      if (!exact(app, item) || after.has(id) || after.size !== before.size - 1) throw error();
      for (const [other, row] of before) if (other !== id && after.get(other) !== row) throw error();
      return true;
    })();
    // The audited Stock frontend intentionally does not await RemoveShortcut.
    item.promise.catch(() => {
      if (!item.claimed && removals.get(app) === item) removals.delete(app);
    });
    return item.promise;
  }
  async function clearRecord(args, dispatch) {
    const [app, keep, expected] = args;
    if (validApp(app) && tainted.size < 4096) tainted.add(app);
    else if (approved === true) unknownRemoval = true;
    if (!active() || !fresh() || args.length !== 3 || !validApp(app) || typeof keep !== "boolean"
        || (keep ? !validId(expected) : expected !== null)) throw error();
    const item = removals.get(app);
    if (!item || item.claimed || now() > item.claimUntil || item.id !== shortcuts.get(app)
        || (keep && (expected !== item.id || !pending.has(app)))) throw error();
    item.keep = keep; item.claimed = true;
    let dispatched = false;
    try {
      await item.promise;
      const outstanding = statusTask;
      if (outstanding) await outstanding;
      if (!exact(app, item) || statusTask || clearing || (keep && !pending.has(app))) throw error();
      // Ordinary deletion and pending replacement have different Stock CAS
      // semantics. Preserve arguments exactly.
      clearing++; dispatched = true;
      const result = await dispatch();
      // Stock returns void (JSON null). An unexpected/negative reply may not
      // release the subsequent uninstall.
      if (result !== null && result !== undefined) throw error();
      if (!exact(app, item)) throw error();
      shortcuts.delete(app);
      if (!keep) pending.delete(app);
      tainted.delete(app);
      return result;
    } finally {
      if (dispatched) clearing--;
      if (removals.get(app) === item) removals.delete(app);
    }
  }
  function mutate(dispatch) {
    if (clearing) throw error();
    invalidate(); adding++;
    let task;
    try { task = Promise.resolve(dispatch()); }
    catch (reason) { adding--; throw reason; }
    const done = () => { adding--; };
    task.then(done, done);
    return task;
  }
  const changing = new Set(["record_shortcut", "install_app", "replace_app", "update_apps",
    "cancel_job", "cancel_updates", "import_android", "restart_decky", "reset_config", "switch_to_desktop"]);
  function call(method, args, dispatch) {
    if (method === "get_status" && args.length === 0 && active()) return observe(dispatch);
    if (method === "clear_shortcut") return clearRecord(args, dispatch);
    if (method === "uninstall_app") {
      const [app] = args;
      if (!active() || !fresh() || statusTask || adding || clearing || args.length !== 1 || !validApp(app)
          || unknownRemoval || !installed.has(app) || shortcuts.has(app) || pending.has(app)
          || tainted.has(app) || removals.has(app)) throw error();
      return mutate(dispatch);
    }
    if (approved === true && changing.has(method)) return mutate(dispatch);
    return dispatch();
  }
  return {
    storeRemoval: true,
    call,
    legacy(method, dispatch) {
      // The reviewed Stock removal RPCs are positional, never legacy kwargs.
      if (method === "clear_shortcut" || method === "uninstall_app") return Promise.reject(error());
      if (approved === true && changing.has(method)) return mutate(dispatch);
      return dispatch();
    },
    remove,
    add(dispatch) { return approved === true ? mutate(dispatch) : dispatch(); },
    setVisible,
    dispose() { live = false; invalidate(); tainted.clear(); },
  };
}
