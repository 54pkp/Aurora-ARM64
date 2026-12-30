// Run with node --test services/services.test.mjs. Synthetic snapshots only.
import {test} from "node:test";
import assert from "node:assert/strict";
import {setImmediate as flush} from "node:timers/promises";
import {installServices, createEmulationStateFence, WebDavBridgeError} from "../services.js";
import {emulationShortcutFence} from "../emulation-shortcut-fence.js";

const game = {appid: 11, display_name: "A", app_type: 1, installed: true};
const shortcut = {appid: 0xf0012345, display_name: "B", app_type: 0x40000000, launch_options: ""};
const gameid = ((BigInt(shortcut.appid) << 32n) | 0x02000000n).toString();

function setup(t, data = {}, handle = () => { throw Error("Unexpected request"); }, extra = {}) {
  const calls = [], notices = [], paths = [];
  const router = {Navigate: path => paths.push(path), CloseSideMenus: () => paths.push("closed")};
  globalThis.window = {Router: router};
  globalThis.document = {documentElement: {lang: "en"}};
  const context = Object.freeze({game, apps: [game, shortcut], language: "schinese", ...data});
  const services = installServices({
    context, router, send: msg => notices.push(msg), toasts: msg => notices.push(msg),
    request(method, args) {
      calls.push([method, args]);
      return handle(method, args);
    },
    ...extra,
  });
  t.after(() => {
    services.dispose();
    delete globalThis.window;
    delete globalThis.document;
  });
  return {services, router, calls, notices, paths, ...window.SteamClient, ...window};
}

test("running app, focused detail and language change independently", async t => {
  const {services, router, SteamUIStore, Settings, LocalizationManager, appStore, calls} = setup(t);
  const main = router.WindowStore.GamepadUIMainWindowInstance;
  assert.equal(SteamUIStore.ActiveWindowInstance, main);
  assert.equal(SteamUIStore.GetFocusedWindowInstance(), main);
  assert.equal(LocalizationManager.m_rgLocalesToUse[0], "zh-CN");
  services.update({viewedAppId: shortcut.appid, language: "french"});
  assert.equal(main.m_history.location.pathname, "/library/app/" + shortcut.appid);
  assert.equal(router.MainRunningApp.appid, game.appid);
  assert.equal(await Settings.GetCurrentLanguage(), "french");
  assert.equal(document.documentElement.lang, "fr");
  assert.equal(appStore.GetAppOverviewByAppID(11).GetPerClientData("local").installed, true);
  services.update({game: null});
  assert.equal(router.MainRunningApp, undefined);
  assert.equal(main.m_locationPathname, "/library/app/" + shortcut.appid);
  services.dispose();
  assert.equal(document.documentElement.lang, "en");
  assert.equal(window.SteamClient, undefined);
  assert.equal(calls.length, 0);
});

test("detail requests coalesce, respect app identity and lose to a newer snapshot", async t => {
  let complete;
  const {services, appDetailsStore: store, Apps, calls} = setup(t, {},
    () => new Promise(resolve => { complete = resolve; }));
  const events = [];
  assert.equal(store.GetAppDetails(11).strLaunchOptions, undefined);
  assert.equal(store.GetAppDetails(shortcut.appid).strShortcutLaunchOptions, "");
  const sub = Apps.RegisterForAppDetails(11, d => events.push(d.strLaunchOptions));
  const first = store.RequestAppDetails(11);
  assert.equal(calls.length, 1);
  services.update({game: null});
  complete({...game, launch_options: "first"});
  await first;
  assert.deepEqual(events, [undefined, "first"]);
  const second = store.RequestAppDetails(11);
  services.update({apps: [{...game, launch_options: "new"}]});
  complete({...game, launch_options: "old"});
  await second;
  assert.equal(store.GetAppDetails(11).strLaunchOptions, "new");
  sub.unregister();
  const third = store.RequestAppDetails(11);
  complete(shortcut);
  await assert.rejects(third);
  services.update({apps: []});
  assert.deepEqual(events, [undefined, "first", "new"]);
});

test("same-app writes keep order, preserve quoting and require explicit acknowledgement", async t => {
  let confirm;
  const {Apps, calls, appDetailsStore} = setup(t, {}, method => {
    if (method === "set_shortcut_name") return new Promise(resolve => { confirm = resolve; });
    return false;
  });
  const name = Apps.SetShortcutName(shortcut.appid, "Example");
  const options = Apps.SetShortcutLaunchOptions(shortcut.appid, '--flag "a b"');
  assert.throws(() => Apps.SetShortcutLaunchOptions(shortcut.appid, '  %command% "a b" '));
  assert.equal(calls.length, 1);
  confirm(true);
  await name;
  await assert.rejects(options);
  assert.deepEqual(calls[1], ["set_launch_options", {
    appid: shortcut.appid, shortcut: true, launch_options: '--flag "a b"',
  }]);
  assert.equal(appDetailsStore.GetAppDetails(shortcut.appid).strLaunchOptions, "");
  assert.throws(() => Apps.RemoveShortcut(11));
  assert.throws(() => Apps.AddShortcut("Test", "Example", "", ""));
  await assert.rejects(Apps.AddShortcut("Test", "/usr/bin/example", "", ""));
});

test("launch uses exact unsigned AppID and never dispatches arbitrary Steam URLs", async t => {
  const {Apps, URL, User, calls, notices} = setup(t, {}, () => true);
  await Apps.RunGame(gameid, "", -1, 100);
  await URL.ExecuteSteamURL("steam://rungameid/" + gameid);
  assert.throws(() => Apps.RunGame(Number(gameid)));
  assert.throws(() => Apps.RunGame(String(BigInt(gameid) + 1n)));
  assert.throws(() => URL.ExecuteSteamURL("steam://open/private"));
  assert.throws(() => User.StartRestart(false));
  assert.deepEqual(calls, Array(2).fill(["run_game", {appid: shortcut.appid}]));
  assert.doesNotMatch(JSON.stringify(notices), /private/);
});

test("service failures use interface captions without exposing method names in the toast", async t => {
  const {services, notices, router, LocalizationManager} = setup(t);
  for (const [language, steam, locale, message] of [
    ["fr_CA", "french", "fr", "Impossible de terminer l’action dans Steam"],
    ["ru-RU", "russian", "ru", "Не удалось выполнить действие в Steam"],
    ["es_MX", "spanish", "es", "No se pudo completar la operación en Steam"],
    ["zh_CN", "schinese", "zh-CN", "Steam 界面操作未完成"],
  ]) {
    services.update({language});
    assert.equal(LocalizationManager.GetLanguage(), steam);
    assert.equal(document.documentElement.lang, locale);
    assert.throws(() => router.NavigateToExternalWeb("file:///private"), {message});
    assert.deepEqual(notices.at(-1), {title: message});
  }
  services.update({readOnly: true, language: "french"});
  assert.throws(() => router.NavigateToExternalWeb("file:///private"));
  assert.deepEqual(notices.at(-1), {title: "Ce module est en lecture seule"});
});

test("unknown operations, sleep, external errors and read-only writes fail closed", async t => {
  const {Apps, services, router, calls, notices, SuspendResumeStore} = setup(t, {}, () => {
    throw Error("private");
  });
  for (let i = 0; i < 5; i++) assert.equal(Apps.MissingMethod, undefined);
  assert.equal(notices.length, 1);
  assert.throws(() => SuspendResumeStore.InitiateSleep());
  assert.throws(() => router.NavigateToExternalWeb("file:///private"));
  await assert.rejects(router.NavigateToExternalWeb("https://example.invalid/?id=private"),
    error => !error.message.includes("private"));
  services.update({readOnly: true});
  assert.throws(() => Apps.RemoveShortcut(shortcut.appid));
  assert.throws(() => Apps.RunGame(gameid));
  assert.doesNotMatch(JSON.stringify(notices), /private/);
  assert.equal(calls.length, 1);
});

test("local navigation cancels same-turn close, dispose cancels pending callbacks", async t => {
  const {router, paths, services, Apps} = setup(t, {}, () => game);
  router.CloseSideMenus();
  router.Navigate("/test");
  await flush();
  assert.deepEqual(paths, ["/test"]);
  Apps.RegisterForAppDetails(11, () => paths.push("late"));
  router.CloseSideMenus();
  services.dispose();
  await flush();
  assert.deepEqual(paths, ["/test"]);
});

test("settings and downloads publish new snapshots without replaying identical events", async t => {
  const key = "system_enable_low_power_downloads";
  const {Settings, Downloads, settingsStore, services, calls} = setup(t, {settings: {[key]: false}}, () => true);
  const values = [];
  const sub = Settings.RegisterForSettingsArrayChanges(() => values.push(settingsStore.GetClientSetting(key)[0]));
  Downloads.RegisterForDownloadItems((paused, items) => values.push(paused, items[0].item_data[0].appid));
  const [old, write] = settingsStore.GetClientSetting(key);
  assert.equal(old, false);
  await write(true);
  const data = {settings: {[key]: true}, downloadsPaused: false, downloads: [{item_data: [{appid: 11}]}]};
  services.update(data);
  await flush();
  services.update(structuredClone(data));
  sub.unregister();
  services.update({settings: {[key]: false}});
  assert.deepEqual(values, [true, false, 11]);
  assert.deepEqual(calls, [["set_setting", {key, value: true}]]);
});

// Synthetic host snapshots only. The collection adapter must never issue RPCs.
const scope = "local-scope";
const group = {id: "0", name: "Library", appids: [game.appid]};
const snapshot = {accountScope: scope, apps: [game, shortcut], collections: [group]};

function unavailable() {
  assert.equal(window.loginStore.m_strAccountName, undefined);
  assert.equal(window.collectionStore.allGamesCollection, undefined);
  assert.throws(() => window.collectionStore.GetCollection(group.id));
  assert.throws(() => window.collectionStore.GetUserCollectionsByName(group.name));
}

test("collections expose only public overviews and read-only membership", t => {
  const {collectionStore: store, loginStore, calls} = setup(t, snapshot);
  assert.equal(loginStore.m_strAccountName, scope);
  const {allApps} = store.allGamesCollection;
  assert.ok(Object.isFrozen(allApps));
  assert.deepEqual(allApps.map(a => a.appid), [game.appid, shortcut.appid]);
  assert.equal(allApps[1].launch_options, undefined);
  const [row] = store.GetUserCollectionsByName(group.name);
  assert.equal(row.displayName, group.name);
  assert.equal(row.id, "0");
  assert.equal(row.bIsDynamic, false);
  assert.equal(row.apps.has(11), true);
  assert.equal(row.apps.has("11"), false);
  assert.equal(row.apps.add, undefined);
  assert.equal(store.GetCollection("missing"), undefined);
  assert.deepEqual(store.GetUserCollectionsByName("missing"), []);
  assert.deepEqual(calls, []);
});

test("collections withhold preview and identity on invalid or partial snapshots", t => {
  const {services, calls} = setup(t, snapshot);
  for (const invalid of [
    {apps: [game]}, {collections: []}, {apps: null}, {collections: null},
    {...snapshot, apps: [game, game]}, {...snapshot, apps: [{...game, hidden: true}]},
    {...snapshot, apps: [{...game, private: true}]}, {...snapshot, apps: [{...game, appid: "11"}]},
  ]) {
    services.update(invalid);
    unavailable();
    services.update(snapshot);
    assert.equal(window.collectionStore.GetCollection(group.id).apps.has(11), true);
  }
  services.update({...snapshot, apps: [], collections: []});
  assert.deepEqual(window.collectionStore.allGamesCollection.allApps, []);
  assert.deepEqual(calls, []);
});

