import {interfaceLanguage} from "../ui/locale.js";
import {channel, requireId} from "./bridge.js";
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

function sameSnapshot(a, b) {
  if (Object.is(a, b)) return true;
  if (a == null || b == null || typeof a !== "object" || typeof b !== "object") return false;
  try {
    return JSON.stringify(a) === JSON.stringify(b);
  } catch {
    return false;
  }
}

export function createSettings(bridge, apps) {
  let language, tags, settings, downloads, paused, battery;
  let displayState, panelCalibration, deviceConfig, explicitPanelSupported;
  const settingsEvents = channel(bridge), downloadEvents = channel(bridge), displayStateEvents = channel(bridge);
  const root = globalThis.document?.documentElement;
  const previousLang = root?.lang;

  function setLanguage(value) {
    const name = interfaceLanguage(value);
    language = Object.hasOwn(locales, name) ? name : "english";
    tags = Object.freeze([locales[language]]);
    if (root) root.lang = tags[0];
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
    const setter = next => {
      if (typeof next !== type) throw new TypeError("Invalid setting");
      return bridge.write("set_setting", {key, value: next});
    };
    return [value, bridge.readOnly ? undefined : setter];
  }

  function SetClientSetting(key, next) {
    const type = supported.get(key);
    if (!type || typeof next !== type) throw new TypeError("Invalid setting");
    return bridge.write("set_setting", {key, value: next});
  }

  function clientSettingsSnapshot() {
    const out = {};
    if (settings && typeof settings === "object") {
      for (const [key, type] of supported) {
        if (typeof settings[key] === type) out[key] = settings[key];
      }
    }
    return Object.freeze(out);
  }

  function panelCapability() {
    const effectiveDisplay = typeof explicitPanelSupported === "boolean"
      ? {...(displayState ?? {}), panelCalibrationSupported: explicitPanelSupported}
      : displayState;
    return resolvePanelCalibrationCapability({
      deviceConfig,
      panelCalibration,
      displayState: effectiveDisplay,
    });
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
          return Array.isArray(downloads) ? Object.freeze([...downloads]) : Object.freeze([]);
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
        GetDisplayState: async () => displayState ? Object.freeze({...displayState}) : undefined,
        GetPanelCalibrationCapability: () => panelCapability(),
        CalibrateRefreshRate: (requested, supportedRates, options) =>
          calibrateRefreshRate(requested, supportedRates ?? displayState?.supportedRefreshRates, options),
        RegisterForStateChanges: cb => displayStateEvents.subscribe(cb, () => displayState && [displayState]),
      }),
    },
    update(data) {
      const previous = language;
      if ("language" in data || !language) setLanguage(data.language);
      if ("batteryState" in data) battery = data.batteryState;
      const settingsChanged = "settings" in data && !sameSnapshot(settings, data.settings);
      if (settingsChanged) settings = data.settings;
      const queueChanged = "downloads" in data && !sameSnapshot(downloads, data.downloads);
      const pauseChanged = "downloadsPaused" in data && paused !== data.downloadsPaused;
      if (queueChanged) downloads = Array.isArray(data.downloads) ? data.downloads : undefined;
      if (pauseChanged) paused = data.downloadsPaused;
      if ("displayState" in data) {
        const nextDisplay = sanitizeDisplayState(data.displayState);
        if (!sameSnapshot(displayState, nextDisplay)) {
          displayState = nextDisplay;
          if (displayState) displayStateEvents.emit(displayState);
        }
      }
      if ("panelCalibration" in data) {
        panelCalibration = data.panelCalibration != null
          ? normalizePanelCalibration(data.panelCalibration)
          : undefined;
      }
      if ("deviceConfig" in data) {
        deviceConfig = data.deviceConfig != null && typeof data.deviceConfig === "object"
          ? data.deviceConfig
          : undefined;
      }
      if ("panelCalibrationSupported" in data) {
        explicitPanelSupported = typeof data.panelCalibrationSupported === "boolean"
          ? data.panelCalibrationSupported
          : undefined;
      }
      if (settingsChanged || previous !== language) settingsEvents.emit();
      if ((queueChanged || pauseChanged) && downloads) downloadEvents.emit(paused, downloads);
    },
    reset() {
      settingsEvents.clear();
      downloadEvents.clear();
      displayStateEvents.clear();
      settings = downloads = paused = battery = undefined;
      displayState = panelCalibration = deviceConfig = explicitPanelSupported = undefined;
    },
    dispose() {
      this.reset();
      if (root && root.lang === tags?.[0]) root.lang = previousLang;
    },
  };
}
