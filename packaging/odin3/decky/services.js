// Installed once per Decky WebView, before loading the unmodified module.
// Host snapshots arrive only through update(), never through plugin events.
import {appId, requireId, createBridge} from "./services/bridge.js";
import {createApps} from "./services/apps.js";
import {createCollections} from "./services/collections.js";
import {createSettings} from "./services/settings.js";

export function installServices({context, router, send, on, off, toasts, changed, request}) {
  const bridge = createBridge({context, send, toasts, request});
  const apps = createApps(bridge), settings = createSettings(bridge, apps);
  let scope, collections, viewed, closePending = false;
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
  });
  const oldGame = Object.getOwnPropertyDescriptor(router, "MainRunningApp");
  Object.defineProperty(router, "MainRunningApp", {enumerable: true, configurable: true, get: apps.running});
  undo.push(() => {
    if (oldGame) Object.defineProperty(router, "MainRunningApp", oldGame);
    else delete router.MainRunningApp;
  });

  const SteamClient = bridge.api("SteamClient", {
    Apps: apps.Apps, Settings: settings.Settings, Downloads: settings.Downloads,
    URL: apps.URL, Input: settings.Input,
    User: bridge.api("SteamClient.User", {
      StartRestart() { throw bridge.failure("SteamClient.User.StartRestart"); },
    }),
  });
  expose(window, {
    Router: router, SteamClient, ...settings.globals,
    App: bridge.api("App", {
      async WaitForServicesInitialized() {
        if (!bridge.live) throw new Error("SteamUI unavailable");
      },
    }),
    SteamUIStore: bridge.api("SteamUIStore", {
      ActiveWindowInstance: main, GetFocusedWindowInstance: () => main,
    }),
    appStore: apps.appStore,
    appDetailsStore: apps.appDetailsStore,
    // Let clients attach their existing hooks without repeatedly probing for
    // a sleep service. Neither operation may claim to have suspended Aurora.
    SuspendResumeStore: bridge.api("SuspendResumeStore", {
      InitiateSleep() { throw bridge.failure("SuspendResumeStore.InitiateSleep"); },
      SetShowConfirmSleepModal() { throw bridge.failure("SuspendResumeStore.SetShowConfirmSleepModal"); },
    }),
    loginStore: bridge.api("loginStore", {get m_strAccountName() { return scope; }}),
  });

  function update(data) {
    if (!bridge.live || !data || typeof data !== "object") return;
    bridge.localize(data);
    if (data.readOnly === true) bridge.restrict();
    const nextScope = typeof data.accountScope === "string" && data.accountScope.trim() ? data.accountScope : undefined;
    if (!collections || ("accountScope" in data && nextScope !== scope)) {
      if (collections) {
        // Cached plugin functions may still target the previous account.
        // Only a fresh WebView may write as a different signed-in account.
        if (scope) bridge.restrict();
        collections.dispose();
        bridge.reset();
        apps.reset();
        settings.reset();
        viewed = undefined;
      }
      scope = nextScope;
      collections = createCollections(bridge, apps, scope);
      expose(window, {collectionStore: collections.store});
    }
    if ("viewedAppId" in data) viewed = appId(data.viewedAppId);
    if ("collections" in data) collections.update(data.collections);
    apps.update(data);
    settings.update(data);
    changed?.();
  }

  update(context);
  return {
    update,
    cancelPendingClose() { closePending = false; },
    dispose() {
      if (!bridge.live) return;
      bridge.dispose();
      collections.dispose();
      apps.reset();
      settings.dispose();
      scope = viewed = undefined;
      for (const restore of undo.reverse()) restore();
    },
  };
}
