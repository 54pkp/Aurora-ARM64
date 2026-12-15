import {appId, requireId, channel, string} from "./bridge.js";

const SHORTCUT = 0x40000000;

// Match services.rs::resolution. No inference from screen size, UI scale
// or the global Gamescope setting. null is an explicit host answer.
function validResolution(value) {
  if (value === null || value === "Default" || value === "Native") return true;
  if (typeof value !== "string" || !/^[1-9][0-9]{0,4}x[1-9][0-9]{0,4}$/.test(value)) return false;
  return value.split("x").every(n => Number(n) <= 65535);
}

function overview(row) {
  const local = typeof row.installed === "boolean" ? Object.freeze({installed: row.installed}) : undefined;
  const name = typeof row.display_name === "string" ? row.display_name : undefined;
  return Object.freeze({
    appid: appId(row.appid), app_type: row.app_type,
    display_name: name, displayName: name,
    icon_data: row.icon_url === null ? null : undefined,
    GetPerClientData: client => client === "local" ? local : undefined,
  });
}

function details(row) {
  if (!row) return undefined;
  const value = {appid: appId(row.appid), strDisplayName: row.display_name};
  // Missing launch options are not an empty command. A consumer may use the
  // returned value as the base for a write, so never guess it.
  if (typeof row.launch_options === "string") {
    value.strLaunchOptions = row.launch_options;
    if (row.app_type === SHORTCUT) value.strShortcutLaunchOptions = row.launch_options;
  }
  if (typeof row.compat_tool === "string") value.strCompatToolName = row.compat_tool;
  if (Number.isInteger(row.compat_priority)) value.nCompatToolPriority = row.compat_priority;
  return Object.freeze(value);
}

// Shortcut GameIDs are decimal uint64 strings. Reject other ID kinds and
// imprecise JS numbers instead of silently launching the wrong app.
function gameAppId(gameid) {
  if (appId(gameid)) return appId(gameid);
  if (typeof gameid === "string" && /^[1-9]\d{0,19}$/.test(gameid)) {
    const id = BigInt(gameid);
    if ((id & 0xffffffffn) === 0x02000000n) return requireId(Number(id >> 32n));
  }
  throw new TypeError("Invalid GameID");
}