test("collections filter malformed rows and empty display_name apps while supporting 128-char names", t => {
  const {services, collectionStore: store, calls} = setup(t, snapshot);
  const longName = "X".repeat(128);
  const longRow = {id: "long-1", name: longName, appids: [game.appid]};
  services.update({
    ...snapshot,
    apps: [game, {appid: 777, display_name: ""}, {appid: 778, display_name: "   "}, shortcut],
    collections: [
      group,
      group, // duplicate id
      {...group, id: "1", name: "LIBRARY"}, // duplicate case-insensitive name
      {...group, id: "2", dynamic: true},
      {...group, id: "3", name: " "},
      {...group, id: "4", name: "x".repeat(129)},
      {...group, id: "\0aurora/1/0", name: "BadId"},
      {...group, id: "5", name: "ZeroApp", appids: [0]},
      {...group, id: "6", name: "StrApp", appids: ["11"]},
      {...group, id: "7", name: "DupApp", appids: [11, 11]},
      {...group, id: "8", name: "MissingApp", appids: [11, 99]},
      longRow,
    ],
  });
  assert.equal(store.GetCollection(group.id).apps.has(11), true);
  assert.equal(store.GetCollection("long-1").displayName, longName);
  assert.equal(store.GetCollection("1"), undefined);
  assert.equal(store.GetCollection("4"), undefined);
  assert.equal(store.GetCollection("8"), undefined);
  assert.deepEqual(calls, []);
});

test("collections never infer identity or grant a different account to a mounted page", t => {
  const {services, calls} = setup(t, {collections: [group]});
  unavailable();
  services.update(snapshot);
  unavailable();
  assert.deepEqual(calls, []);
});

test("collections revoke cached handles across replacement, logout and disposal", t => {
  const {services, calls, collectionStore: store, loginStore} = setup(t, snapshot);
  const old = store.GetCollection("0");
  services.update({language: "english"});
  assert.equal(old.apps.has(11), true);
  services.update({...snapshot, collections: []});
  assert.throws(() => old.apps.has(11));
  services.update({...snapshot, accountScope: "next", apps: [{...game, display_name: "Next"}]});
  unavailable();
  assert.throws(() => store.GetCollection("0"));
  assert.equal(window.appStore.GetAppOverviewByAppID(11), undefined);
  services.update(snapshot);
  unavailable();
  services.dispose();
  assert.equal(loginStore.m_strAccountName, undefined);
  assert.equal(store.allGamesCollection, undefined);
  assert.deepEqual(calls, []);
});

test("collections accept valid numeric-only scopes and reject invalid scopes or inherited account fields", t => {
  const numeric = setup(t, {...snapshot, accountScope: "12345"});
  assert.equal(numeric.loginStore.m_strAccountName, "12345");
  assert.equal(numeric.collectionStore.GetCollection(group.id).apps.has(11), true);
  numeric.services.dispose();

  for (const accountScope of [undefined, null, true, 42, "", "  ", "user@example.invalid", "a\0b", "a".repeat(129)]) {
    const {services, calls} = setup(t, {...snapshot, accountScope});
    unavailable();
    assert.deepEqual(calls, []);
    services.dispose();
  }
  const {services} = setup(t, snapshot);
  services.update(Object.create(snapshot));
  unavailable();
});

test("collections reject late reads from an old view and still clean up globals", async t => {
  const {services, Apps, calls, collectionStore} = setup(t, snapshot);
  services.update({accountScope: "new"});
  await assert.rejects(Apps.GetResolutionOverrideForApp(11));
  assert.equal(collectionStore.allGamesCollection, undefined);
  assert.deepEqual(calls, []);
  services.dispose();
  assert.equal(window.loginStore, undefined);
  assert.equal(window.collectionStore, undefined);
});

test("collections keep opaque shelf IDs lossless and reject oversized shelves", t => {
  const groups = Array.from({length: 257}, (_, i) => ({
    id: String(9007199254740992n + BigInt(i)), name: "Group " + i, appids: [],
  }));
  const {services, collectionStore: store, calls} = setup(t, {...snapshot, collections: groups.slice(0, 256)});
  const row = store.GetCollection(groups[1].id);
  assert.equal(row.displayName, "Group 1");
  assert.equal(row.apps.has(11), false);
  assert.equal(store.GetCollection(groups[255].id).displayName, "Group 255");
  services.update({...snapshot, collections: groups});
  unavailable();
  assert.throws(() => row.apps.has(11));
  assert.deepEqual(calls, []);
});

test("collections support confirmation-gated local sync via NewUnsavedCollection, AddApps and Save", async t => {
  let allow = true;
  const {collectionStore: store, services, calls} = setup(t, snapshot, (method, args) => {
    assert.equal(method, "collection_sync_local");
    if (!allow) return false;
    return {ok: true, id: args.name === group.name ? "0" : "64", count: args.appids.length, name: args.name};
  });

  // 1. Draft creation + AddApps deduplication + Save -> collection_sync_local
  const draft = store.NewUnsavedCollection("  Tech Picks  ", undefined, [game]);
  assert.equal(draft.displayName, "Tech Picks");
  assert.equal(draft.bIsDynamic, false);
  assert.equal(draft.apps.has(game.appid), true);
  assert.equal(draft.apps.has(shortcut.appid), false);
  draft.AddApps([shortcut, game.appid]);
  assert.equal(draft.apps.has(shortcut.appid), true);
  assert.equal(await draft.Save(), true);
  assert.equal(draft.id, "64");
  assert.equal(store.GetCollection("64")?.displayName, "Tech Picks");
  assert.equal(store.GetCollection("64")?.apps.has(shortcut.appid), true);
  assert.deepEqual(calls.at(-1), ["collection_sync_local", {
    name: "Tech Picks",
    appids: [game.appid, shortcut.appid],
  }]);

  // 2. Existing collection AddApps + Save (does not mutate independent handle)
  const row = store.GetCollection("0");
  const sibling = store.GetCollection("0");
  row.AddApps([shortcut]);
  assert.equal(row.apps.has(shortcut.appid), true);
  assert.equal(sibling.apps.has(shortcut.appid), false);
  assert.equal(await row.Save(), true);
  assert.deepEqual(calls.at(-1), ["collection_sync_local", {
    name: group.name,
    appids: [game.appid, shortcut.appid],
  }]);

  // 3. User denial fails cleanly via bridge.failure
  allow = false;
  await assert.rejects(draft.Save());

  // 4. Name and appid validation fail closed without RPCs
  const before = calls.length;
  for (const badName of ["", "   ", "x".repeat(129), "bad\0name", "line\nbreak", 123, null]) {
    assert.throws(() => store.NewUnsavedCollection(badName, undefined, [game]));
  }
  assert.throws(() => store.NewUnsavedCollection("BadApps", undefined, [{appid: 0}]));
  assert.throws(() => draft.AddApps(["not-an-id"]));
  assert.throws(() => draft.AddApps("not-an-array"));
  assert.equal(calls.length, before);

  // 5. Read-only mode and revoked sessions block all writes
  services.update({readOnly: true});
  assert.throws(() => store.NewUnsavedCollection("Blocked", undefined, [game]));
  assert.throws(() => draft.AddApps([game]));
  await assert.rejects(draft.Save());
  services.update({accountScope: null});
  await assert.rejects(row.Save());
  assert.equal(calls.length, before);
});

test("shortcut creation and controller configuration use explicit arguments", async t => {
  const {Apps, Input, calls} = setup(t, {}, method => {
    if (method === "add_shortcut") return shortcut.appid;
    if (method === "get_controller_config") return {bConfigurationEnabled: true, nControllerType: 4};
    return true;
  });
  const id = await Apps.AddShortcut("B", "/usr/bin/binary", "/var/home/armada/folder", "--test");
  assert.throws(() => Apps.AddShortcut("B", "binary", "folder", "--test"));
  const template = "template://controller_neptune_gamepad.vdf";
  const cfg = await Input.GetConfigForAppAndController(id, 0);
  assert.equal(cfg.nControllerType, 4);
  await Input.SetSelectedConfigForApp(id, 0, template, false, 0);
  assert.throws(() => Input.SetSelectedConfigForApp(id, 0, "file:///input", false, 0));
  assert.throws(() => Input.GetConfigForAppAndController(id, 16));
  assert.deepEqual(calls, [
    ["add_shortcut", {name: "B", exe: "/usr/bin/binary", start_dir: "/var/home/armada/folder", launch_options: "--test"}],
    ["get_controller_config", {appid: shortcut.appid, index: 0}],
    ["set_controller_config", {appid: shortcut.appid, index: 0, template}],
  ]);
});

test("tool and resolution reads distinguish empty results from unavailable capabilities", async t => {
  const {Apps, Settings, calls} = setup(t, {}, (method, args) => {
    if (method === "get_compat_tools") return args.appid ? [] : undefined;
    if (method === "get_resolution") return null;
    if (method === "set_compat_tool") return {ok: true, appid: args.appid, tool_name: args.tool};
    if (method === "set_resolution") return {ok: true, appid: args.appid, resolution: args.resolution};
    if (method === "set_launch_options") return {ok: true, appid: args.appid};
    return true;
  });
  await assert.rejects(Settings.GetGlobalCompatTools());
  assert.deepEqual(await Apps.GetAvailableCompatTools(11), []);
  assert.equal(await Apps.GetResolutionOverrideForApp(11), null);
  await Apps.SpecifyCompatTool(11, "");
  await Apps.SetAppResolutionOverride(11, "Default");
  assert.equal(await Apps.GetResolutionOverrideForApp(11), "Default");
  await Apps.SetAppLaunchOptions(11, "MANGOHUD=1 %command%");
  assert.deepEqual(calls.slice(-3), [
    ["set_compat_tool", {appid: 11, tool: ""}],
    ["set_resolution", {appid: 11, resolution: "Default"}],
    ["set_launch_options", {appid: 11, launch_options: "MANGOHUD=1 %command%", shortcut: false}],
  ]);
});

test("changing account prevents pending writes from crossing the boundary", async t => {
  let complete;
  const {Apps, calls, services} = setup(t, {accountScope: "old"},
    () => new Promise(resolve => { complete = resolve; }));
  const pending = Apps.SpecifyCompatTool(11, "example");
  const queued = Apps.SetAppLaunchOptions(11, "new");
  services.update({accountScope: "new", apps: [game]});
  complete(true);
  await assert.rejects(pending);
  await assert.rejects(queued);
  assert.throws(() => Apps.SetAppLaunchOptions(11, "later"));
  assert.equal(calls.length, 1);
});

