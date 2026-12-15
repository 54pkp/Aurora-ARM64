// API 2 fixture for the isolated WebKit guest. No RPC, files or external resources.
const name = "Aurora Gallery";
const api = window.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit.connect(2, name);
const {createElement: h, useLayoutEffect, useState} = window.React;
const {PanelSection, PanelSectionRow, ToggleField, SliderField, DialogButton,
  ModalRoot, Tabs, Menu, MenuItem, showModal, showContextMenu} = window.DFL;
const send = data => window.webkit.messageHandlers.aurora.postMessage(JSON.stringify({type: "warning", ...data}));
const counts = {toggle: 0, slider: 0, modal: 0, menu: 0, unexpected: 0};
let mounted = 0, cleaned = 0, step = 0, lastScroll = 0;

function more(i) {
  if (i !== 7) counts.unexpected++;
  counts.menu++;
  showContextMenu(h(Menu, {label: "更多设置"},
    h(MenuItem, {id: "choice", onSelected: () => counts.unexpected++}, "应用设置")));
}

function Settings() {
  const rows = Array.from({length: 22}, (_, n) => h(PanelSectionRow, {key: n},
    h(DialogButton, {id: "row" + (n+1), preferredFocus: !n, onClick: () => more(n+1)},
      "第" + (n+1) + "项中文设置")));
  return h(ModalRoot, null, h(Tabs, {tabs: [
    {id: "main", title: "全局设置", content: rows},
    {id: "other", title: "游戏独立设置", content: "其他设置"},
  ]}));
}

function Panel() {
  const [enabled, toggle] = useState(false);
  const [value, slide] = useState(20);
  useLayoutEffect(() => { mounted++; return () => { cleaned++; }; }, []);
  return h(PanelSection, {title: "界面测试"},
    h(ToggleField, {label: "启用设置", checked: enabled, onChange: v => { counts.toggle++; toggle(v); }}),
    h(DialogButton, {disabled: true, onClick: () => counts.unexpected++}, "不可用"),
    h(SliderField, {label: "显示比例", value, min: 0, max: 100, step: 5, showValue: true,
      onChange: v => { counts.slider++; slide(v); }}),
    h(DialogButton, {id: "open", onClick: () => { counts.modal++; showModal(h(Settings)); }}, "更多选项"));
}

function inspect(index) {
  const dialogs = document.querySelectorAll(".dfl-layer");
  const focus = document.querySelectorAll("[data-decky-focus]");
  const node = focus[0], toggle = document.querySelector('[role="switch"]');
  const slider = document.querySelector('input[type="range"]');
  if (!node || !slider || !toggle) return send({code: "gallery_error"});
  const target = node === toggle ? "toggle" : node === slider ? "slider" : node.id;
  const scope = dialogs[dialogs.length-1]?.querySelector(".dfl-card") ?? document.querySelector(".plugin-content");
  const box = scope.getBoundingClientRect(), rect = node.getBoundingClientRect();
  const bar = scope.querySelector('[role="tablist"]')?.getBoundingClientRect();
  const top = Math.max(0, box.top, bar?.bottom ?? 0);
  const label = node.getAttribute("aria-label") ?? node.textContent;
  const style = getComputedStyle(node);
  const y = Math.floor((rect.top + rect.bottom) / 2);
  const x = Math.floor(rect.left - 3.5);
  const hit = document.elementFromPoint((rect.left + rect.right) / 2, y);
  const ok = index === step++ && mounted === 1 && cleaned === 0 && focus.length === 1 &&
    scope.contains(node) && node.contains(hit) && !node.closest("[inert],:disabled,[aria-disabled=true]") &&
    /[一-龥]/.test(label) && rect.width > 0 && rect.height > 0 &&
    rect.left >= Math.max(0, box.left) && rect.right <= Math.min(innerWidth, box.right) + 1 &&
    rect.top >= top - 1 && rect.bottom <= Math.min(innerHeight, box.bottom) + 1 &&
    style.outlineStyle === "solid" && style.outlineWidth === "3px" && style.outlineOffset === "2px";
  const scroll = Math.round(scope.scrollTop);
  const direction = Math.sign(scroll - lastScroll);
  lastScroll = scroll;
  // Tint only the production focus ring. Sample its left edge in the GTK
  // snapshot so stale frames, clipped rings and blank PNGs cannot pass.
  node.style.setProperty("--dfl-accent", "rgb(" + (20 + 15*index) + ", 205, 127)");
  send({code: "gallery", index, target, ok, x, y, depth: dialogs.length, scroll, direction,
    enabled: toggle.getAttribute("aria-checked"), value: slider.valueAsNumber, ...counts});
}

function check(index) {
  // Popup roots may commit after the key handler. No animation clock required.
  const expected = index === 9 ? 2 : index >= 6 && index <= 10 ? 1 : 0;
  const observer = new MutationObserver(ready);
  const timeout = setTimeout(() => { observer.disconnect(); send({code: "gallery_timeout"}); }, 4000);
  function ready() {
    if (document.querySelectorAll(".dfl-layer").length !== expected) return;
    observer.disconnect();
    clearTimeout(timeout);
    queueMicrotask(() => inspect(index));
  }
  observer.observe(document.body, {subtree: true, childList: true});
  queueMicrotask(ready);
}

export default function gallery() {
  api.addEventListener("gallery", check);
  return {name, content: h(Panel), onDismount() {
    api.removeEventListener("gallery", check);
    if (step !== 14 || mounted !== 1 || cleaned !== 1 ||
        document.querySelector("#root > *, .dfl-layer, [data-decky-focus]")) {
      throw new Error("gallery teardown");
    }
  }};
}