export function createApps(bridge) {
  const library = new Map(), rows = new Map(), listeners = new Map(), loading = new Map();
  const summaries = new WeakMap();
  let game, allApps, loaded = false;
  let beforeGame, activeSource, displayRevision = 0;
  function summary(row) {
    if (!row) return undefined;
    if (!summaries.has(row)) summaries.set(row, overview(row));
    return summaries.get(row);
  }
  const lookup = value => rows.get(appId(value));
  const appStore = bridge.api("appStore", {
    GetAppOverviewByAppID(value) {
      return summary(lookup(value));
    },
    GetIconURLForApp(app) {
      const url = lookup(app?.appid)?.icon_url;
      return typeof url === "string" && /^data:image\/(png|jpeg|webp);base64,/i.test(url) ? url : undefined;
    },
  });

  function publish(id, previous) {
    const group = listeners.get(id);
    if (!group) return;
    const next = details(rows.get(id));
    if (JSON.stringify(details(previous)) !== JSON.stringify(next)) group.emit(next);
  }

  function refresh(value) {
    const appid = requireId(value);
    if (loading.has(appid)) return loading.get(appid);
    const task = bridge.read("get_app_details", {appid}, row => appId(row?.appid) === appid)
      .then(row => {
        if (loading.get(appid) !== task) return;
        const previous = rows.get(appid);
        rows.set(appid, {...previous, ...row, appid});
        publish(appid, previous);
        return details(rows.get(appid));
      });
    loading.set(appid, task);
    const finish = () => { if (loading.get(appid) === task) loading.delete(appid); };
    task.then(finish, finish);
    return task;
  }

  function register(value, cb) {
    const id = requireId(value);
    if (!listeners.has(id)) listeners.set(id, channel(bridge));
    const group = listeners.get(id);
    const sub = group.subscribe(cb, () => rows.has(id) ? [details(rows.get(id))] : undefined);
    const row = rows.get(id);
    if (typeof row?.launch_options !== "string" || typeof row?.compat_tool !== "string") refresh(id);
    return {unregister() {
      sub.unregister();
      if (!group.size && group === listeners.get(id)) listeners.delete(id);
    }};
  }

  function shortcutId(value) {
    const id = requireId(value);
    if (lookup(id)?.app_type != null && lookup(id).app_type !== SHORTCUT) {
      throw bridge.failure("shortcut");
    }
    return id;
  }

  function launchOptions(id, options, shortcut) {
    const appid = shortcut ? shortcutId(id) : requireId(id);
    return bridge.write("set_launch_options", {
      appid, launch_options: string(options, true), shortcut: shortcut || lookup(id)?.app_type === SHORTCUT,
    });
  }

  function runGame(gameid, args = "", client = -1, flags = 100) {
    if (args !== "" || client !== -1 || flags !== 100) throw bridge.failure("run_game");
    return bridge.write("run_game", {appid: gameAppId(gameid)});
  }

  const tools = args => bridge.read("get_compat_tools", args,
    result => Array.isArray(result) && result.every(tool => typeof tool?.strToolName === "string"));
  const Apps = bridge.api("SteamClient.Apps", {
    RegisterForAppDetails: register,
    GetAvailableCompatTools: id => tools({appid: requireId(id)}),
    SpecifyCompatTool: (id, tool) => bridge.write("set_compat_tool", {
      appid: requireId(id), tool: string(tool, true),
    }),
    GetResolutionOverrideForApp(id) {
      const appid = requireId(id);
      const revision = displayRevision;
      const row = appId(activeSource?.appid) === appid ? activeSource : library.get(appid);
      if (row?.hidden === true || row?.private === true) {
        return Promise.reject(new Error("SteamUI unavailable: get_resolution"));
      }
      const cached = row && Object.hasOwn(row, "resolution");
      const result = cached ? Promise.resolve(row.resolution)
        : bridge.read("get_resolution", {appid}, validResolution);
      return result.then(value => {
        if (revision !== displayRevision || !validResolution(value)) {
          throw new Error("SteamUI unavailable: get_resolution");
        }
        return value;
      });
    },
    SetAppResolutionOverride: (id, value) => bridge.write("set_resolution", {
      appid: requireId(id), resolution: string(value),
    }),
    SetAppLaunchOptions: (id, options) => launchOptions(id, options, false),
    SetShortcutLaunchOptions: (id, options) => launchOptions(id, options, true),
    AddShortcut(name, exe, startDir = "", options = "") {
      return bridge.write("add_shortcut", {
        name: string(name), exe: string(exe), start_dir: string(startDir, true),
        launch_options: string(options, true),
      }, result => Number.isInteger(result) && !!appId(result));
    },
    SetShortcutName: (id, name) => bridge.write("set_shortcut_name", {
      appid: shortcutId(id), name: string(name),
    }),
    RemoveShortcut: id => bridge.write("remove_shortcut", {appid: shortcutId(id)}),
    RunGame: runGame,
  });

  return {
    Apps, appStore,
    appDetailsStore: bridge.api("appDetailsStore", {
      GetAppDetails: id => details(lookup(id)),
      RequestAppDetails: refresh,
    }),
    URL: bridge.api("SteamClient.URL", {
      ExecuteSteamURL(url) {
        const match = typeof url === "string" && /^steam:\/\/rungameid\/([1-9]\d{0,19})$/.exec(url);
        if (!match) throw bridge.failure("SteamClient.URL.ExecuteSteamURL");
        return runGame(match[1]);
      },
    }),
    GetGlobalCompatTools: () => tools({}),
    all: () => allApps ??= Object.freeze(Array.from(library.values(), summary)),
    has: id => library.has(id),
    get loaded() { return loaded; },
    running: () => game && appStore.GetAppOverviewByAppID(game.appid),
    update(data) {
      if (!("apps" in data || "game" in data)) return;
      displayRevision++;
      const old = new Map([...listeners.keys()].map(id => [id, rows.get(id)]));
      const previous = appId(game?.appid);
      if ("game" in data) game = appId(data.game?.appid) ? data.game : undefined;
      const current = appId(game?.appid);
      if ("apps" in data) {
        loaded = Array.isArray(data.apps);
        allApps = undefined;
        loading.clear();
        library.clear();
        rows.clear();
        for (const item of Array.isArray(data.apps) ? data.apps : []) {
          const id = appId(item?.appid);
          if (id) {
            library.set(id, item);
            rows.set(id, item);
          }
        }
      } else if (previous && activeSource) {
        // Unproject the previous game first, including on same-ID replacement.
        // A temporary running title or install state must not become library data.
        if (beforeGame) rows.set(previous, beforeGame);
        else {
          rows.delete(previous);
          loading.delete(previous);
        }
      }
      // Once a catalog has superseded the running projection, never revive
      // a removed entry from the obsolete game object.
      const superseded = current && !("game" in data) && !activeSource;
      activeSource = beforeGame = undefined;
      if (superseded && !rows.has(current)) game = undefined;
      if (current && game && ("game" in data || !rows.has(current))) {
        // A game-only transition must not erase details fetched for other
        // library rows. Conversely a library refresh supersedes old game data.
        beforeGame = rows.get(current);
        activeSource = game;
        rows.set(current, {...beforeGame, ...game});
        if ("launch_options" in game || "compat_tool" in game) loading.delete(current);
      }
      for (const [id, previousRow] of old) publish(id, previousRow);
    },
    reset() {
      for (const group of listeners.values()) group.clear();
      listeners.clear();
      library.clear();
      rows.clear();
      loading.clear();
      displayRevision++;
      game = activeSource = beforeGame = undefined;
      allApps = undefined;
      loaded = false;
    },
  };
}