test("running overlays expire without corrupting the public library row", async t => {
  const base = {...game, resolution: "Default"};
  const live = {...game, display_name: "Live", installed: false, resolution: "Native"};
  const {services, Apps, appStore, router, calls} = setup(t, {apps: [base, shortcut], game: live});
  const read = () => Apps.GetResolutionOverrideForApp(11);
  assert.equal(await read(), "Native");
  assert.equal(router.MainRunningApp.display_name, "Live");
  services.update({viewedAppId: shortcut.appid});
  assert.equal(await read(), "Native");
  services.update({game: shortcut});
  assert.equal(router.MainRunningApp.appid, shortcut.appid);
  const old = appStore.GetAppOverviewByAppID(11);
  assert.equal(old.display_name, "A");
  assert.equal(old.GetPerClientData("local").installed, true);
  assert.equal(await read(), "Default");
  services.update({game: null});
  assert.equal(router.MainRunningApp, undefined);
  assert.deepEqual(calls, []);
});

test("unknown overrides stay unknown despite screen, settings or prior values", async t => {
  const {services, Apps, calls} = setup(t, {
    game: {...game, resolution: "Native"}, apps: [{...game, resolution: "Default"}],
    screen: {width: 1600, height: 900, uiScale: 2},
    settings: {gamescope_game_resolution_global: "1280x720"},
  }, () => undefined);
  const read = () => Apps.GetResolutionOverrideForApp("11");
  assert.equal(await read(), "Native");
  services.update({game});
  await assert.rejects(read());
  assert.deepEqual(calls, [["get_resolution", {appid: 11}]]);
  services.update({game: {...game, resolution: null}});
  assert.equal(await read(), null);
  services.update({apps: [{...game, resolution: "800x600"}]});
  assert.equal(await read(), "800x600");
  assert.equal(calls.length, 1);
});

test("cached and asynchronous resolution readers enforce identical dimensions", async t => {
  let reply;
  const {Apps, services, calls} = setup(t, {}, () => reply);
  const read = () => Apps.GetResolutionOverrideForApp(11);
  for (const invalid of [0, -1, true, false, {}, [], "01", "4294967296"]) {
    assert.throws(() => Apps.GetResolutionOverrideForApp(invalid));
  }
  assert.equal(calls.length, 0);
  for (const value of [null, "Native", "Default", "1x1", "65535x65535",
    "", " 1x1", "01x1", "1x0", "1X2", "65536x1", "1x65536", "1x1\n", "1x2 extra", [], {}, false, 1080]) {
    const valid = [null, "Native", "Default", "1x1", "65535x65535"].includes(value);
    reply = value;
    for (const current of [game, {...game, resolution: value}]) {
      services.update({game: current});
      if (valid) assert.equal(await read(), value);
      else await assert.rejects(read());
    }
  }
  assert.ok(calls.every(([method]) => method === "get_resolution"));
});

test("late override reads cannot survive game, catalog, account or disposal changes", async t => {
  let finish;
  const {Apps, services} = setup(t, {accountScope: "one"},
    () => new Promise(resolve => { finish = resolve; }));
  const read = () => Apps.GetResolutionOverrideForApp(11);
  const delayed = read();
  services.update({game: shortcut});
  services.update({game: {...game, resolution: "Default"}});
  finish("Native");
  await assert.rejects(delayed);
  assert.equal(await read(), "Default");
  const local = read();
  services.update({apps: [game]});
  await assert.rejects(local);
  const cross = read();
  services.update({accountScope: "two", game, apps: [game]});
  finish("Native");
  await assert.rejects(cross);
  const final = read();
  services.dispose();
  finish(null);
  await assert.rejects(final);
});
test("restricted rows never reveal an override or issue a read", async t => {
  const {Apps, services, calls} = setup(t);
  for (const key of ["private", "hidden"]) {
    const restricted = {...game, [key]: true, resolution: "Native"};
    services.update({game: restricted});
    await assert.rejects(Apps.GetResolutionOverrideForApp(11));
    services.update({game: null, apps: [restricted]});
    await assert.rejects(Apps.GetResolutionOverrideForApp(11));
  }
  assert.deepEqual(calls, []);
});

test("catalog supersession does not resurrect an older running projection", async t => {
  const {Apps, services, router} = setup(t, {game: {...game, display_name: "Old", resolution: "Native"}});
  services.update({apps: [{...game, display_name: "Fresh", resolution: "640x480"}]});
  assert.equal(router.MainRunningApp.display_name, "Fresh");
  assert.equal(await Apps.GetResolutionOverrideForApp(11), "640x480");
  services.update({apps: []});
  assert.equal(router.MainRunningApp, undefined);
  await assert.rejects(Apps.GetResolutionOverrideForApp(11));
});

test("loginStore exposes logged-in Aurora account fields and clears on logout or account switch", t => {
  const account = {accountName: "odin_player", steamId: "76561198000012345"};
  const {services, loginStore, collectionStore} = setup(t, {account, apps: [game, shortcut]});
  assert.equal(loginStore.m_strAccountName, "odin_player");
  assert.equal(loginStore.accountName, "odin_player");
  assert.equal(loginStore.strAccountName, "odin_player");
  assert.equal(loginStore.m_steamid, "76561198000012345");
  assert.deepEqual(collectionStore.allGamesCollection.allApps.map(a => a.appid), [game.appid, shortcut.appid]);

  // Language-only update preserves loginStore.
  services.update({language: "english"});
  assert.equal(loginStore.m_strAccountName, "odin_player");
  assert.equal(loginStore.m_steamid, "76561198000012345");

  // Logout (account: null) clears loginStore and revokes collection preview immediately.
  services.update({account: null});
  assert.equal(loginStore.m_strAccountName, undefined);
  assert.equal(loginStore.accountName, undefined);
  assert.equal(loginStore.strAccountName, undefined);
  assert.equal(loginStore.m_steamid, undefined);
  assert.equal(collectionStore.allGamesCollection, undefined);
});

test("loginStore clears on account switch and rejects invalid or logged-out accounts", t => {
  const accountA = {accountName: "player_a", steamId: "76561198000000001"};
  const accountB = {accountName: "player_b", steamId: "76561198000000002"};
  const {services, loginStore} = setup(t, {account: accountA, apps: [game]});
  assert.equal(loginStore.m_strAccountName, "player_a");
  assert.equal(loginStore.m_steamid, "76561198000000001");

  // Switching to a different account revokes the mounted view rather than exposing account B.
  services.update({account: accountB});
  assert.equal(loginStore.m_strAccountName, undefined);
  assert.equal(loginStore.accountName, undefined);
  assert.equal(loginStore.strAccountName, undefined);
  assert.equal(loginStore.m_steamid, undefined);
  services.dispose();

  for (const bad of [
    undefined,
    null,
    {},
    {accountName: "", steamId: "76561198000000001"},
    {accountName: "   ", steamId: "76561198000000001"},
    {accountName: "bad\u202ename", steamId: "76561198000000001"},
  ]) {
    const view = setup(t, {account: bad, apps: [game]});
    assert.equal(view.loginStore.m_strAccountName, undefined);
    assert.equal(view.loginStore.m_steamid, undefined);
    view.services.dispose();
  }
});

test("GameSessions, System, SystemNetworkStore and Browser stubs expose snapshots and forward OpenURL", async t => {
  const {services, calls, SteamClient, SystemNetworkStore} = setup(t, {}, () => true);
  const lifetimes = [];
  const netEvents = [];
  const sub1 = SteamClient.GameSessions.RegisterForAppLifetimeNotifications(evt => lifetimes.push(evt));
  const sub2 = SteamClient.System.Network.RegisterForDeviceChanges(state => netEvents.push(state));

  assert.equal(SystemNetworkStore.isOnline, true);
  assert.deepEqual(await SteamClient.System.GetSystemInfo(), {});

  services.update({
    appLifetime: {unAppID: 620, nInstanceID: 1, bRunning: true},
    networkState: {bHasInternetConnection: false, bHasNetworkConnection: true},
    systemInfo: {sOSName: "AuroraOS"},
  });
  assert.deepEqual(lifetimes, [{unAppID: 620, nInstanceID: 1, bRunning: true}]);
  assert.deepEqual(netEvents, [{bHasInternetConnection: false, bHasNetworkConnection: true}]);
  assert.equal(SystemNetworkStore.isOnline, false);
  assert.equal(SystemNetworkStore.hasNetworkConnection, true);
  assert.deepEqual(await SteamClient.System.Network.GetSystemState(),
    {bHasInternetConnection: false, bHasNetworkConnection: true});
  assert.deepEqual(await SteamClient.System.GetSystemInfo(), {sOSName: "AuroraOS"});

  await SteamClient.Browser.OpenURL("https://example.com/docs");
  assert.deepEqual(calls, [["open_external_url", {url: "https://example.com/docs"}]]);
  assert.throws(() => SteamClient.Browser.OpenURL("javascript:alert(1)"));

  sub1.unregister();
  sub2.unregister();
});

test("window.securitystore tracks lockScreenActive live and window.App exposes init flags", async t => {
  const {services, securitystore, App, calls} = setup(t, {lockScreenActive: true});
  assert.equal(securitystore.IsLockScreenActive(), true);
  assert.equal(securitystore.BIsLockScreenActive(), true);
  assert.equal(securitystore.IsScreenLocked(), true);
  assert.equal(App.BFinishedInitBeforeLogin(), true);
  assert.equal(App.BFinishedInitStageOne(), true);
  await App.WaitForServicesInitialized();

  // Read-only securitystore cannot be mutated.
  assert.throws(() => { securitystore.IsLockScreenActive = () => false; });

  // Unrelated updates preserve lockScreenActive.
  services.update({language: "english"});
  assert.equal(securitystore.IsLockScreenActive(), true);

  // Live unlock & re-lock updates propagate immediately.
  services.update({lockScreenActive: false});
  assert.equal(securitystore.IsLockScreenActive(), false);
  assert.equal(securitystore.BIsLockScreenActive(), false);
  assert.equal(securitystore.IsScreenLocked(), false);

  services.update({lockScreenActive: 1});
  assert.equal(securitystore.IsLockScreenActive(), true);

  // Disposal removes globals and rejects late WaitForServicesInitialized.
  services.dispose();
  assert.equal(window.securitystore, undefined);
  await assert.rejects(App.WaitForServicesInitialized());
  assert.deepEqual(calls, []);
});

