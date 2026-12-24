import {interfaceLanguage} from "../ui/locale.js";
import {channel, requireId, sameValue} from "./bridge.js";
import {
  calibrateRefreshRate,
  normalizePanelCalibration,
  resolvePanelCalibrationCapability,
  sanitizeDisplayState,
} from "./panel_calibration.js";

const locales = {
  english: "en", schinese: "zh-CN", tchinese: "zh-TW", french: "fr", russian: "ru",
  spanish: "es", latam: "es-419", japanese: "ja", koreana: "ko", german: "de",
  portuguese: "pt-PT", brazilian: "pt-BR", ukrainian: "uk", italian: "it", dutch: "nl",
  arabic: "ar", bulgarian: "bg", czech: "cs", danish: "da", finnish: "fi", greek: "el",
  hungarian: "hu", indonesian: "id", norwegian: "no", polish: "pl", romanian: "ro",
  swedish: "sv", thai: "th", turkish: "tr", vietnamese: "vi",
};

const supported = new Map([
  ["gamescope_game_resolution_global", "string"],
  ["system_enable_low_power_downloads", "boolean"],
  ["system_allow_battery_low_power_downloads", "boolean"],
]);

const EMPTY_ARRAY = Object.freeze([]);
const EMPTY_SETTINGS = Object.freeze({});

