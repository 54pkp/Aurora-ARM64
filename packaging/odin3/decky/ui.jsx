import {configure, toast, useQuickAccessVisible} from "./ui/runtime.js";
import {GamepadButton} from "./ui/focus.js";
import * as controls from "./ui/controls.jsx";
import * as layers from "./ui/layers.jsx";
import {Tabs, sidebarFor} from "./ui/tabs.jsx";

export {move, setView, change, focusFirst, pointer, back} from "./ui/focus.js";

const staticClasses = {Title: "dfl-header", PanelSection: "dfl-section", PanelSectionTitle: "dfl-section-title"};
const gamepadDialogClasses = {NoMinWidth: "dfl-compact", Field: "dfl-field", FieldDescription: "dfl-description"};
const gamepadSliderClasses = {SliderTrack: "dfl-slider"};
const classMap = [staticClasses, gamepadDialogClasses, gamepadSliderClasses,
  {TabRowTabs: "dfl-tab-row", TabContentsScroll: "dfl-tab-content"}];

function patch(target, key, callback, after) {
  const original = target[key];
  const wrapper = function (...args) {
    if (!after) return callback.call(this, args);
    const result = original.apply(this, args);
    return callback.call(this, args, result) ?? result;
  };
  target[key] = wrapper;
  return {original, unpatch() { if (target[key] === wrapper) target[key] = original; }};
}

export function components({router, toasts, changed, context}) {
  configure({context, toasts, changed});
  const {domProps, ...widgets} = controls;
  const navigation = Object.isExtensible(router) ? router : {...router};
  navigation.NavigateToExternalWeb ??= () => toast("External links are unavailable");
  return {
    ...widgets, ...layers, Button: controls.DialogButton, Tabs, SidebarNavigation: sidebarFor(router),
    useQuickAccessVisible, definePlugin: factory => factory, Router: router, Navigation: navigation,
    GamepadButton, NavEntryPositionPreferences: {FIRST: 0, LAST: 1}, QuickAccessTab: {Decky: 999},
    staticClasses, gamepadDialogClasses, gamepadSliderClasses, classMap,
    findClassModule: predicate => classMap.find(predicate),
    // This environment has no Steam webpack registry. Report missing targets so
    // optional private integrations can take their own fallback path.
    findModuleExport: () => undefined, findModuleChild: () => undefined, fakeRenderComponent: () => undefined,
    afterPatch: (target, key, fn) => patch(target, key, fn, true),
    replacePatch: (target, key, fn) => patch(target, key, fn, false),
  };
}