test("B2 Router, appStore, collectionStore RemoveApps and read-only system shims", async t => {
  const {services, router, SteamClient, appStore, collectionStore, calls, notices} = setup(t, {
    accountScope: "acct_b2",
    game: {appid: 70300, display_name: "VVVVVV"},
    apps: [
      {appid: 70300, display_name: "VVVVVV", installed: true},
      {appid: 2147483649, display_name: "Custom Shortcut", app_type: 0x40000000, installed: true},
    ],
    collections: [{id: "col_1", name: "Favorites", appids: [70300, 2147483649]}],
    audioState: {activeOutputDevice: "HDMI", outputDevices: ["HDMI", "Headphones"], volume: 0.75, muted: false},
  }, method => (method === "collection_sync_local" ? {ok: true, id: "col_1"} : true));

  // Router.RunningApps & navigation helpers
  assert.equal(router.RunningApps.length, 1);
  assert.equal(router.RunningApps[0].appid, 70300);
  await router.NavigateToRunningApp();
  assert.deepEqual(calls.at(-1), ["navigate_app", {appid: 70300}]);
  router.NavigateToLibraryTab();
  router.OpenSideMenu(0);
  router.NavigateToStore();
  assert.ok(notices.some(n => n.type === "warning" && n.message.includes("Router.NavigateToStore")));

  // appStore extensions
  assert.equal(appStore.allApps.length, 2);
  assert.equal(appStore.m_mapApps.get(70300)?.display_name, "VVVVVV");
  assert.equal(appStore.GetAppOverviewByGameID(70300)?.display_name, "VVVVVV");
  const shortcutGameId = String((BigInt(2147483649) << 32n) | 0x02000000n);
  assert.equal(appStore.GetAppOverviewByGameID(shortcutGameId)?.display_name, "Custom Shortcut");
  assert.equal(appStore.GetAppOverviewByGameID("bad-gameid"), undefined);

  // collectionStore userCollections, allCollections & RemoveApps
  assert.equal(collectionStore.userCollections.length, 1);
  assert.equal(collectionStore.allCollections.length, 1);
  const fav = collectionStore.GetCollection("col_1");
  assert.equal(fav.apps.has(70300), true);
  assert.equal(fav.apps.has(2147483649), true);
  fav.RemoveApps([2147483649]);
  assert.equal(fav.apps.has(2147483649), false);
  await fav.Save();
  assert.deepEqual(calls.at(-1), ["collection_sync_local", {name: "Favorites", appids: [70300]}]);

  // SystemAudioStore, NotificationStore, SteamClient.Window, Storage, key/gameAction events
  assert.equal(window.SystemAudioStore.activeOutputDevice, "HDMI");
  assert.deepEqual([...window.SystemAudioStore.outputDevices], ["HDMI", "Headphones"]);
  assert.equal(window.SystemAudioStore.volume, 0.75);
  assert.equal(window.SystemAudioStore.muted, false);
  assert.deepEqual([...window.NotificationStore.m_rgNotificationToasts], []);
  assert.equal(window.NotificationStore.BHasUnseenNotifications(), false);
  const dims = await SteamClient.Window.GetWindowDimensions();
  assert.ok(dims.width > 0 && dims.height > 0);
  assert.equal(await SteamClient.Window.IsWindowMinimized(), false);

  const subKey = SteamClient.System.ReportSystemKeyEvents(() => {});
  const subStart = SteamClient.Apps.RegisterForGameActionStart(() => {});
  const subEnd = SteamClient.Apps.RegisterForGameActionEnd(() => {});
  subKey.unregister();
  subStart.unregister();
  subEnd.unregister();

  services.dispose();
  assert.equal(window.SystemAudioStore, undefined);
  assert.equal(window.NotificationStore, undefined);
});

test("W52 Decky native mute and configured HUD snapshots agree through change and revoke", async t => {
  const {services, System, SystemAudioStore: store, calls} = setup(t, {
    accountScope: "acct_live",
    audioState: {bMuted: true, bUiNavSounds: true},
    perfState: {nOverlayLevel: 4, bAllowTearing: false, nRefreshRateHz: 60},
  });
  const audio = [], hud = [];
  const a = System.Audio.RegisterForStateChanges(s => audio.push([s.bMuted, s.muted]));
  const p = System.Perf.RegisterForStateChanges(s => hud.push(s.nOverlayLevel));
  await flush(); // Initial subscription delivery is intentionally deferred.
  assert.equal(store.muted, true);
  assert.equal(store.bMuted, true);
  assert.deepEqual(audio, [[true, true]]);
  assert.deepEqual(hud, [4]);
  services.update({audioState: {bUiNavSounds: true, muted: false},
    perfState: {nOverlayLevel: 0, bAllowTearing: false, nRefreshRateHz: 60}});
  assert.equal(store.muted, false);
  assert.equal(store.bMuted, false);
  // Alias-only spelling of the same accepted observation is not a change.
  services.update({audioState: {bMuted: false, bUiNavSounds: true}});
  assert.deepEqual(audio, [[true, true], [false, false]]);
  assert.deepEqual(hud, [4, 0]);
  services.update({game: shortcut, audioState: {bUiNavSounds: true},
    perfState: {bAllowTearing: false, nRefreshRateHz: 60}});
  assert.equal(store.muted, undefined);
  assert.equal(store.bMuted, undefined);
  assert.deepEqual(audio, [[true,true], [false,false], [undefined,undefined]]);
  assert.deepEqual(hud, [4, 0, undefined]);
  services.update({audioState: {bUiNavSounds: true, bMuted: "false"},
    perfState: {nOverlayLevel: 5, bAllowTearing: false, nRefreshRateHz: 60}});
  assert.equal(audio.length, 3);
  assert.equal(hud.length, 3);
  // Current fresh native observation can be false or true, but not inferred.
  services.update({audioState: {bUiNavSounds: true, bMuted: true},
    perfState: {nOverlayLevel: 2, bAllowTearing: false, nRefreshRateHz: 60}});
  assert.deepEqual(audio.at(-1), [true, true]);
  assert.equal(hud.at(-1), 2);
  a.unregister(); p.unregister();
  services.update({audioState: {bMuted: false}, perfState: {nOverlayLevel: 3}});
  assert.deepEqual(audio.at(-1), [true, true]);
  assert.equal(hud.at(-1), 2);
  services.dispose();
  services.update({audioState: {bMuted: true}});
  assert.equal(store.muted, undefined);
  assert.equal(window.SystemAudioStore, undefined);
  assert.deepEqual(calls, []);
});

test("W26 SteamGridDB artwork, ProtonDB/HLTB metadata, TabMaster local removal/delete and OpenFileDialog", async t => {
  const {services, SteamClient, appStore, collectionStore, calls} = setup(t, {
    accountScope: "acct_w26",
    apps: [
      {
        appid: 70300,
        display_name: "VVVVVV",
        installed: true,
        minutes_playtime_forever: 245,
        rt_last_time_played: 1700000100,
        size_on_disk: 134217728,
        steam_deck_compat_category: 3,
      },
      {appid: 620, display_name: "Portal 2", installed: false},
    ],
    collections: [{id: "col_tab", name: "TabMaster Shelf", appids: [70300, 620]}],
  }, async (method, args) => {
    if (method === "set_custom_artwork") return {ok: true, path: "/data/aurora/custom-art/70300/capsule.png"};
    if (method === "clear_custom_artwork") return {ok: true, removed: true};
    if (method === "collection_remove_apps") return {ok: true, id: "col_tab", count: 1};
    if (method === "collection_delete_local") return {ok: true, deleted: true};
    if (method === "open_file_picker") return {path: "/run/media/odin/sd", realpath: "/run/media/odin/sd"};
    return true;
  });

  // ProtonDB / HLTB / PlayTime fields on AppOverview
  const vvv = appStore.GetAppOverviewByAppID(70300);
  assert.equal(vvv.minutes_playtime_forever, 245);
  assert.equal(vvv.rt_last_time_played, 1700000100);
  assert.equal(vvv.size_on_disk, "134217728");
  assert.equal(vvv.steam_deck_compat_category, 3);
  const p2 = appStore.GetAppOverviewByAppID(620);
  assert.equal(p2.minutes_playtime_forever, 0);
  assert.equal(p2.size_on_disk, "0");
  assert.equal(p2.steam_deck_compat_category, 0);

  // SteamGridDB SetCustomArtworkForApp / ClearCustomArtworkForApp
  const artRes = await SteamClient.Apps.SetCustomArtworkForApp(70300, "iVBORw0KGgo=", "png", 0);
  assert.equal(artRes.ok, true);
  assert.deepEqual(calls.at(-1), ["set_custom_artwork", {appid: 70300, data: "iVBORw0KGgo=", ext: "png", asset_type: 0}]);
  const clrRes = await SteamClient.Apps.ClearCustomArtworkForApp(70300, 0);
  assert.equal(clrRes.ok, true);
  assert.deepEqual(calls.at(-1), ["clear_custom_artwork", {appid: 70300, asset_type: 0}]);
  assert.throws(() => SteamClient.Apps.SetCustomArtworkForApp(0, "iVBORw0KGgo="));
  assert.throws(() => SteamClient.Apps.SetCustomArtworkForApp(70300, ""));

  // TabMaster RemoveAppsFromCollection & DeleteCollection
  await collectionStore.RemoveAppsFromCollection("TabMaster Shelf", [620]);
  assert.deepEqual(calls.at(-1), ["collection_remove_apps", {name: "TabMaster Shelf", appids: [620]}]);
  assert.equal(collectionStore.GetCollection("col_tab").apps.has(620), false);
  await collectionStore.DeleteCollection("col_tab");
  assert.deepEqual(calls.at(-1), ["collection_delete_local", {name: "TabMaster Shelf"}]);
  assert.equal(collectionStore.GetCollection("col_tab"), undefined);

  // SteamClient.System.OpenFileDialog
  const picked = await SteamClient.System.OpenFileDialog({
    bSelectFolder: true,
    strInitialFile: "/run/media/odin/sd",
  });
  assert.equal(picked.path, "/run/media/odin/sd");
  assert.deepEqual(calls.at(-1), ["open_file_picker", {
    selectionType: 1,
    startPath: "/run/media/odin/sd",
    includeFiles: false,
    includeFolders: true,
    validFileExtensions: [],
    defaultHidden: false,
    allowAllFiles: true,
  }]);

  services.dispose();
});


test("per-game launch options use current public facts, preserve empty, and reject late/unsafe replies", async t => {
  let answer, finish;
  const {Apps,services,calls,appDetailsStore} = setup(t, {}, () =>
    answer === "defer" ? new Promise(resolve => {finish=resolve;}) : answer);
  const read = () => Apps.GetLaunchOptionsForApp(game.appid);
  answer = "MANGOHUD=1 %command%"; assert.equal(await read(), answer);
  assert.deepEqual(calls.at(-1), ["get_launch_options",{appid:game.appid}]);
  services.update({game:{...game,launch_options:""}});
  let n=calls.length; assert.equal(await Apps.GetAppLaunchOptions(11),""); assert.equal(calls.length,n);
  for (const value of ["token=synthetic", "a\nb", "x".repeat(2049), "界".repeat(683), null]) {
    services.update({game:{...game,launch_options:value}});
    await assert.rejects(read()); assert.equal(calls.length,n);
    assert.equal(appDetailsStore.GetAppDetails(11).strLaunchOptions,undefined);
  }
  services.update({apps:[{...game,private:true}],game:{...game,launch_options:"private"}});
  await assert.rejects(read()); assert.equal(calls.length,n);
  services.update({apps:[game,shortcut],game});
  answer="defer"; const stale=read(); services.update({game:shortcut}); finish("old");
  await assert.rejects(stale);
  answer=""; assert.equal(await read(),"");
  answer="defer";const staleAfterWrite=read();
  answer={ok:true,appid:11,launch_options:"fresh"};
  await Apps.SetAppLaunchOptions(11,"fresh");
  finish("old");await assert.rejects(staleAfterWrite);assert.equal(await read(),"fresh");
});

