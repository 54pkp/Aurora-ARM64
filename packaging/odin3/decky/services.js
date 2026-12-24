// Installed once per Decky WebView, before loading the unmodified module.
// Host snapshots arrive only through update(), never through plugin events.
import {appId, channel, requireId, createBridge} from "./services/bridge.js";
import {createApps} from "./services/apps.js";
import {createCollections} from "./services/collections.js";
import {createSettings} from "./services/settings.js";

function parseAccount(raw) {
  if (!raw || typeof raw !== "object") return undefined;
  const name = Object.hasOwn(raw, "accountName") ? raw.accountName : undefined;
  const steamId = Object.hasOwn(raw, "steamId") ? raw.steamId : undefined;
  if (typeof name !== "string" || !name.trim() || name.length > 128 ||
      /[\p{Cc}\u061c\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff]/u.test(name)) {
    return undefined;
  }
  const cleanSteamId = typeof steamId === "string" && /^[1-9]\d{0,19}$/.test(steamId) ? steamId : undefined;
  return Object.freeze({accountName: name.trim(), steamId: cleanSteamId});
}

export function installServices({context, router, send, on, off, toasts, changed, request, emuShortcuts}) {
  const bridge = createBridge({context, send, toasts, request});
  const apps = createApps(bridge, emuShortcuts), settings = createSettings(bridge, apps);
  const scope = Object.hasOwn(context, "accountScope") ? context.accountScope : undefined;
  const initialAccount = Object.hasOwn(context, "account") ? parseAccount(context.account) : undefined;
  let login = initialAccount;
  let lockScreenActive = Boolean(context.lockScreenActive);
  const collections = createCollections(bridge, apps, scope, () => Boolean(login));
  let disposed = false, viewed, closePending = false;
  const undo = [];
  function expose(target, fields) {
    for (const [key, value] of Object.entries(fields)) {
      const old = Object.getOwnPropertyDescriptor(target, key);
      target[key] = value;
      undo.push(() => {
        if (target[key] !== value) return;
        if (old) Object.defineProperty(target, key, old);
        else delete target[key];
      });
    }
  }

  const location = {get pathname() { return viewed ? "/library/app/" + viewed : "/library"; }};
  const main = {
    m_history: {location},
    get m_locationPathname() { return location.pathname; },
    get LocationPathname() { return location.pathname; },
  };
  const navigate = router.Navigate, close = router.CloseSideMenus;
  expose(router, {
    WindowStore: {GamepadUIMainWindowInstance: main},
    // Decky calls CloseSideMenus and Navigate in one turn. A native close
    // must not destroy the WebView before it opens its own plugin route.
    CloseSideMenus(...args) {
      closePending = true;
      queueMicrotask(() => {
        if (!bridge.live || !closePending) return;
        closePending = false;
        close?.apply(router, args);
      });
    },
    Navigate(path, ...args) {
      closePending = false;
      const match = typeof path === "string" && /^\/library\/app\/([1-9]\d{0,9})\/?$/.exec(path);
      if (match) return bridge.write("navigate_app", {appid: requireId(match[1])});
      if (bridge.live) return navigate.call(router, path, ...args);
    },
    NavigateToExternalWeb(value) {
      closePending = false;
      let url;
      try { url = new URL(value); } catch { throw bridge.failure("open_external_url"); }
      if (!["https:", "http:"].includes(url.protocol) || url.username || url.password) {
        throw bridge.failure("open_external_url");
      }
      return bridge.write("open_external_url", {url: url.href});
    },
    NavigateToRunningApp() {
      closePending = false;
      const running = apps.running();
      if (running?.appid) return router.Navigate("/library/app/" + running.appid);
      return undefined;
    },
    NavigateToLibraryTab() {
      closePending = false;
      if (bridge.live) return navigate.call(router, null);
      return undefined;
    },
    NavigateToStore() {
      closePending = false;
      bridge.warn("SteamUI unavailable: Router.NavigateToStore");
      return undefined;
    },
    OpenSideMenu() {
      closePending = false;
      return undefined;
    },
  });
  const oldGame = Object.getOwnPropertyDescriptor(router, "MainRunningApp");
  Object.defineProperty(router, "MainRunningApp", {enumerable: true, configurable: true, get: apps.running});
  undo.push(() => {
    if (oldGame) Object.defineProperty(router, "MainRunningApp", oldGame);
    else delete router.MainRunningApp;
  });
  const oldRunningApps = Object.getOwnPropertyDescriptor(router, "RunningApps");
  Object.defineProperty(router, "RunningApps", {
    enumerable: true,
    configurable: true,
    get() {
      const running = apps.running();
      return running ? Object.freeze([running]) : Object.freeze([]);
    },
  });
  undo.push(() => {
    if (oldRunningApps) Object.defineProperty(router, "RunningApps", oldRunningApps);
    else delete router.RunningApps;
  });

  const appLifetime = channel(bridge);
  const displayEvents = channel(bridge);
  const perfEvents = channel(bridge);
  const audioEvents = channel(bridge);
  const networkEvents = channel(bridge);
  const systemKeyEvents = channel(bridge);
  let displayState, perfState, audioState, networkState, systemInfo;

  function storageTarget() {
    return typeof window !== "undefined" ? window.localStorage : globalThis.localStorage;
  }

  const SteamClient = bridge.api("SteamClient", {
    Apps: apps.Apps, Settings: settings.Settings, Downloads: settings.Downloads,
    URL: apps.URL, Input: settings.Input,
    GameSessions: bridge.api("SteamClient.GameSessions", {
      RegisterForAppLifetimeNotifications: cb => appLifetime.subscribe(cb),
    }),
    Storage: bridge.api("SteamClient.Storage", {
      async GetString(key) {
        if (typeof key !== "string" || !key || key.length > 512) return null;
        try { return storageTarget()?.getItem(key) ?? null; } catch { return null; }
      },
      async SetString(key, value) {
        if (!bridge.live || bridge.readOnly) throw bridge.failure("SteamClient.Storage.SetString");
        if (typeof key !== "string" || !key || key.length > 512) throw new TypeError("Invalid storage key");
        const str = String(value);
        if (str.length > 65536) throw new TypeError("Storage value too large");
        storageTarget()?.setItem(key, str);
      },
      async DeleteKey(key) {
        if (!bridge.live || bridge.readOnly) throw bridge.failure("SteamClient.Storage.DeleteKey");
        if (typeof key !== "string" || !key || key.length > 512) throw new TypeError("Invalid storage key");
        storageTarget()?.removeItem(key);
      },
      async GetJSON(key) {
        if (typeof key !== "string" || !key || key.length > 512) return null;
        let raw = null;
        try { raw = storageTarget()?.getItem(key) ?? null; } catch { return null; }
        if (raw == null) return null;
        try { return JSON.parse(raw); } catch { return null; }
      },
      async SetJSON(key, value) {
        if (!bridge.live || bridge.readOnly) throw bridge.failure("SteamClient.Storage.SetJSON");
        if (typeof key !== "string" || !key || key.length > 512) throw new TypeError("Invalid storage key");
        const str = JSON.stringify(value);
        if (typeof str !== "string" || str.length > 65536) throw new TypeError("Storage value too large");
        storageTarget()?.setItem(key, str);
      },
    }),
    Window: bridge.api("SteamClient.Window", {
      GetWindowDimensions: async () => Object.freeze({
        width: Number.isFinite(globalThis.innerWidth) && globalThis.innerWidth > 0 ? globalThis.innerWidth : 1280,
        height: Number.isFinite(globalThis.innerHeight) && globalThis.innerHeight > 0 ? globalThis.innerHeight : 800,
        x: 0,
        y: 0,
      }),
      IsWindowMinimized: async () => false,
      IsWindowMaximized: async () => true,
      BringToFront: () => {},
      SetHideOnClose: () => {},
    }),
    System: bridge.api("SteamClient.System", {
      Display: bridge.api("SteamClient.System.Display", {
        RegisterForStateChanges: cb => displayEvents.subscribe(cb, () => displayState && [displayState]),
      }),
      Perf: bridge.api("SteamClient.System.Perf", {
        RegisterForStateChanges: cb => perfEvents.subscribe(cb, () => perfState && [perfState]),
      }),
      Audio: bridge.api("SteamClient.System.Audio", {
        RegisterForStateChanges: cb => audioEvents.subscribe(cb, () => audioState && [audioState]),
      }),
      Network: bridge.api("SteamClient.System.Network", {
        RegisterForDeviceChanges: cb => networkEvents.subscribe(cb, () => networkState && [networkState]),
        GetSystemState: async () => networkState ?? {bHasInternetConnection: true, bHasNetworkConnection: true},
      }),
      ReportSystemKeyEvents: cb => systemKeyEvents.subscribe(cb),
      GetSystemInfo: async () => systemInfo ?? {},
      ReportSystemInfo: async () => systemInfo ?? {},
      OpenFileDialog(opts = {}) {
        const options = opts && typeof opts === "object" ? opts : {};
        const selectFolder = Boolean(options.bSelectFolder ?? options.selectFolder ?? options.selectionType === 1);
        const startPath = typeof (options.strInitialFile ?? options.startPath) === "string"
          ? (options.strInitialFile ?? options.startPath)
          : "";
        const validFileExtensions = Array.isArray(options.rgFilters)
          ? options.rgFilters.flatMap(f => Array.isArray(f?.rgExtensions) ? f.rgExtensions : [])
              .filter(ext => typeof ext === "string" && ext.trim())
          : (Array.isArray(options.validFileExtensions) ? options.validFileExtensions : []);
        return bridge.write("open_file_picker", {
          selectionType: selectFolder ? 1 : 0,
          startPath,
          includeFiles: !selectFolder,
          includeFolders: true,
          validFileExtensions,
          defaultHidden: Boolean(options.defaultHidden),
          allowAllFiles: validFileExtensions.length === 0,
        }, result => !!result && typeof result === "object" && typeof result.path === "string");
      },
    }),
    Browser: bridge.api("SteamClient.Browser", {
      OpenURL: value => router.NavigateToExternalWeb(value),
    }),
    User: bridge.api("SteamClient.User", {
      StartRestart() { throw bridge.failure("SteamClient.User.StartRestart"); },
    }),
  });
  expose(window, {
    Router: router, SteamClient, ...settings.globals,
    SystemNetworkStore: bridge.api("SystemNetworkStore", {
      get hasInternetConnection() { return networkState?.bHasInternetConnection ?? true; },
      get hasNetworkConnection() { return networkState?.bHasNetworkConnection ?? true; },
      get isOnline() { return networkState?.bHasInternetConnection ?? true; },
      get networkState() { return networkState; },
    }),
    SystemAudioStore: bridge.api("SystemAudioStore", {
      get activeOutputDevice() { return audioState?.activeOutputDevice ?? audioState?.outputDevice ?? undefined; },
      get outputDevices() {
        return Array.isArray(audioState?.outputDevices)
          ? Object.freeze([...audioState.outputDevices])
          : Object.freeze([]);
      },
      get volume() { return typeof audioState?.volume === "number" ? audioState.volume : undefined; },
      get muted() { return Boolean(audioState?.muted); },
      get audioState() { return audioState; },
    }),
    NotificationStore: bridge.api("NotificationStore", {
      get m_rgNotificationToasts() { return Object.freeze([]); },
      get m_bIsShowingNotification() { return false; },
      BHasUnseenNotifications: () => false,
      GetNotificationTargets: () => Object.freeze([]),
    }),
    App: bridge.api("App", {
      async WaitForServicesInitialized() {
        if (!bridge.live) throw new Error("SteamUI unavailable");
      },
      BFinishedInitBeforeLogin: () => true,
      BFinishedInitStageOne: () => true,
    }),
    securitystore: bridge.api("securitystore", Object.freeze({
      IsLockScreenActive: () => lockScreenActive,
      BIsLockScreenActive: () => lockScreenActive,
      IsScreenLocked: () => lockScreenActive,
      m_Settings: Object.freeze({bLockOnWake: false, strPIN: ""}),
    })),
    SteamUIStore: bridge.api("SteamUIStore", {
      ActiveWindowInstance: main, GetFocusedWindowInstance: () => main,
    }),
    appStore: apps.appStore,
    appDetailsStore: apps.appDetailsStore,
    // Let clients attach their existing hooks without repeatedly probing for
    // a sleep service. Neither operation may claim to have suspended Aurora.
    SuspendResumeStore: bridge.api("SuspendResumeStore", {
      get suspending() { return false; },
      get ShowConfirmSleepModal() { return false; },
      InitiateSleep() { throw bridge.failure("SuspendResumeStore.InitiateSleep"); },
      SetShowConfirmSleepModal() { throw bridge.failure("SuspendResumeStore.SetShowConfirmSleepModal"); },
    }),
    collectionStore: collections.store,
    loginStore: bridge.api("loginStore", {
      get m_strAccountName() { return collections.account ?? login?.accountName; },
      get accountName() { return collections.account ?? login?.accountName; },
      get strAccountName() { return collections.account ?? login?.accountName; },
      get m_steamid() { return login?.steamId; },
    }),
  });

  function clearSystemChannels() {
    appLifetime.clear();
    displayEvents.clear();
    perfEvents.clear();
    audioEvents.clear();
    networkEvents.clear();
    systemKeyEvents.clear();
    displayState = perfState = audioState = networkState = systemInfo = undefined;
  }

  function revokeSession() {
    login = undefined;
    bridge.dispose();
    collections.dispose();
    apps.reset();
    settings.reset();
    clearSystemChannels();
    viewed = undefined;
    changed?.();
  }

  function update(data) {
    if (!bridge.live || !data || typeof data !== "object") return;
    if ("accountScope" in data && data.accountScope !== scope) {
      // Do not publish another account to cached handlers in this WebView.
      revokeSession();
      return;
    }
    if ("account" in data) {
      const next = parseAccount(data.account);
      const same = Boolean(
        initialAccount && next &&
        next.accountName === initialAccount.accountName &&
        next.steamId === initialAccount.steamId
      );
      if (!same) {
        // Logout or account switch: clear loginStore and revoke cached state.
        revokeSession();
        return;
      }
    }
    bridge.localize(data);
    if (data.readOnly === true) {
      bridge.restrict();
      emuShortcuts?.dispose();
    }
    if ("lockScreenActive" in data) lockScreenActive = Boolean(data.lockScreenActive);
    if ("viewedAppId" in data) viewed = appId(data.viewedAppId);
    collections.update(data);
    apps.update(data);
    settings.update(data);
    if (data.appLifetime && typeof data.appLifetime === "object") appLifetime.emit(data.appLifetime);
    if ("displayState" in data && JSON.stringify(displayState) !== JSON.stringify(data.displayState)) {
      displayState = data.displayState;
      if (displayState) displayEvents.emit(displayState);
    }
    if ("perfState" in data && JSON.stringify(perfState) !== JSON.stringify(data.perfState)) {
      perfState = data.perfState;
      if (perfState) perfEvents.emit(perfState);
    }
    if ("audioState" in data && JSON.stringify(audioState) !== JSON.stringify(data.audioState)) {
      audioState = data.audioState;
      if (audioState) audioEvents.emit(audioState);
    }
    if ("networkState" in data && JSON.stringify(networkState) !== JSON.stringify(data.networkState)) {
      networkState = data.networkState;
      if (networkState) networkEvents.emit(networkState);
    }
    if ("systemInfo" in data && data.systemInfo && typeof data.systemInfo === "object") {
      systemInfo = data.systemInfo;
    }
    changed?.();
  }

  update(context);
  return {
    update,
    cancelPendingClose() { closePending = false; },
    dispose() {
      if (disposed) return;
      disposed = true;
      login = undefined;
      lockScreenActive = false;
      bridge.dispose();
      collections.dispose();
      apps.reset();
      settings.dispose();
      clearSystemChannels();
      viewed = undefined;
      for (const restore of undo.reverse()) restore();
    },
  };
}
