import {
  appId, requireId, channel, string, sameValue,
  shortcutName, shortcutPath, shortcutExe, shortcutIcon, shortcutArgs,
} from "./bridge.js";

const SHORTCUT = 0x40000000;

// Match services.rs::resolution. No inference from screen size, UI scale
// or the global Gamescope setting. null is an explicit host answer.
function validResolution(value) {
  if (value === null || value === "Default" || value === "Native") return true;
  if (typeof value !== "string" || !/^[1-9][0-9]{0,4}x[1-9][0-9]{0,4}$/.test(value)) return false;
  return value.split("x").every(n => Number(n) <= 65535);
}

// Same disclosure limits for native replies and already-projected details.
function validOptions(value) {
  if (typeof value !== "string" || value.length > 2048 ||
      /[\p{Cc}\u061c\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff\ud800-\udfff]/u.test(value) ||
      /--login=|password=|passwd=|secret=|token=|api_key=|apikey=|authorization:|bearer |\/run\/vela-npu\/power/i.test(value)) return false;
  let bytes = 0;
  for (const ch of value) {
    const cp = ch.codePointAt(0);
    bytes += cp < 128 ? 1 : cp < 2048 ? 2 : cp < 65536 ? 3 : 4;
  }
  return bytes <= 2048;
}
const restricted = row => row && ((Object.hasOwn(row, "hidden") && row.hidden !== false) ||
  (Object.hasOwn(row, "private") && row.private !== false));

function overview(row) {
  const local = typeof row.installed === "boolean" ? Object.freeze({installed: row.installed}) : undefined;
  const name = typeof row.display_name === "string" ? row.display_name : undefined;
  const minutesPlaytime = Number.isInteger(row.minutes_playtime_forever) && row.minutes_playtime_forever >= 0
    ? row.minutes_playtime_forever : 0;
  const lastPlayed = Number.isInteger(row.rt_last_time_played) && row.rt_last_time_played >= 0
    ? row.rt_last_time_played : 0;
  const sizeOnDisk = typeof row.size_on_disk === "string" && /^\d+$/.test(row.size_on_disk)
    ? row.size_on_disk
    : (Number.isInteger(row.size_on_disk) && row.size_on_disk >= 0 ? String(row.size_on_disk) : "0");
  const deckCompat = Number.isInteger(row.steam_deck_compat_category) && row.steam_deck_compat_category >= 0
    ? row.steam_deck_compat_category : 0;
  return Object.freeze({
    appid: appId(row.appid), app_type: row.app_type,
    display_name: name, displayName: name,
    icon_data: row.icon_url === null ? null : undefined,
    minutes_playtime_forever: minutesPlaytime,
    rt_last_time_played: lastPlayed,
    size_on_disk: sizeOnDisk,
    steam_deck_compat_category: deckCompat,
    GetPerClientData: client => client === "local" ? local : undefined,
  });
}

function details(row) {
  if (!row || restricted(row)) return undefined;
  const value = {appid: appId(row.appid), strDisplayName: row.display_name};
  // Missing launch options are not an empty command. A consumer may use the
  // returned value as the base for a write, so never guess it.
  if (validOptions(row.launch_options)) {
    value.strLaunchOptions = row.launch_options;
    if (row.app_type === SHORTCUT) value.strShortcutLaunchOptions = row.launch_options;
  }
  if (typeof row.compat_tool === "string") value.strCompatToolName = row.compat_tool;
  if (Number.isInteger(row.compat_priority)) value.nCompatToolPriority = row.compat_priority;
  return Object.freeze(value);
}

function validPluginShortcut(row) {
  return !!row && typeof row === "object"
    && Number.isInteger(row.appid) && !!appId(row.appid)
    && typeof row.name === "string" && !!row.name.trim()
    && typeof row.exe === "string" && !!row.exe.trim()
    && typeof row.start_dir === "string"
    && typeof row.launch_options === "string"
    && typeof row.icon === "string"
    && typeof row.plugin === "string" && !!row.plugin.trim();
}