test("boolean acknowledgements trigger readback, wrong-app or late setters cannot seed another game", async t => {
  let receipt=true, finish;
  const {Apps,services,calls,appDetailsStore}=setup(t,{game:{...game,resolution:"Native",launch_options:"before"}},
    (method)=>method==="get_resolution" ? "1280x720" : method==="get_launch_options" ? "confirmed"
      : receipt==="defer" ? new Promise(resolve=>{finish=resolve;}) : receipt);
  await Apps.SetAppResolutionOverride(11,"Default");
  assert.equal(await Apps.GetResolutionOverrideForApp(11),"1280x720");
  assert.equal(calls.at(-1)[0],"get_resolution");
  await Apps.SetAppLaunchOptions(11,"requested");
  assert.equal(appDetailsStore.GetAppDetails(11).strLaunchOptions,undefined);
  assert.equal(await Apps.GetLaunchOptionsForApp(11),"confirmed");
  receipt={ok:true,appid:11,launch_options:"as saved"};
  await Apps.SetAppLaunchOptions(11,"requested");const n=calls.length;
  assert.equal(await Apps.GetLaunchOptionsForApp(11),"as saved");
  assert.equal(appDetailsStore.GetAppDetails(11).strLaunchOptions,"as saved");
  assert.equal(calls.length,n);
  receipt={ok:true,appid:12,resolution:"Native"};await assert.rejects(Apps.SetAppResolutionOverride(11,"Default"));
  receipt="defer";const old=Apps.SetAppLaunchOptions(11,"old write");services.update({game:shortcut});
  finish({ok:true,appid:11,launch_options:"old write"});await assert.rejects(old);
  assert.equal(await Apps.GetLaunchOptionsForApp(shortcut.appid),"");
});

test("shortcut reload is a scoped read; only verified running switches emit end then start, once", async t => {
  const item={appid:shortcut.appid,name:"Fixture",exe:"/test/game",start_dir:"",launch_options:"",icon:"",plugin:"Fixture"};
  let answer=[item],finish;
  const {Apps,services,calls}=setup(t,{},()=>answer==="defer" ? new Promise(resolve=>{finish=resolve;}):answer);
  const events=[];
  const a=Apps.RegisterForGameActionStart(id=>events.push(["start",id]));
  const b=Apps.RegisterForGameActionEnd(id=>events.push(["end",id]));
  const p=Apps.ReloadPluginShortcuts();const same=Apps.ReloadPluginShortcuts();
  assert.equal(p,same);
  const list=await p;assert.ok(Object.isFrozen(list)&&Object.isFrozen(list[0]));
  assert.deepEqual(calls,[["reload_plugin_shortcuts",{}]]);
  services.update({viewedAppId:shortcut.appid});
  services.update({game});assert.deepEqual(events,[]);
  services.update({game:shortcut});services.update({game:shortcut});services.update({game:null});
  assert.deepEqual(events,[["end",game.appid],["start",shortcut.appid],["end",shortcut.appid]]);
  a.unregister();b.unregister();services.update({game});
  answer=[item,item];await assert.rejects(Apps.ReloadPluginShortcuts());
  answer="defer"; const late=Apps.ReloadPluginShortcuts();services.update({game:shortcut});
  finish([item]);await assert.rejects(late);
  assert.deepEqual(calls.map(([name])=>name),Array(3).fill("reload_plugin_shortcuts"));
});

test("Tech filters only disclosed games; an exact snapshot match syncs locally with no RPC", async t => {
  const {collectionStore:store,calls}=setup(t,{...snapshot,apps:[game,{appid:22,display_name:"  "},shortcut]});
  assert.deepEqual(store.allGamesCollection.allApps.map(row=>row.appid),[game.appid,shortcut.appid]);
  assert.equal(store.GetUserCollectionsByName("  LIBRARY ")[0].id,group.id);
  const draft=store.NewUnsavedCollection(group.name,undefined,[game]);
  assert.throws(()=>draft.AddApps([22]));assert.throws(()=>draft.AddApps([999]));
  assert.throws(()=>store.NewUnsavedCollection("other",undefined,[999]));
  assert.equal(await draft.Save(),true);assert.equal(draft.id,group.id);
  assert.equal(await draft.Save(),true);assert.equal(calls.length,0);
  const subset=store.NewUnsavedCollection("Installed games",{installed:true,app_type:1});
  assert.equal(subset.apps.has(game.appid),true);assert.equal(subset.apps.has(shortcut.appid),false);
  const picked=store.NewUnsavedCollection("Subset",{appids:[shortcut.appid]},[game,shortcut]);
  assert.equal(picked.apps.has(game.appid),false);assert.equal(picked.apps.has(shortcut.appid),true);
  for (const invalid of [{appids:[22]},{installed:"yes"},{dynamic:true},()=>true]) {
    assert.throws(()=>store.NewUnsavedCollection("Unsupported",invalid));
  }
  assert.equal(calls.length,0);
});

test("Tech coalesces identical pending proposals, keeps concurrent edits, and checks confirmation receipts", async t => {
  let finish;
  const {collectionStore:store,calls}=setup(t,snapshot,()=>new Promise(resolve=>{finish=resolve;}));
  const draft=store.NewUnsavedCollection("Tech test",undefined,[game,shortcut]);
  const first=draft.Save(), same=draft.Save(); assert.equal(calls.length,1);
  draft.RemoveApps([game]); finish({ok:true,id:"t",name:"Tech test",count:2}); await Promise.all([first,same]);
  assert.equal(draft.apps.has(game.appid),false);
  let seq=draft.Save();assert.deepEqual(calls.at(-1),["collection_sync_local",{name:"Tech test",appids:[shortcut.appid]}]);
  finish({ok:true,id:"t",saved:false,requiresNativeReview:true}); await assert.rejects(seq);
  for (const receipt of [{ok:true,id:"wrong"},{ok:true,id:"t",count:2},{ok:true,id:"t",name:"foreign"}]) {
    seq=draft.Save();finish(receipt);await assert.rejects(seq);
  }
  seq=draft.Save();finish({ok:true,id:"t",count:1});await seq;
  assert.equal(store.GetCollection("t").apps.has(game.appid),false);
  const rejected=draft.Delete();finish({ok:true,deleted:false});await assert.rejects(rejected);
  assert.equal(store.GetCollection("t").displayName,"Tech test");
  const one=draft.Delete(),two=store.DeleteCollection("t"); const n=calls.length;
  finish({ok:true,deleted:true,id:"t",name:"Tech test"});await Promise.all([one,two]);
  assert.equal(await draft.Delete(),true);assert.equal(await store.DeleteCollection("t"),true);
  assert.equal(calls.length,n);assert.equal(store.GetCollection("t"),undefined);
  assert.ok(calls.every(([name])=>["collection_sync_local","collection_delete_local"].includes(name)));
});

test("a late collection receipt cannot edit its replacement or create an idempotence tombstone", async t => {
  let finish;
  const {services,collectionStore:store,calls}=setup(t,snapshot,()=>new Promise(resolve=>{finish=resolve;}));
  const late=store.DeleteCollection(group.id);
  services.update({...snapshot,collections:[{...group,appids:[shortcut.appid]}]});
  finish({ok:true,id:group.id,deleted:true});await assert.rejects(late);
  assert.equal(store.GetCollection(group.id).apps.has(shortcut.appid),true);
  assert.equal(calls.length,1);
});

test("NewUnsavedCollection assigns provisional local ID before Save and switches to authoritative host ID on Save", async t => {
  const {collectionStore:store,calls}=setup(t,snapshot,async (method, args)=>{
    if (method==="collection_sync_local") return {ok:true,id:"shelf-42",name:args.name,count:args.appids.length};
    return true;
  });
  const draft=store.NewUnsavedCollection("Offline Tech",undefined,[game]);
  assert.match(draft.id, /^aurora-local-pending-\d+$/);
  assert.equal(store.GetCollection(draft.id), undefined);
  await assert.rejects(draft.Delete());
  assert.equal(calls.length, 0);
  assert.equal(await draft.Save(), true);
  assert.equal(draft.id, "shelf-42");
  assert.equal(store.GetCollection("shelf-42").displayName, "Offline Tech");
  assert.deepEqual(calls, [["collection_sync_local", {name:"Offline Tech", appids:[game.appid]}]]);
});

// P03b.01/.02/.03 + P04b: Steam-parity default mode (strictConsent === false)
// permits standalone %command% tokens in shortcut launch options while keeping
// strictConsent === true/omitted fail-closed and blocking embedded/traversal/
// control-char/shell/Steam-recursion tricks in every mode.
test("Steam-parity shortcut launch options allow standalone %command% while strict mode and unsafe tricks stay rejected", async t => {
  const {Apps, router, calls} = setup(t, {strictConsent: false}, (method, args) => {
    if (method === "add_shortcut") return 0xf0012346;
    if (method === "set_launch_options") return {ok: true, appid: args.appid, launch_options: args.launch_options};
    return true;
  });

  const validSamples = [
    "FOO=1 %command%",
    'wrapper %command% "/home/deck/roms/Sonic & Knuckles.md"',
    '"%command%"',
    "ARMADA_EMU=1 %COMMAND% --fullscreen",
  ];
  for (const opts of validSamples) {
    const added = await Apps.AddShortcut("Emulator Game", "/usr/bin/flatpak", "/home/deck", opts);
    assert.equal(added, 0xf0012346);
    assert.equal(calls.at(-1)[0], "add_shortcut");
    assert.equal(calls.at(-1)[1].launch_options, opts);

    await Apps.SetShortcutLaunchOptions(shortcut.appid, opts);
    assert.deepEqual(calls.at(-1), ["set_launch_options", {
      appid: shortcut.appid,
      launch_options: opts,
      shortcut: true,
    }]);

    await Apps.UpdateShortcut(shortcut.appid, {launch_options: opts});
    assert.deepEqual(calls.at(-1), ["update_shortcut", {
      appid: shortcut.appid,
      launch_options: opts,
    }]);
  }

  for (const unsafe of [
    "/home/deck/%command%",
    "FOO=%command%",
    "%command% %command%",
    "steam %command%",
    "/usr/bin/steam %command%",
    "aurora %command%",
    "FOO=1 %command% ../etc/passwd",
    "FOO=1 %command%\0",
    "FOO=1 %command%\nrm -rf /",
    "FOO=1 %command% ; id",
    "FOO=1 %command% && id",
    "FOO=1 %command% $(id)",
    "FOO=1 %command% /run/vela-npu/power/mode",
    '"unterminated %command%',
  ]) {
    assert.throws(
      () => Apps.AddShortcut("Bad Game", "/usr/bin/flatpak", "/home/deck", unsafe),
      {name: "TypeError", message: "Invalid shortcut launch options"},
      `AddShortcut must reject ${JSON.stringify(unsafe)}`,
    );
    assert.throws(
      () => Apps.SetShortcutLaunchOptions(shortcut.appid, unsafe),
      {name: "TypeError", message: "Invalid shortcut launch options"},
      `SetShortcutLaunchOptions must reject ${JSON.stringify(unsafe)}`,
    );
  }

  // P01a.06: NavigateToExternalWeb preserves loopback yacd URL with SPA hash fragment.
  const yacd = "http://127.0.0.1:9090/ui/yacd/#/proxies?hostname=127.0.0.1&port=9090";
  await router.NavigateToExternalWeb(yacd);
  assert.deepEqual(calls.at(-1), ["open_external_url", {url: yacd}]);

  // Explicit strictConsent === true keeps %command% rejected on shortcuts.
  const strict = setup(t, {strictConsent: true}, () => true);
  for (const cmd of ["FOO=1 %command%", '"%command%"', "wrapper %command% /path/to/rom"]) {
    assert.throws(
      () => strict.Apps.AddShortcut("Strict Game", "/usr/bin/flatpak", "/home/deck", cmd),
      {name: "TypeError", message: "Invalid shortcut launch options"},
    );
    assert.throws(
      () => strict.Apps.SetShortcutLaunchOptions(shortcut.appid, cmd),
      {name: "TypeError", message: "Invalid shortcut launch options"},
    );
  }
});

