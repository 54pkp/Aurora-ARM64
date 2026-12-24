// Compatibility ordering only, enabled by the verified native document.
// The audited stock Emulation 0.1.2 frontend does not await RemoveShortcut
// before calling clear_shortcut. Never let its backend ledger advance until
// the same document's real native removal has positively settled.
// This is not authorization, an installer, or a backend CAS implementation.
export function emulationShortcutFence() {
  let live = true, visible = true, epoch = 0, serial = 0, addEpoch = 0, adding = 0;
  let statusTask = null;
  let shortcuts = new Map(), removals = new Map();
  const validId = x => Number.isInteger(x) && x > 0 && x <= 0xffffffff;
  const validApp = x => typeof x === "string" && /^[A-Za-z0-9_.-]{1,192}$/.test(x);
  const error = () => new Error("Shortcut removal not verified. Retain the Emulation record and check the current shortcut before retrying.");
  const current = () => live && visible;
  function clear() {
    epoch++;
    shortcuts.clear();
    removals.clear();
    statusTask = null;
  }
  function setVisible(value) {
    if (!value) clear();
    visible = !!value;
  }
  function status(value) {
    const obj = value?.shortcuts;
    if (!obj || typeof obj !== "object" || Array.isArray(obj) || Object.keys(obj).length > 512) return null;
    const map = new Map(), seen = new Set();
    for (const [app, id] of Object.entries(obj)) {
      if (!validApp(app) || !validId(id) || seen.has(id)) return null;
      map.set(app, id); seen.add(id);
    }
    return map;
  }
  function accept(next) {
    if (!next) {
      clear();
      return;
    }
    // An authoritative changed mapping invalidates the receipt even if the
    // same numeric AppID later appears again.
    for (const [app, item] of removals) {
      if (next.get(app) !== item.id) removals.delete(app);
    }
    shortcuts = next;
  }
  function observe(dispatch) {
    const seq = ++serial, start = epoch;
    const task = Promise.resolve(dispatch()).then(value => {
      if (current() && start === epoch && seq === serial) accept(status(value));
      return value;
    }, reason => {
      if (current() && start === epoch && seq === serial) clear();
      throw reason;
    });
    statusTask = task;
    const done = () => { if (statusTask === task) statusTask = null; };
    task.then(done, done);
    return task;
  }
  function remove(id, dispatch) {
    const app = [...shortcuts].find(([,value]) => value === id)?.[0];
    if (!current() || adding || !validId(id) || !app) throw error();
    const prior = removals.get(app);
    if (prior && prior.id === id && !prior.claimed) return prior.promise;
    if (prior) throw error();
    const item = {id, epoch, addEpoch, claimed: false, promise: null};
    removals.set(app, item);
    // Register synchronously before the native bridge queues the service.
    // The compatibility API intentionally retains the actual promise result.
    let operation;
    try { operation = dispatch(); } catch (reason) {
      removals.delete(app); throw reason;
    }
    item.promise = Promise.resolve(operation).then(ok => {
      if (ok !== true) throw error();
      return ok;
    });
    // Stock callers omit await. Keep the rejection observable to the exact
    // clear call without creating an unhandled promise or fabricating success.
    item.promise.catch(() => {
      if (!item.claimed && removals.get(app) === item) removals.delete(app);
    });
    return item.promise;
  }
  async function clearRecord(args, dispatch) {
    const [app, keep, expected] = args;
    if (!current() || args.length !== 3 || !validApp(app) || typeof keep !== "boolean"
        || (keep ? !validId(expected) : expected !== null)) throw error();
    const item = removals.get(app);
    if (!item || item.claimed || item.id !== shortcuts.get(app)
        || (keep && expected !== item.id)) throw error();
    item.claimed = true;
    try {
      await item.promise;
      // Do not clear against an older mapping when a newer natural status
      // observation was already in flight. No new RPC is invented here.
      const pendingStatus = statusTask;
      if (pendingStatus) await pendingStatus;
      if (!current() || statusTask || adding || item.epoch !== epoch || item.addEpoch !== addEpoch
          || removals.get(app) !== item || shortcuts.get(app) !== item.id) throw error();
      // Preserve the stock backend's arguments exactly. Its expected guard
      // applies only to a pending replacement; ordinary deletion has no CAS.
      return await dispatch();
    } finally {
      if (removals.get(app) === item) removals.delete(app);
    }
  }
  return {
    call(method, args, dispatch) {
      if (method === "get_status" && args.length === 0 && current()) return observe(dispatch);
      if (method === "clear_shortcut") return clearRecord(args, dispatch);
      if (method === "record_shortcut" && validApp(args[0])) {
        removals.delete(args[0]);
        shortcuts.delete(args[0]);
        serial++; // no older in-flight status may revive this mapping
      }
      return dispatch();
    },
    remove,
    add(dispatch) {
      addEpoch++; adding++;
      let task;
      try { task = Promise.resolve(dispatch()); }
      catch (reason) { adding--; throw reason; }
      const done = () => { adding--; };
      task.then(done, done);
      return task;
    },
    setVisible,
    dispose() { live = false; clear(); },
  };
}