export function createSettings(bridge, apps) {
  let language, tags, settings, downloads, paused, battery;
  let displayState, panelCalibration, deviceConfig, explicitPanelSupported;
  let cachedClientSettings = EMPTY_SETTINGS;
  let cachedDownloadItems = EMPTY_ARRAY;
  let cachedPanelCapability = null;
  const settingSetters = new Map();
  const settingTuples = new Map();
  const settingsEvents = channel(bridge), downloadEvents = channel(bridge), displayStateEvents = channel(bridge);
  const root = globalThis.document?.documentElement;
  const previousLang = root?.lang;

  function setLanguage(value) {
    const name = interfaceLanguage(value);
    const next = Object.hasOwn(locales, name) ? name : "english";
    if (next === language && tags) return false;
    language = next;
    tags = Object.freeze([locales[language]]);
    if (root && root.lang !== tags[0]) root.lang = tags[0];
    return true;
  }

  function setterFor(key, type) {
    let setter = settingSetters.get(key);
    if (!setter) {
      setter = next => {
        if (typeof next !== type) throw new TypeError("Invalid setting");
        return bridge.write("set_setting", {key, value: next});
      };
      settingSetters.set(key, setter);
    }
    return setter;
  }

  function GetClientSetting(key) {
    const type = supported.get(key);
    if (!type) {
      bridge.warn("SteamUI unavailable: settingsStore.GetClientSetting");
      return undefined;
    }
    // Known client settings may be polled before the first host snapshot arrives;
    // omit the writer without latching a permanent partial-unavailability banner.
    if (settings === undefined) return undefined;
    const value = settings?.[key];
    if (typeof value !== type) {
      bridge.warn("SteamUI unavailable: settingsStore.GetClientSetting");
      return undefined;
    }
    const writer = bridge.readOnly ? undefined : setterFor(key, type);
    const cached = settingTuples.get(key);
    if (cached && Object.is(cached[0], value) && cached[1] === writer) return cached;
    const tuple = Object.freeze([value, writer]);
    settingTuples.set(key, tuple);
    return tuple;
  }

  function SetClientSetting(key, next) {
    const type = supported.get(key);
    if (!type || typeof next !== type) throw new TypeError("Invalid setting");
    return bridge.write("set_setting", {key, value: next});
  }

  function clientSettingsSnapshot() {
    if (cachedClientSettings !== null) return cachedClientSettings;
    const out = {};
    if (settings && typeof settings === "object") {
      for (const [key, type] of supported) {
        if (typeof settings[key] === type) out[key] = settings[key];
      }
    }
    cachedClientSettings = Object.keys(out).length ? Object.freeze(out) : EMPTY_SETTINGS;
    return cachedClientSettings;
  }

  function panelCapability() {
    if (cachedPanelCapability !== null) return cachedPanelCapability;
    const effectiveDisplay = typeof explicitPanelSupported === "boolean"
      ? {...(displayState ?? {}), panelCalibrationSupported: explicitPanelSupported}
      : displayState;
    cachedPanelCapability = resolvePanelCalibrationCapability({
      deviceConfig,
      panelCalibration,
      displayState: effectiveDisplay,
    });
    return cachedPanelCapability;
  }

  function controller(id, index) {
    if (!Number.isInteger(index) || index < 0 || index > 15) throw new TypeError("Invalid controller slot");
    return {appid: requireId(id), index};
  }

  return {
    Settings: bridge.api("SteamClient.Settings", {
      GetCurrentLanguage: async () => language,
      GetGlobalCompatTools: apps.GetGlobalCompatTools,
      RegisterForSettingsArrayChanges: cb => settingsEvents.subscribe(cb),
    }),
    Downloads: bridge.api("SteamClient.Downloads", {
      RegisterForDownloadItems: cb => downloadEvents.subscribe(cb,
        () => downloads && [paused, downloads]),
    }),
    Input: bridge.api("SteamClient.Input", {
      GetConfigForAppAndController: (id, index) => bridge.read("get_controller_config", controller(id, index),
        cfg => cfg === null || (typeof cfg?.bConfigurationEnabled === "boolean" && Number.isInteger(cfg.nControllerType))),
      SetSelectedConfigForApp(id, index, template, preview, flags) {
        if (preview !== false || flags !== 0 || typeof template !== "string" ||
            !/^template:\/\/controller_neptune_[A-Za-z0-9_-]+\.vdf$/.test(template)) {
          throw bridge.failure("set_controller_config");
        }
        return bridge.write("set_controller_config", {...controller(id, index), template});
      },
    }),
    globals: {
      LocalizationManager: bridge.api("LocalizationManager", {
        get m_strLanguage() { return language; },
        get m_rgLocalesToUse() { return tags; },
        GetLanguage: () => language,
      }),
      settingsStore: bridge.api("settingsStore", {
        GetClientSetting,
        SetClientSetting,
        get m_ClientSettings() { return clientSettingsSnapshot(); },
      }),
      downloadsStore: bridge.api("downloadsStore", {
        get m_DownloadOverview() {
          return downloads && new Map(downloads.map((item, i) => [item.remote_client_id ?? i, item]));
        },
        get m_DownloadItems() {
          return cachedDownloadItems;
        },
        get m_bDownloadsPaused() { return Boolean(paused); },
      }),
      SystemPowerStore: bridge.api("SystemPowerStore", {
        get batteryState() { return battery; },
        get m_BatteryState() { return battery; },
      }),
      SystemDisplayManagerStore: bridge.api("SystemDisplayManagerStore", {
        get m_DisplayState() { return displayState; },
        get displayState() { return displayState; },
        get supportedRefreshRates() { return panelCapability().supportedRates; },
        get currentRefreshRateHz() { return displayState?.nRefreshRateHz; },
        get panelCalibrationSupported() { return panelCapability().panelCalibrationSupported; },
        get panelCalibration() { return panelCalibration ?? displayState?.panelCalibration ?? null; },
        GetDisplayState: async () => displayState,
        GetPanelCalibrationCapability: () => panelCapability(),
        CalibrateRefreshRate: (requested, supportedRates, options) =>
          calibrateRefreshRate(requested, supportedRates ?? displayState?.supportedRefreshRates, options),
        RegisterForStateChanges: cb => displayStateEvents.subscribe(cb, () => displayState && [displayState]),
      }),
    },
    update(data) {
      const langChanged = ("language" in data || !language) ? setLanguage(data.language) : false;
      const batteryChanged = "batteryState" in data && !sameValue(battery, data.batteryState);
      if (batteryChanged) battery = data.batteryState;
      const settingsChanged = "settings" in data && !sameValue(settings, data.settings);
      if (settingsChanged) {
        settings = data.settings;
        cachedClientSettings = null;
        settingTuples.clear();
      }
      const nextDownloads = "downloads" in data
        ? (Array.isArray(data.downloads) ? data.downloads : undefined)
        : downloads;
      const queueChanged = "downloads" in data && !sameValue(downloads, nextDownloads);
      const pauseChanged = "downloadsPaused" in data && paused !== data.downloadsPaused;
      if (queueChanged) {
        downloads = nextDownloads;
        cachedDownloadItems = Array.isArray(downloads) ? Object.freeze([...downloads]) : EMPTY_ARRAY;
      }
      if (pauseChanged) paused = data.downloadsPaused;
      let displayChanged = false;
      if ("displayState" in data) {
        const nextDisplay = sanitizeDisplayState(data.displayState);
        if (!sameValue(displayState, nextDisplay)) {
          displayState = nextDisplay;
          displayChanged = true;
          cachedPanelCapability = null;
          if (displayState) displayStateEvents.emit(displayState);
        }
      }
      let calChanged = false;
      if ("panelCalibration" in data) {
        const nextCal = data.panelCalibration != null
          ? normalizePanelCalibration(data.panelCalibration)
          : undefined;
        if (!sameValue(panelCalibration, nextCal)) {
          panelCalibration = nextCal;
          calChanged = true;
          cachedPanelCapability = null;
        }
      }
      let devChanged = false;
      if ("deviceConfig" in data) {
        const nextDev = data.deviceConfig != null && typeof data.deviceConfig === "object"
          ? data.deviceConfig
          : undefined;
        if (!sameValue(deviceConfig, nextDev)) {
          deviceConfig = nextDev;
          devChanged = true;
          cachedPanelCapability = null;
        }
      }
      let capFlagChanged = false;
      if ("panelCalibrationSupported" in data) {
        const nextFlag = typeof data.panelCalibrationSupported === "boolean"
          ? data.panelCalibrationSupported
          : undefined;
        if (explicitPanelSupported !== nextFlag) {
          explicitPanelSupported = nextFlag;
          capFlagChanged = true;
          cachedPanelCapability = null;
        }
      }
      if (settingsChanged || langChanged) settingsEvents.emit();
      if ((queueChanged || pauseChanged) && downloads) downloadEvents.emit(paused, downloads);
      return Boolean(
        langChanged || batteryChanged || settingsChanged || queueChanged || pauseChanged
        || displayChanged || calChanged || devChanged || capFlagChanged,
      );
    },
    reset() {
      settingsEvents.clear();
      downloadEvents.clear();
      displayStateEvents.clear();
      settings = downloads = paused = battery = undefined;
      displayState = panelCalibration = deviceConfig = explicitPanelSupported = undefined;
      cachedClientSettings = EMPTY_SETTINGS;
      cachedDownloadItems = EMPTY_ARRAY;
      cachedPanelCapability = null;
      settingTuples.clear();
    },
    dispose() {
      this.reset();
      if (root && root.lang === tags?.[0]) root.lang = previousLang;
    },
  };
}