test("installServices wires optional emuShortcuts RemoveShortcut fence and disposes on readOnly, revoke, and dispose", async t => {
  const app = "emu-shortcut";
  function mount(context = {}) {
    let settleRemove;
    const fence = emulationShortcutFence(), clears = [];
    const view = setup(t, {strictConsent: false, ...context}, (method, args) => {
      if (method === "remove_shortcut") return new Promise(resolve => { settleRemove = resolve; });
      if (method === "add_shortcut") return 0xf0012346;
      throw Error("Unexpected method: " + method);
    }, {emuShortcuts: fence});
    const observe = shortcuts => fence.call("get_status", [], () => Promise.resolve({shortcuts}));
    const clear = (id = app, keep = false, expected = null) =>
      fence.call("clear_shortcut", [id, keep, expected], () => { clears.push([id, keep, expected]); return true; });
    return {...view, fence, clears, observe, clear, finishRemove: value => settleRemove(value)};
  }

  // Unobserved removal fails closed; Steam app ID fails shortcut check before fence;
  // observed string shortcut ID waits for native settlement before clear_shortcut.
  const ok = mount();
  assert.throws(() => ok.Apps.RemoveShortcut(shortcut.appid));
  await ok.observe({[app]: shortcut.appid});
  assert.throws(() => ok.Apps.RemoveShortcut(game.appid));
  assert.equal(ok.calls.length, 0);

  const removal = ok.Apps.RemoveShortcut(String(shortcut.appid));
  const clearing = ok.clear();
  assert.deepEqual(ok.calls, [["remove_shortcut", {appid: shortcut.appid}]]);
  assert.equal(ok.clears.length, 0);
  ok.finishRemove(true);
  assert.equal(await removal, true);
  assert.equal(await clearing, true);
  assert.deepEqual(ok.clears, [[app, false, null]]);

  // AddShortcut preserves Steam-parity %command% and retires an in-flight removal via fence.add.
  await ok.observe({[app]: shortcut.appid});
  ok.Apps.RemoveShortcut(shortcut.appid);
  const retiredByAdd = ok.clear();
  const addedId = await ok.Apps.AddShortcut("Emu", "/usr/bin/flatpak", "/home/deck", "FOO=1 %command%");
  assert.equal(addedId, 0xf0012346);
  assert.deepEqual(ok.calls.at(-1), ["add_shortcut", {
    name: "Emu", exe: "/usr/bin/flatpak", start_dir: "/home/deck", launch_options: "FOO=1 %command%",
  }]);
  ok.finishRemove(true);
  await assert.rejects(retiredByAdd);
  assert.equal(ok.clears.length, 1);
  ok.services.dispose();

  // readOnly transition, account revoke (apps.reset), and dispose all dispose the fence.
  for (const edge of ["readOnly", "revoke", "dispose"]) {
    const v = mount({accountScope: "scope-1"});
    await v.observe({[app]: shortcut.appid});
    v.Apps.RemoveShortcut(shortcut.appid);
    const pending = v.clear();
    if (edge === "readOnly") v.services.update({readOnly: true});
    if (edge === "revoke") v.services.update({accountScope: "scope-2"});
    if (edge === "dispose") v.services.dispose();
    v.finishRemove(true);
    await assert.rejects(pending);
    assert.equal(v.clears.length, 0, edge);
    assert.throws(() => v.Apps.RemoveShortcut(shortcut.appid));
    await assert.rejects(v.clear());
    v.services.dispose();
  }

  // Pending get_status with recycled same ID, hide/reopen, and delayed clear failure stay fail-closed.
  const guarded = mount({accountScope: "scope-guarded"});
  await guarded.observe({[app]: shortcut.appid});
  let resolvePendingStatus;
  const pendingStatus = guarded.fence.call(
    "get_status",
    [],
    () => new Promise(resolve => { resolvePendingStatus = resolve; }),
  );
  assert.throws(() => guarded.Apps.RemoveShortcut(shortcut.appid));
  assert.equal(guarded.calls.filter(([m]) => m === "remove_shortcut").length, 0);
  // Hide/reopen while status is in flight suppresses stale status publication.
  guarded.fence.setVisible(false);
  guarded.fence.setVisible(true);
  resolvePendingStatus({shortcuts: {"recycled-other": shortcut.appid}});
  await assert.rejects(pendingStatus);
  assert.throws(() => guarded.Apps.RemoveShortcut(shortcut.appid));
  assert.equal(guarded.calls.filter(([m]) => m === "remove_shortcut").length, 0);

  // Fresh status enables local removal receipt; backend clear failure does not auto-retry
  // and requires a fresh get_status readback before any further RemoveShortcut.
  await guarded.observe({[app]: shortcut.appid});
  const rem = guarded.Apps.RemoveShortcut(shortcut.appid);
  let clearCalls = 0;
  const failedClear = guarded.fence.call("clear_shortcut", [app, false, null], () => {
    clearCalls++;
    return Promise.reject(new Error("clear backend unavailable"));
  });
  guarded.finishRemove(true);
  assert.equal(await rem, true);
  await assert.rejects(failedClear, /clear backend unavailable/);
  assert.equal(clearCalls, 1);
  assert.throws(() => guarded.Apps.RemoveShortcut(shortcut.appid));
  assert.equal(guarded.calls.filter(([m]) => m === "remove_shortcut").length, 1);
  guarded.services.dispose();
});

test("P02b.05 Display/Perf state snapshots sanitize malformed refresh rates and calibrate discrete modes", async t => {
  const {services, SteamClient} = setup(t);
  const displayEvents = [], perfEvents = [];
  const subDisplay = SteamClient.System.Display.RegisterForStateChanges(s => displayEvents.push(s));
  const subPerf = SteamClient.System.Perf.RegisterForStateChanges(s => perfEvents.push(s));

  services.update({
    displayState: {
      uiScale: 1.0,
      width: 1920,
      height: 1080,
      nRefreshRateHz: 59.94,
      supportedRefreshRates: [120, 60, NaN, -1, 999],
    },
    perfState: {bFpsLimitEnabled: false, nRefreshRateHz: NaN},
  });
  await flush();
  assert.deepEqual(displayEvents.at(-1), {
    uiScale: 1.0,
    width: 1920,
    height: 1080,
    supportedRefreshRates: [60, 120],
    nRefreshRateHz: 60,
  });
  assert.deepEqual(perfEvents.at(-1), {bFpsLimitEnabled: false});
  assert.equal(Object.hasOwn(perfEvents.at(-1), "nRefreshRateHz"), false);

  // CalibrateRefreshRate uses active displayState supportedRefreshRates and deterministic fallback.
  const snapped = SteamClient.System.Display.CalibrateRefreshRate(100);
  assert.equal(snapped.rate, 120);
  const fallback = SteamClient.System.Display.CalibrateRefreshRate(NaN);
  assert.equal(fallback.rate, 60);
  assert.equal(fallback.fallback, true);
  assert.deepEqual(await SteamClient.System.Display.GetDisplayState(), displayEvents.at(-1));

  // Circular / non-object snapshots never crash services.update().
  const cyclic = {width: 1920};
  cyclic.self = cyclic;
  services.update({displayState: cyclic});
  services.update({displayState: null, perfState: "corrupt"});
  assert.equal(await SteamClient.System.Display.GetDisplayState(), undefined);

  subDisplay.unregister();
  subPerf.unregister();
});

test("P06b and P05b installServices exposes resilient lsfgTweaks and clashWebDav bridges", async t => {
  let lsfgReply = {tweaks: {global: {env: {}}, games: {"553420": {enabled: true, env: {TU_DEBUG: "sysmem"}}}}};
  let davReply = {status: 401, statusText: "Unauthorized", error: "Auth failed for https://u:pass123@dav.test/clash"};
  const {services} = setup(t, {strictConsent: false}, (method, args) => {
    if (method === "call_plugin_method" && args.method === "patch_tweaks") {
      return typeof lsfgReply === "function" ? lsfgReply(args) : lsfgReply;
    }
    if (method === "test_webdav" || method === "backup_to_webdav") {
      return typeof davReply === "function" ? davReply(args) : davReply;
    }
    return true;
  });

  // LSFG patch_tweaks success, null fallback, and RPC error resilience (never throws).
  const okRead = await services.lsfgTweaks.read();
  assert.equal(okRead.ok, true);
  assert.equal(okRead.tweaks.games["553420"].env.TU_DEBUG, "sysmem");

  lsfgReply = () => Promise.reject(new Error("Armada Control offline"));
  const failed = await services.lsfgTweaks.patch([{path: ["games", "553420", "env", "TU_DEBUG"], value: "gmem"}]);
  assert.equal(failed.ok, false);
  assert.equal(failed.error.code, "RPC_ERROR");
  assert.deepEqual(failed.tweaks, {global: {env: {}}, games: {}});

  // Clash WebDAV error passthrough preserves HTTP status, category, cause, and scrubs secrets.
  const davAuth = await services.clashWebDav.testConnection({url: "https://dav.test/clash"});
  assert.equal(davAuth.ok, false);
  assert.equal(davAuth.status, 401);
  assert.equal(davAuth.error.code, "WEBDAV_AUTH_FAILED");
  assert.equal(davAuth.error.category, "auth");
  assert.equal(davAuth.error.cause, "invalid_credentials");
  assert.doesNotMatch(davAuth.error.message, /pass123/);

  await assert.rejects(
    services.clashWebDav.testConnection({url: "https://dav.test/clash"}, {throwOnError: true}),
    err => err instanceof WebDavBridgeError && err.status === 401 && err.code === "WEBDAV_AUTH_FAILED",
  );

  // Read-only mode blocks writes on both bridges cleanly.
  services.update({readOnly: true});
  const roPatch = await services.lsfgTweaks.patch([{path: ["games", "553420", "env", "TU_DEBUG"], value: "sysmem"}]);
  assert.equal(roPatch.ok, false);
  assert.equal(roPatch.error.code, "READ_ONLY");
  const roBackup = await services.clashWebDav.backup({file: "a.zip"});
  assert.equal(roBackup.ok, false);
  assert.equal(roBackup.error.code, "WEBDAV_READ_ONLY");
});

