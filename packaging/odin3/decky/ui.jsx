import {classes, configure, toast, useQuickAccessVisible} from "./ui/runtime.js";
import {GamepadButton, GamepadEvent} from "./ui/focus.js";
import * as controls from "./ui/controls.jsx";
import * as layers from "./ui/layers.jsx";
import {Tabs, sidebarFor} from "./ui/tabs.jsx";

export {move, setView, change, focusFirst, pointer, back} from "./ui/focus.js";

const staticClasses = {
  Title: "dfl-header", PanelSection: "dfl-section", PanelSectionTitle: "dfl-section-title",
  PanelSectionRow: "dfl-row", Tab: "dfl-tab", Selected: "dfl-selected", Highlight: "dfl-highlight",
  Content: "dfl-content", Label: "dfl-label", Description: "dfl-description",
  Field: "dfl-field", FieldLabel: "dfl-label", FieldChildren: "dfl-control", FieldIcon: "dfl-icon",
  DialogButton: "dfl-button", Primary: "dfl-primary", Secondary: "dfl-secondary",
  Disabled: "dfl-disabled", Focused: "gpfocus", QuickAccessMenu: "plugin-content",
  Footer: "dfl-footer", Header: "dfl-header", TextField: "dfl-input",
};
const gamepadDialogClasses = {
  NoMinWidth: "dfl-compact", Field: "dfl-field", FieldDescription: "dfl-description",
  FieldLabel: "dfl-label", FieldChildrenInner: "dfl-control", FieldChildrenWithIcon: "dfl-control",
  FieldIcon: "dfl-icon", DialogButton: "dfl-button", Primary: "dfl-primary", Secondary: "dfl-secondary",
  ModalPosition: "dfl-layer", HighlightOnFocus: "dfl-focus",
  ControlsListOuterPanel: "dfl-controls", ControlsListChild: "dfl-row",
};
const gamepadSliderClasses = {
  SliderTrack: "dfl-slider", SliderTrackDark: "dfl-slider", SliderHandle: "dfl-slider-handle",
  SliderHandleContainer: "dfl-slider-handle-container", SliderNotchContainer: "dfl-notches",
  SliderNotchTick: "dfl-notch-tick", SliderNotchLabel: "dfl-notch-label",
  Icon: "dfl-icon", DescriptionValue: "dfl-description",
};
const classMap = [staticClasses, gamepadDialogClasses, gamepadSliderClasses,
  {TabRowTabs: "dfl-tab-row", TabContentsScroll: "dfl-tab-content"}];

const QuickAccessTab = Object.freeze({
  Notifications: 0, RemotePlayTogetherControls: 1, VoiceChat: 2, Friends: 3,
  Settings: 4, Perf: 5, Help: 6, Soundtrack: 7, Soundtracks: 7, VRBatteries: 8, Decky: 999,
});

function patch(target, key, callback, mode) {
  if (!target || typeof target[key] !== "function") {
    return {original: target?.[key], unpatch() {}};
  }
  const original = target[key];
  const wrapper = function (...args) {
    if (mode === "before") {
      callback.call(this, args);
      return original.apply(this, args);
    }
    if (mode === "replace") return callback.call(this, args);
    const result = original.apply(this, args);
    return callback.call(this, args, result) ?? result;
  };
  target[key] = wrapper;
  return {original, unpatch() { if (target[key] === wrapper) target[key] = original; }};
}

function safeFilter(filter, item) {
  try { return !!filter(item); } catch { return false; }
}

function findModule(filter) {
  if (typeof filter !== "function") return undefined;
  return classMap.find(mod => safeFilter(filter, mod));
}

function findAllModules(filter) {
  if (typeof filter !== "function") return [];
  return classMap.filter(mod => safeFilter(filter, mod));
}

function findModuleByExport(filter) {
  if (typeof filter !== "function") return undefined;
  for (const mod of classMap) {
    for (const value of Object.values(mod)) {
      if (safeFilter(filter, value)) return mod;
    }
  }
  return undefined;
}

function findInTree(tree, filter, {walkable = null, ignore = []} = {}) {
  if (!tree || typeof filter !== "function") return undefined;
  const seen = new WeakSet();
  const stack = [tree];
  while (stack.length) {
    const node = stack.pop();
    if (!node || typeof node !== "object") continue;
    if (seen.has(node)) continue;
    seen.add(node);
    if (safeFilter(filter, node)) return node;
    if (Array.isArray(node)) {
      for (let i = node.length - 1; i >= 0; i--) stack.push(node[i]);
      continue;
    }
    const keys = walkable ?? Object.keys(node);
    for (let i = keys.length - 1; i >= 0; i--) {
      const key = keys[i];
      if (ignore.includes(key)) continue;
      if (key in node) stack.push(node[key]);
    }
  }
  return undefined;
}

function findInReactTree(node, filter) {
  return findInTree(node, filter, {walkable: ["props", "children", "child", "sibling"]});
}

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const wrapReactType = node => node;
const useParams = () => ({});

export function components({router, toasts, changed, context}) {
  configure({context, toasts, changed});
  const {domProps, ...widgets} = controls;
  const navigation = Object.isExtensible(router) ? router : {...router};
  navigation.NavigateToExternalWeb ??= () => toast("External links are unavailable");
  return {
    ...widgets, ...layers, Button: controls.DialogButton, Tabs, SidebarNavigation: sidebarFor(router),
    useQuickAccessVisible, definePlugin: factory => factory, Router: router, Navigation: navigation,
    GamepadButton, GamepadEvent, NavEntryPositionPreferences: {FIRST: 0, LAST: 1}, QuickAccessTab,
    staticClasses, gamepadDialogClasses, gamepadSliderClasses, classMap,
    findClassModule: predicate => typeof predicate === "function" ? classMap.find(m => safeFilter(predicate, m)) : undefined,
    findModule, findAllModules, findModuleByExport, findInTree, findInReactTree,
    // This environment has no Steam webpack registry. Report missing targets so
    // optional private integrations can take their own fallback path.
    findModuleExport: () => undefined, findModuleChild: () => undefined, fakeRenderComponent: () => undefined,
    beforePatch: (target, key, fn) => patch(target, key, fn, "before"),
    afterPatch: (target, key, fn) => patch(target, key, fn, "after"),
    replacePatch: (target, key, fn) => patch(target, key, fn, "replace"),
    wrapReactType, sleep, joinClassNames: classes, useParams,
  };
}