function freezePluginShortcut(row) {
  return Object.freeze({
    appid: row.appid,
    name: row.name,
    exe: row.exe,
    start_dir: row.start_dir,
    launch_options: row.launch_options,
    icon: row.icon,
    plugin: row.plugin,
  });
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

export function createApps(bridge, emuShortcuts) {
  const library = new Map(), rows = new Map(), listeners = new Map(), loading = new Map();
  const gameActionStart = channel(bridge), gameActionEnd = channel(bridge);
  const summaries = new WeakMap(), fieldEpochs = new Map();
  let game, allApps, appMap, publicApps, loaded = false;
  let lastAppsSnapshot, rowsModifiedSinceApps = false;
  let beforeGame, activeSource, displayRevision = 0, reload;
  function summary(row) {
    if (!row) return undefined;
    if (!summaries.has(row)) summaries.set(row, overview(row));
    return summaries.get(row);
  }
  const lookup = value => rows.get(appId(value));
  function getAllApps() {
    return allApps ??= Object.freeze(Array.from(library.values(), summary));
  }
  function getAppMap() {
    if (!appMap) {
      appMap = new Map();
      for (const [id, row] of library) appMap.set(id, summary(row));
    }
    return appMap;
  }
  const appStore = bridge.api("appStore", {
    get allApps() { return getAllApps(); },
    get m_mapApps() { return getAppMap(); },
    GetAppOverviewByAppID(value) {
      return summary(lookup(value));
    },
    GetAppOverviewByGameID(gameid) {
      try { return summary(lookup(gameAppId(gameid))); } catch { return undefined; }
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
    if (!sameValue(details(previous), next)) group.emit(next);
  }

  function refresh(value) {
    const appid = requireId(value);
    if (loading.has(appid)) return loading.get(appid);
    const task = bridge.read("get_app_details", {appid}, row => appId(row?.appid) === appid)
      .then(row => {
        if (loading.get(appid) !== task) return;
        const previous = rows.get(appid);
        rows.set(appid, {...previous, ...row, appid});
        rowsModifiedSinceApps = true;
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

  const writeOk = result =>
    result === true || (!!result && typeof result === "object" && result.ok === true);

  function parseAddedShortcutId(result) {
    if (Number.isInteger(result) && appId(result)) return result;
    if (result && typeof result === "object" && result.ok === true
        && Number.isInteger(result.appid) && appId(result.appid)) {
      return result.appid;
    }
    return undefined;
  }

  function shortcutWriteOk(appid) {
    return result => result === true || (
      !!result && typeof result === "object" && result.ok === true
      && (result.appid === undefined || appId(result.appid) === appid)
    );
  }

  function fieldRead(id, key, method, validate) {
    const appid = requireId(id), revision = displayRevision, epochKey = appid + ":" + key;
    const epoch = fieldEpochs.get(epochKey);
    const original = library.get(appid);
    const row = appId(activeSource?.appid) === appid ? activeSource : original;
    if (!bridge.live || restricted(original) || restricted(row)) {
      return Promise.reject(new Error("SteamUI unavailable: " + method));
    }
    const cached = row && Object.hasOwn(row, key);
    const result = cached ? Promise.resolve(row[key]) : bridge.read(method, {appid}, validate);
    return result.then(value => {
      if (!bridge.live || revision !== displayRevision || epoch !== fieldEpochs.get(epochKey) || !validate(value)) {
        throw new Error("SteamUI unavailable: " + method);
      }
      return value;
    });
  }

  // Only a native receipt carrying this field may publish a value. A bare
  // acknowledgement invalidates the old value, so the next read asks the host.
  function acknowledged(appid, revision, key, res, validate) {
    if (!bridge.live || revision !== displayRevision || (res?.appid !== undefined && appId(res.appid) !== appid)) {
      throw new Error("SteamUI readback expired");
    }
    fieldEpochs.set(appid + ":" + key, Symbol());
    const has = res && typeof res === "object" && Object.hasOwn(res, key);
    if (has && !validate(res[key])) throw new Error("SteamUI readback unavailable");
    function replace(row) {
      if (!row) return row;
      const next = {...row};
      if (has) next[key] = res[key]; else delete next[key];
      return next;
    }
    const old = rows.get(appid);
    if (old) {
      rows.set(appid, replace(old));
      rowsModifiedSinceApps = true;
    }
    if (library.has(appid)) {
      library.set(appid, replace(library.get(appid)));
      allApps = appMap = publicApps = undefined;
      rowsModifiedSinceApps = true;
    }
    if (appId(activeSource?.appid) === appid) {
      activeSource = replace(activeSource);
      beforeGame = replace(beforeGame);
    }
    loading.delete(appid);
    publish(appid, old);
    return res;
  }
  const readOptions = id => fieldRead(id, "launch_options", "get_launch_options", validOptions);

  function readShortcuts(method) {
    const revision = displayRevision;
    return bridge.read(method, {}, result => Array.isArray(result) && result.length <= 4096 &&
      result.every(validPluginShortcut) && new Set(result.map(row => row.appid)).size === result.length).then(list => {
      if (!bridge.live || revision !== displayRevision) throw new Error("SteamUI shortcut reload expired");
      return Object.freeze(list.map(freezePluginShortcut));
    });
  }

  function launchOptions(id, options, shortcut) {
    const appid = shortcut ? shortcutId(id) : requireId(id);
    const isShortcut = shortcut || lookup(id)?.app_type === SHORTCUT;
    const revision = displayRevision;
    return bridge.write("set_launch_options", {
      appid,
      launch_options: isShortcut
        ? shortcutArgs(options, {allowCommand: !bridge.strictConsent})
        : string(options, true),
      shortcut: isShortcut,
    }, writeOk).then(res => {
      // Bare boolean ack from a post-AddShortcut SetShortcutLaunchOptions carries
      // no stale field value to seed; avoid unhandled readback-expired warnings
      // when a library snapshot arrives while fire-and-forget setters are queued.
      if (shortcut && res === true && bridge.live && revision !== displayRevision) {
        return true;
      }
      return acknowledged(appid, revision, "launch_options", res, validOptions);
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
    }, writeOk),
    GetResolutionOverrideForApp: id => fieldRead(id, "resolution", "get_resolution", validResolution),
    GetLaunchOptionsForApp: readOptions,
    GetAppLaunchOptions: readOptions,
    SetAppResolutionOverride: (id, value) => {
      const appid = requireId(id), resolution = string(value), revision = displayRevision;
      if (!validResolution(resolution)) throw new TypeError("Invalid resolution");
      return bridge.write("set_resolution", {appid, resolution}, writeOk).then(res => {
        acknowledged(appid, revision, "resolution", res, validResolution);
        return true;
      });
    },
    SetAppLaunchOptions: (id, options) => launchOptions(id, options, false),
    SetShortcutLaunchOptions: (id, options) => launchOptions(id, options, true),
    AddShortcut(name, exe, startDir = "", options = "", icon = undefined) {
      const args = {
        name: shortcutName(name),
        exe: shortcutExe(exe),
        start_dir: shortcutPath(startDir ?? "", {allowEmpty: true, allowTrailingSlash: true}),
        launch_options: shortcutArgs(options ?? "", {allowCommand: !bridge.strictConsent}),
      };
      if (icon !== undefined && icon !== null) args.icon = shortcutIcon(icon);
      const add = () => bridge.write(
        "add_shortcut",
        args,
        result => parseAddedShortcutId(result) !== undefined,
      ).then(parseAddedShortcutId);
      return typeof emuShortcuts?.add === "function" ? emuShortcuts.add(add) : add();
    },
    UpdateShortcut(id, fields) {
      if (!fields || typeof fields !== "object" || Array.isArray(fields)) {
        throw new TypeError("Invalid shortcut update");
      }
      const allowed = new Set(["name", "exe", "start_dir", "launch_options", "icon"]);
      const keys = Object.keys(fields);
      if (!keys.length || keys.some(key => !allowed.has(key))) {
        throw new TypeError("Invalid shortcut update");
      }
      const appid = shortcutId(id);
      const args = {appid};
      if (Object.hasOwn(fields, "name")) args.name = shortcutName(fields.name);
      if (Object.hasOwn(fields, "exe")) args.exe = shortcutExe(fields.exe);
      if (Object.hasOwn(fields, "start_dir")) {
        args.start_dir = shortcutPath(fields.start_dir ?? "", {allowEmpty: true, allowTrailingSlash: true});
      }
      if (Object.hasOwn(fields, "launch_options")) {
        args.launch_options = shortcutArgs(fields.launch_options ?? "", {allowCommand: !bridge.strictConsent});
      }
      if (Object.hasOwn(fields, "icon")) args.icon = shortcutIcon(fields.icon ?? "");
      return bridge.write("update_shortcut", args, shortcutWriteOk(appid)).then(() => true);
    },
    SetShortcutName(id, name) {
      const appid = shortcutId(id);
      return bridge.write("set_shortcut_name", {
        appid, name: shortcutName(name),
      }, shortcutWriteOk(appid)).then(() => true);
    },
    SetShortcutExe(id, exe) {
      const appid = shortcutId(id);
      return bridge.write("set_shortcut_exe", {
        appid, exe: shortcutExe(exe),
      }, shortcutWriteOk(appid)).then(() => true);
    },
    SetShortcutStartDir(id, startDir) {
      const appid = shortcutId(id);
      return bridge.write("set_shortcut_start_dir", {
        appid, start_dir: shortcutPath(startDir ?? "", {allowEmpty: true, allowTrailingSlash: true}),
      }, shortcutWriteOk(appid)).then(() => true);
    },
    SetShortcutIcon(id, icon) {
      const appid = shortcutId(id);
      return bridge.write("set_shortcut_icon", {
        appid, icon: shortcutIcon(icon ?? ""),
      }, shortcutWriteOk(appid)).then(() => true);
    },
    RemoveShortcut(id) {
      const appid = shortcutId(id);
      if (emuShortcuts?.storeRemoval === true) {
        // Rust currently returns exact true, or a typed reply with the same
        // request's AppID. An object missing it is not a verified receipt.
        const verified = result => result === true || (
          !!result && typeof result === "object" && !Array.isArray(result)
          && result.ok === true && Number.isInteger(result.appid) && result.appid === appid
        );
        return emuShortcuts.remove(appid,
          () => bridge.write("remove_shortcut", {appid}, verified).then(() => true),
          async () => {
            if (!bridge.live || bridge.readOnly) throw bridge.failure("list_plugin_shortcuts");
            const rows = await readShortcuts("list_plugin_shortcuts");
            if (!bridge.live || bridge.readOnly) throw bridge.failure("list_plugin_shortcuts");
            return rows;
          });
      }
      const remove = () => bridge.write("remove_shortcut", {appid}, shortcutWriteOk(appid)).then(() => true);
      return typeof emuShortcuts?.remove === "function" ? emuShortcuts.remove(appid, remove) : remove();
    },
    ListPluginShortcuts: () => readShortcuts("list_plugin_shortcuts"),
    ReloadPluginShortcuts() {
      if (reload) return reload;
      const task = readShortcuts("reload_plugin_shortcuts");
      reload = task;
      const done = () => { if (reload === task) reload = undefined; };
      task.then(done, done);
      return task;
    },
    RunGame: runGame,
    SetCustomArtworkForApp(id, base64Data, ext = "png", assetType = 0) {
      const appid = requireId(id);
      if (typeof base64Data !== "string" || !base64Data.trim()) {
        throw new TypeError("Invalid artwork payload");
      }
      const typeNum = Number.isInteger(assetType) && assetType >= 0 && assetType <= 4 ? assetType : 0;
      const cleanExt = typeof ext === "string" ? ext.trim().toLowerCase() : "png";
      return bridge.write("set_custom_artwork", {
        appid,
        data: base64Data.trim(),
        ext: cleanExt,
        asset_type: typeNum,
      }, writeOk);
    },
    ClearCustomArtworkForApp(id, assetType = 0) {
      const appid = requireId(id);
      const typeNum = Number.isInteger(assetType) && assetType >= 0 && assetType <= 4 ? assetType : 0;
      return bridge.write("clear_custom_artwork", {
        appid,
        asset_type: typeNum,
      }, writeOk);
    },
    RegisterForGameActionStart: cb => gameActionStart.subscribe(cb),
    RegisterForGameActionEnd: cb => gameActionEnd.subscribe(cb),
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
    all: getAllApps,
    publicForCollections: () => publicApps ??= Object.freeze([...library.values()].filter(row => !restricted(row)
      && typeof row.display_name === "string" && row.display_name.trim()).map(summary)),
    has: id => library.has(id),
    get loaded() { return loaded; },
    running: () => game && appStore.GetAppOverviewByAppID(game.appid),
    update(data) {
      const hasApps = "apps" in data;
      const hasGame = "game" in data;
      if (!hasApps && !hasGame) return false;
      const nextGame = hasGame ? (appId(data.game?.appid) ? data.game : undefined) : game;
      const gameChanged = hasGame && !sameValue(game, nextGame);
      if (!hasApps) {
        if (!gameChanged) return false;
      } else {
        const nextLoaded = Array.isArray(data.apps);
        const sameApps = nextLoaded === loaded
          && !rowsModifiedSinceApps
          && !(game && activeSource && !hasGame)
          && sameValue(lastAppsSnapshot, data.apps);
        if (sameApps && !gameChanged) return false;
      }
      displayRevision++;
      fieldEpochs.clear();
      reload = undefined;
      const old = new Map([...listeners.keys()].map(id => [id, rows.get(id)]));
      const previous = appId(game?.appid);
      const ended = !restricted(game) && !restricted(library.get(previous)) ? previous : 0;
      if (hasGame) game = nextGame;
      const current = appId(game?.appid);
      if (hasApps) {
        loaded = Array.isArray(data.apps);
        lastAppsSnapshot = loaded ? data.apps : undefined;
        rowsModifiedSinceApps = false;
        allApps = undefined;
        appMap = undefined;
        publicApps = undefined;
        loading.clear();
        library.clear();
        rows.clear();
        for (const item of loaded ? data.apps : []) {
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
      const superseded = current && !hasGame && !activeSource;
      activeSource = beforeGame = undefined;
      if (superseded && !rows.has(current)) game = undefined;
      if (current && game && (hasGame || !rows.has(current))) {
        // A game-only transition must not erase details fetched for other
        // library rows. Conversely a library refresh supersedes old game data.
        beforeGame = rows.get(current);
        activeSource = game;
        rows.set(current, {...beforeGame, ...game});
        if ("launch_options" in game || "compat_tool" in game) loading.delete(current);
      }
      for (const [id, previousRow] of old) publish(id, previousRow);
      if (hasGame) {
        const started = !restricted(game) && !restricted(library.get(current)) ? appId(game?.appid) : 0;
        // Only a real running-game projection supplies a lifecycle edge.
        // Refocusing a shelf, reloading shortcuts or repeating a snapshot does not.
        if (ended !== started) {
          const revision = displayRevision;
          if (ended) gameActionEnd.emit(ended);
          if (started && bridge.live && revision === displayRevision) gameActionStart.emit(started);
        }
      }
      return true;
    },
    reset() {
      if (typeof emuShortcuts?.dispose === "function") emuShortcuts.dispose();
      for (const group of listeners.values()) group.clear();
      listeners.clear();
      gameActionStart.clear();
      gameActionEnd.clear();
      library.clear();
      rows.clear();
      loading.clear();
      displayRevision++;
      fieldEpochs.clear();
      game = activeSource = beforeGame = reload = undefined;
      allApps = undefined;
      appMap = undefined;
      publicApps = undefined;
      lastAppsSnapshot = undefined;
      rowsModifiedSinceApps = false;
      loaded = false;
    },
  };
}