test("P01b OpenFileDialog and shortcut paths enforce traversal, encoded-traversal, and vela-npu boundaries", async t => {
  const fence = createEmulationStateFence();
  const {SteamClient, Apps, calls} = setup(t, {strictConsent: false}, method => {
    if (method === "open_file_picker") return {path: "/var/home/armada/roms/game.nds"};
    if (method === "add_shortcut") return 0xf0012350;
    return true;
  }, {emuShortcuts: fence});

  for (const badPath of [
    "/var/home/armada/../etc/passwd",
    "/var/home/armada/%2e%2e/etc/passwd",
    "/etc/shadow",
    "/run/vela-npu/power",
    "/run/vela-npu/power/mode",
    "relative/path",
    "/var/home/armada/\0bad",
    12345,
  ]) {
    assert.throws(() => SteamClient.System.OpenFileDialog({strInitialFile: badPath}), {name: "TypeError"});
  }
  for (const badExe of ["/run/vela-npu/power/mode", "/var/home/armada/%2e%2e/bin/sh"]) {
    assert.throws(() => Apps.AddShortcut("Bad", badExe, "/var/home/armada", ""), {name: "TypeError"});
  }
  assert.equal(calls.length, 0);

  // Valid OpenFileDialog strips bad extensions and succeeds.
  const picked = await SteamClient.System.OpenFileDialog({
    strInitialFile: "/var/home/armada/roms/",
    validFileExtensions: [".nds", "../bad", "a/b", ".iso"],
  });
  assert.equal(picked.path, "/var/home/armada/roms/game.nds");
  assert.deepEqual(calls.at(-1)[1].startPath, "/var/home/armada/roms");
  assert.deepEqual(calls.at(-1)[1].validFileExtensions, [".nds", ".iso"]);
});

// QA-AGY012 regression 1 (P03b.01-.03): Armada Emulation melonDS shortcut flow.
// Verifies strict rejection of null/0/boolean add_shortcut responses, valid u32
// and {ok:true, appid} receipt unwrapping, falsy lookup hygiene (null/0/undefined),
// post-AddShortcut snapshot race resilience on fire-and-forget setters, and
// verified RemoveShortcut -> clear_shortcut fencing.
test("QA-AGY012 P03b.01-.03 melonDS Emulation AddShortcut, lookup hygiene, and fenced RemoveShortcut", async t => {
  const melondsId = 0x80004321;
  const melondsExe = "/var/home/armada/Applications/melonDS.AppImage";
  const melondsDir = "/var/home/armada/Applications";
  const melondsOpts = "/usr/libexec/armada/armada-game-launch %command%";

  // 1. Host returning null, 0, undefined, false, true, or {ok:false} MUST reject AddShortcut
  // so Emulation never records a phantom shortcut or flips menu to "从 Steam 移除".
  for (const badAdd of [null, undefined, 0, false, true, "80004321", {ok: false, appid: melondsId}, {ok: true, appid: 0}, {ok: true, appid: null}]) {
    const view = setup(t, {strictConsent: false}, () => badAdd);
    await assert.rejects(
      view.Apps.AddShortcut("melonDS", melondsExe, melondsDir, melondsOpts),
      err => err.method === "add_shortcut" && err.reason === "invalid_reply",
    );
    assert.equal(view.appStore.GetAppOverviewByAppID(null), undefined);
    assert.equal(view.appStore.GetAppOverviewByAppID(0), undefined);
    assert.equal(view.appStore.GetAppOverviewByAppID(undefined), undefined);
    assert.equal(view.appStore.GetAppOverviewByGameID(null), undefined);
    assert.equal(view.appStore.GetAppOverviewByGameID(0), undefined);
    view.services.dispose();
  }

  // 2. Successful melonDS addToSteam flow (including {ok:true, appid} receipt + post-AddShortcut
  // apps snapshot refresh while fire-and-forget SetShortcutName/SetShortcutLaunchOptions settle).
  let settleRemove;
  const fence = createEmulationStateFence();
  const clears = [];
  const {services, Apps, appStore, calls, notices} = setup(t, {strictConsent: false}, (method, args) => {
    if (method === "add_shortcut") return {ok: true, appid: melondsId};
    if (method === "set_shortcut_name") return {ok: true, appid: args.appid};
    if (method === "set_launch_options") return true;
    if (method === "remove_shortcut") return new Promise(resolve => { settleRemove = resolve; });
    return true;
  }, {emuShortcuts: fence});

  const created = await Apps.AddShortcut("melonDS", melondsExe, melondsDir, melondsOpts);
  assert.equal(created, melondsId);
  assert.equal(typeof created, "number");

  // Mirror stock Armada Emulation addToSteam: immediately call SetShortcutName and
  // SetShortcutLaunchOptions while host pushes updated apps snapshot (displayRevision++).
  const pName = Apps.SetShortcutName(created, "melonDS");
  const pOpts = Apps.SetShortcutLaunchOptions(created, melondsOpts);
  services.update({
    apps: [
      game,
      {appid: melondsId, display_name: "melonDS", app_type: 0x40000000, launch_options: melondsOpts},
    ],
  });
  assert.equal(await pName, true);
  assert.equal(await pOpts, true);
  assert.deepEqual(notices, []);
  assert.equal(appStore.GetAppOverviewByAppID(melondsId)?.display_name, "melonDS");
  assert.equal(appStore.GetAppOverviewByAppID(null), undefined);

  // Observe recorded shortcut and verify RemoveShortcut -> clear_shortcut fence settles cleanly
  // even when native remove_shortcut returns {ok: true}.
  await fence.call("get_status", [], () => Promise.resolve({shortcuts: {melonds: melondsId}}));
  const removal = Apps.RemoveShortcut(melondsId);
  const clearing = fence.call("clear_shortcut", ["melonds", false, null], () => { clears.push("melonds"); return true; });
  assert.equal(clears.length, 0);
  settleRemove({ok: true, appid: melondsId});
  assert.equal(await removal, true);
  assert.equal(await clearing, true);
  assert.deepEqual(clears, ["melonds"]);
  assert.equal(calls.filter(([m]) => m === "add_shortcut").length, 1);
  assert.deepEqual(notices, []);
});

// QA-AGY012 regression 2 (P04b.01-.04): Armada Store agy-test-store-app.sh non-Steam shortcut chain.
// Verifies full AddShortcut -> SetShortcutName -> SetShortcutLaunchOptions flow with
// Steam-parity %command%, null optional arguments, {ok:true} host receipts, zero spurious
// "Steam 界面操作未完成" toasts or warnings, and clean diagnostic metadata on host failure.
test("QA-AGY012 P04b.01-.04 Armada Store agy-test-store-app.sh AddShortcut and SetShortcut* bridge chain", async t => {
  const storeAppId = 0x80005678;
  const spec = {
    name: "agy test store app",
    exe: "/var/home/armada/agy-test-store-app.sh",
    startDir: "/var/home/armada",
    launchOptions: "/usr/libexec/armada/armada-game-launch %command%",
  };

  const {services, Apps, calls, notices} = setup(t, {strictConsent: false, language: "schinese"}, (method, args) => {
    if (method === "add_shortcut") return storeAppId;
    if (method === "set_shortcut_name") return {ok: true, appid: args.appid};
    if (method === "set_launch_options") return true;
    if (method === "set_shortcut_start_dir") return {ok: true};
    if (method === "set_shortcut_icon") return {ok: true};
    if (method === "remove_shortcut") return {ok: true, appid: args.appid};
    return true;
  });

  // Exact Armada Store prepare_shortcut -> addToSteam sequence.
  const appid = Number(await Apps.AddShortcut(spec.name, spec.exe, spec.startDir, spec.launchOptions));
  assert.equal(appid, storeAppId);
  const setName = Apps.SetShortcutName(appid, spec.name);
  const setOpts = Apps.SetShortcutLaunchOptions(appid, spec.launchOptions);
  // Snapshot arriving while fire-and-forget setters are in flight must not emit failure warnings.
  services.update({
    apps: [
      game,
      {appid: storeAppId, display_name: spec.name, app_type: 0x40000000, launch_options: spec.launchOptions},
    ],
  });
  assert.equal(await setName, true);
  assert.equal(await setOpts, true);
  assert.deepEqual(notices, []);

  // Optional null args on AddShortcut / SetShortcutStartDir / SetShortcutIcon normalize safely.
  const nullOptId = await Apps.AddShortcut(spec.name, spec.exe, null, null, null);
  assert.equal(nullOptId, storeAppId);
  assert.deepEqual(calls.at(-1), ["add_shortcut", {
    name: spec.name,
    exe: spec.exe,
    start_dir: "",
    launch_options: "",
  }]);
  assert.equal(await Apps.SetShortcutStartDir(appid, null), true);
  assert.equal(await Apps.SetShortcutIcon(appid, null), true);
  assert.equal(await Apps.RemoveShortcut(appid), true);
  assert.deepEqual(notices, []);

  // When host rejects add_shortcut, error carries safe method/reason metadata while keeping
  // localized Chinese toast and redacting raw host error text.
  const failing = setup(t, {strictConsent: false, language: "schinese"}, () => {
    throw new Error("private host storage detail");
  });
  await assert.rejects(
    failing.Apps.AddShortcut(spec.name, spec.exe, spec.startDir, spec.launchOptions),
    err => {
      assert.equal(err.message, "Steam 界面操作未完成");
      assert.equal(err.method, "add_shortcut");
      assert.equal(err.reason, "host_rejected");
      assert.ok(!err.message.includes("private"));
      return true;
    },
  );
  assert.ok(failing.notices.some(n => n.type === "warning" && n.message === "SteamUI unavailable: add_shortcut"));
  assert.ok(failing.notices.some(n => n.title === "Steam 界面操作未完成"));
  failing.services.dispose();
});

// W94-A4 (P02b.05 & P06b.05/.06): SystemDisplayManagerStore capability reporting,
// Odin 3 Sway 60000/120000 mHz mode sanitization, zero-fake-hardware non-Odin guard,
// and pre-hydration Armada Control settingsStore zero-false-warning behavior.
test("P02b.05 SystemDisplayManagerStore reports real Odin 3 panelCalibrationSupported cleanly without faking non-Odin hosts", async t => {
  const {services, SystemDisplayManagerStore, settingsStore, downloadsStore, SystemPowerStore, notices, calls} = setup(
    t,
    {accountScope: "odin-scope", strictConsent: false},
    (method, args) => {
      if (method === "set_setting") return true;
      throw Error("Unexpected method: " + method);
    },
  );

  // Polling known low-power download keys before settings snapshot hydration must NOT
  // latch a permanent "Some plugin features are unavailable." warning banner.
  assert.equal(settingsStore.GetClientSetting("system_enable_low_power_downloads"), undefined);
  assert.equal(settingsStore.GetClientSetting("system_allow_battery_low_power_downloads"), undefined);
  assert.deepEqual(settingsStore.m_ClientSettings, {});
  assert.deepEqual(downloadsStore.m_DownloadItems, []);
  assert.equal(downloadsStore.m_bDownloadsPaused, false);
  assert.equal(SystemPowerStore.m_BatteryState, undefined);
  assert.equal(SystemDisplayManagerStore.panelCalibrationSupported, false);
  assert.deepEqual(SystemDisplayManagerStore.supportedRefreshRates, []);
  assert.equal(SystemDisplayManagerStore.panelCalibration, null);
  assert.deepEqual(notices, []);

  // Generic non-Odin 60/120Hz display WITHOUT panelCalibration MUST stay panelCalibrationSupported === false.
  services.update({
    displayState: {width: 1920, height: 1080, supportedRefreshRates: [60, 120], nRefreshRateHz: 120},
  });
  assert.deepEqual(SystemDisplayManagerStore.supportedRefreshRates, [60, 120]);
  assert.equal(SystemDisplayManagerStore.currentRefreshRateHz, 120);
  assert.equal(SystemDisplayManagerStore.panelCalibrationSupported, false);
  assert.equal(SystemDisplayManagerStore.GetPanelCalibrationCapability().source, "unavailable");

  // Malformed truthy string panelCalibrationSupported="false" is stripped and stays false.
  services.update({
    displayState: {width: 1920, height: 1080, panelCalibrationSupported: "false"},
  });
  assert.equal(SystemDisplayManagerStore.panelCalibrationSupported, false);

  // Real Odin 3 Sway DSI-1 60000/120000 mHz modes + panel-calibration status JSON.
  const events = [];
  const sub = SystemDisplayManagerStore.RegisterForStateChanges(state => events.push(state));
  services.update({
    displayState: {
      width: 1080,
      height: 1920,
      modes: [
        {width: 1080, height: 1920, refresh: 120000},
        {width: 1080, height: 1920, refresh: 60000},
      ],
      currentMode: {width: 1080, height: 1920, refresh: 120000},
      panelCalibration: {
        supported: true,
        saved: {frame_len_120: null, frame_len_60: null},
        live: {frame_len_120: 56, frame_len_60: 2006},
        defaults: {frame_len_120: 56, frame_len_60: 2006},
      },
    },
    settings: {
      gamescope_game_resolution_global: "Default",
      system_enable_low_power_downloads: false,
      system_allow_battery_low_power_downloads: false,
    },
  });
  await flush();
  assert.equal(SystemDisplayManagerStore.panelCalibrationSupported, true);
  assert.deepEqual(SystemDisplayManagerStore.supportedRefreshRates, [60, 120]);
  assert.equal(SystemDisplayManagerStore.currentRefreshRateHz, 120);
  assert.deepEqual(SystemDisplayManagerStore.panelCalibration.live, {frame_len_60: 2006, frame_len_120: 56});
  assert.deepEqual(SystemDisplayManagerStore.panelCalibration.defaults, {frame_len_60: 2006, frame_len_120: 56});
  assert.equal(events.at(-1).panelCalibrationSupported, true);
  assert.equal((await SystemDisplayManagerStore.GetDisplayState()).nRefreshRateHz, 120);
  assert.equal(SystemDisplayManagerStore.CalibrateRefreshRate(59.94).rate, 60);

  // LSFG refresh linkage consumes real SystemDisplayManagerStore capabilities cleanly (P06b.05/.06).
  const linkage = services.lsfgTweaks.getRefreshLinkage({baseFps: 60, multiplier: 2});
  assert.equal(linkage.supported, true);
  assert.equal(linkage.targetHz, 120);
  assert.equal(linkage.activeAttr, "frame_len_120");
  assert.equal(linkage.canRestoreCalibration, true);

  // Hydrated settingsStore supports SetClientSetting and m_ClientSettings with zero warnings.
  assert.equal(settingsStore.m_ClientSettings.system_enable_low_power_downloads, false);
  assert.equal(await settingsStore.SetClientSetting("system_enable_low_power_downloads", true), true);
  assert.deepEqual(calls, [["set_setting", {key: "system_enable_low_power_downloads", value: true}]]);
  assert.deepEqual(notices, []);

  // Genuinely unsupported settings keys STILL warn fail-closed.
  assert.equal(settingsStore.GetClientSetting("unknown_client_setting"), undefined);
  assert.ok(notices.some(n => n.type === "warning" && n.message === "SteamUI unavailable: settingsStore.GetClientSetting"));

  // Account switch revokes SystemDisplayManagerStore state cleanly.
  sub.unregister();
  services.update({accountScope: "other-scope"});
  assert.equal(SystemDisplayManagerStore.panelCalibrationSupported, false);
  assert.equal(SystemDisplayManagerStore.displayState, undefined);
  assert.equal(SystemDisplayManagerStore.panelCalibration, null);
});

// W95-A6: Static idle telemetry snapshots must cause 0 redundant DOM lang writes,
// 0 subscriber emissions, 0 store reference churn, and 0 in-flight readback
// expirations while keeping immediate delivery when real state changes.
test("W95-A6 static idle telemetry emits zero redundant events, zero DOM lang writes, and stable store references", async t => {
  let resolveRes;
  const {
    services, SteamClient, settingsStore, downloadsStore, SystemPowerStore,
    SystemDisplayManagerStore, LocalizationManager, appStore, collectionStore, calls,
  } = setup(t, {
    accountScope: scope,
    strictConsent: false,
    language: "schinese",
    apps: [game, shortcut],
    collections: [group],
    game: null,
  }, method => {
    if (method === "get_resolution") return new Promise(resolve => { resolveRes = resolve; });
    return true;
  });

  // Track every write to document.documentElement.lang.
  let currentLang = globalThis.document.documentElement.lang;
  let langWrites = 0;
  Object.defineProperty(globalThis.document.documentElement, "lang", {
    configurable: true,
    get() { return currentLang; },
    set(value) { langWrites++; currentLang = value; },
  });

  const odinCalibration = {
    supported: true,
    saved: {frame_len_120: null, frame_len_60: null},
    live: {frame_len_120: 56, frame_len_60: 2006},
    defaults: {frame_len_120: 56, frame_len_60: 2006},
  };
  const baseTelemetry = {
    language: "schinese",
    game: null,
    apps: [game, shortcut],
    settings: {
      gamescope_game_resolution_global: "Default",
      system_enable_low_power_downloads: false,
      system_allow_battery_low_power_downloads: false,
    },
    downloads: [{remote_client_id: 11, item_data: [{appid: 11}]}],
    downloadsPaused: false,
    batteryState: {bHasBattery: true, eACState: 2, flLevel: 0.85},
    displayState: {
      width: 1080,
      height: 1920,
      supportedRefreshRates: [60, 120],
      nRefreshRateHz: 120,
      panelCalibration: odinCalibration,
    },
    deviceConfig: {panelCalibrationSupported: true, chargingFanSupported: true, chargingFanPwm: 128},
  };

  services.update(baseTelemetry);
  await flush();
  assert.equal(langWrites, 0);

  let settingsHits = 0, downloadHits = 0, displayHits = 0;
  const subSettings = SteamClient.Settings.RegisterForSettingsArrayChanges(() => settingsHits++);
  const subDownloads = SteamClient.Downloads.RegisterForDownloadItems(() => downloadHits++);
  const subDisplay = SystemDisplayManagerStore.RegisterForStateChanges(() => displayHits++);
  await flush();
  // Drain initial subscription deliveries.
  const baseDownloadHits = downloadHits;
  const baseDisplayHits = displayHits;
  assert.equal(settingsHits, 0);

  // Capture store object references before idle telemetry bursts.
  const refLocales = LocalizationManager.m_rgLocalesToUse;
  const refClientSettings = settingsStore.m_ClientSettings;
  const refSettingTuple = settingsStore.GetClientSetting("system_enable_low_power_downloads");
  const refDownloadItems = downloadsStore.m_DownloadItems;
  const refBattery = SystemPowerStore.batteryState;
  const refDisplay = SystemDisplayManagerStore.displayState;
  const refDisplayAsync = await SystemDisplayManagerStore.GetDisplayState();
  const refRates = SystemDisplayManagerStore.supportedRefreshRates;
  const refCap = SystemDisplayManagerStore.GetPanelCalibrationCapability();
  const refAllApps = appStore.allApps;
  const refOverview = appStore.GetAppOverviewByAppID(11);
  const refAllGames = collectionStore.allGamesCollection;

  // Start an in-flight readback to verify repeated {game: null} idle updates do not expire it.
  const inflightResolution = SteamClient.Apps.GetResolutionOverrideForApp(11);

  // Deliver 10 static idle telemetry snapshots with fresh object clones, reordered keys,
  // and sub-Hz jitter that calibrates to the identical 120 Hz discrete mode.
  for (let i = 0; i < 10; i++) {
    services.update({
      language: "zh_CN",
      game: null,
      apps: [{...game}, {...shortcut}],
      settings: {
        system_allow_battery_low_power_downloads: false,
        gamescope_game_resolution_global: "Default",
        system_enable_low_power_downloads: false,
      },
      downloads: [{item_data: [{appid: 11}], remote_client_id: 11}],
      downloadsPaused: false,
      batteryState: {flLevel: 0.85, eACState: 2, bHasBattery: true},
      displayState: {
        panelCalibration: {
          defaults: {frame_len_60: 2006, frame_len_120: 56},
          live: {frame_len_60: 2006, frame_len_120: 56},
          saved: {frame_len_60: null, frame_len_120: null},
          supported: true,
        },
        nRefreshRateHz: i % 2 === 0 ? 119.98 : 120.02,
        supportedRefreshRates: [120, 60],
        height: 1920,
        width: 1080,
      },
      deviceConfig: {chargingFanPwm: 128, chargingFanSupported: true, panelCalibrationSupported: true},
    });
  }
  await flush();

  // Zero redundant writes, zero redundant subscriber events, identical references.
  assert.equal(langWrites, 0);
  assert.equal(settingsHits, 0);
  assert.equal(downloadHits, baseDownloadHits);
  assert.equal(displayHits, baseDisplayHits);
  assert.strictEqual(LocalizationManager.m_rgLocalesToUse, refLocales);
  assert.strictEqual(settingsStore.m_ClientSettings, refClientSettings);
  assert.strictEqual(settingsStore.GetClientSetting("system_enable_low_power_downloads"), refSettingTuple);
  assert.strictEqual(downloadsStore.m_DownloadItems, refDownloadItems);
  assert.strictEqual(SystemPowerStore.batteryState, refBattery);
  assert.strictEqual(SystemDisplayManagerStore.displayState, refDisplay);
  assert.strictEqual(await SystemDisplayManagerStore.GetDisplayState(), refDisplayAsync);
  assert.strictEqual(SystemDisplayManagerStore.supportedRefreshRates, refRates);
  assert.strictEqual(SystemDisplayManagerStore.GetPanelCalibrationCapability(), refCap);
  assert.strictEqual(appStore.allApps, refAllApps);
  assert.strictEqual(appStore.GetAppOverviewByAppID(11), refOverview);
  assert.strictEqual(collectionStore.allGamesCollection, refAllGames);

  // In-flight readback survived idle telemetry intact.
  resolveRes("1920x1080");
  assert.equal(await inflightResolution, "1920x1080");
  assert.equal(calls.filter(([m]) => m === "get_resolution").length, 1);

  // Real changes still propagate immediately on the same turn.
  services.update({
    language: "english",
    settings: {...baseTelemetry.settings, system_enable_low_power_downloads: true},
    displayState: {...baseTelemetry.displayState, nRefreshRateHz: 60},
    batteryState: {bHasBattery: true, eACState: 1, flLevel: 0.72},
  });
  await flush();
  assert.equal(langWrites, 1);
  assert.equal(currentLang, "en");
  assert.equal(settingsHits, 1);
  assert.equal(displayHits, baseDisplayHits + 1);
  assert.equal(SystemDisplayManagerStore.currentRefreshRateHz, 60);
  assert.equal(SystemPowerStore.batteryState.flLevel, 0.72);
  assert.notStrictEqual(settingsStore.m_ClientSettings, refClientSettings);
  assert.notStrictEqual(SystemDisplayManagerStore.GetPanelCalibrationCapability(), refCap);

  subSettings.unregister();
  subDownloads.unregister();
  subDisplay.unregister();
});
