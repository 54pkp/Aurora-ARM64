// Synthetic API 2 fixture for the isolated, pinned WebKit host. No services.
const name = "Aurora Handoff";
const api = window.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit.connect(2, name);
const {createElement: h, useLayoutEffect} = window.React;
const {PanelSection, PanelSectionRow, DialogButton, Spinner} = window.DFL;
const clicks = [0, 0];
let first, second, mounted = 0, cleaned = 0, step = 0;
const send = data => window.webkit.messageHandlers.aurora.postMessage(JSON.stringify({type:"warning", ...data}));

function Panel() {
  useLayoutEffect(() => { mounted++; return () => { cleaned++; }; }, []);
  return h(PanelSection, {title:"合成页面"},
    h(PanelSectionRow, null, h(DialogButton, {
      id:"first", preferredFocus:true, onClick:() => clicks[0]++,
    }, "甲")),
    h(PanelSectionRow, null, h(DialogButton, {
      id:"second", onClick:() => clicks[1]++,
    }, "乙")),
    h(Spinner));
}

function inspect(index) {
  const a = document.getElementById("first"), b = document.getElementById("second");
  if (!a || !b || index !== step++ || index > 6) return send({code:"unexpected"});
  if (index === 0) { first = a; second = b; }
  const marks = document.querySelectorAll("[data-decky-focus]");
  const current = index === 4 ? null : [1,2,6].includes(index) ? b : a;
  const ok = first === a && second === b && mounted === 1 && !cleaned &&
    a.textContent === "甲" && b.textContent === "乙" &&
    marks.length === (current ? 1 : 0) && (!current || marks[0] === current);
  let geometry = {};
  if (current) {
    const box = current.getBoundingClientRect(), touch = b.getBoundingClientRect();
    const tx = Math.floor((touch.left + touch.right) / 2), ty = Math.floor((touch.top + touch.bottom) / 2);
    if (!b.contains(document.elementFromPoint(tx, ty))) return send({code:"miss"});
    geometry = {tx, ty, x:Math.floor(box.left - 3.5), y:Math.floor((box.top + box.bottom) / 2)};
    // Reuse the gallery's real focus ring pixel check with a fresh per-step tint.
    current.style.setProperty("--dfl-accent", "rgb(" + (20 + 15*index) + ", 205, 127)");
  }
  send({code:"handoff", index, ok, clicks, ...geometry});
}

function check(index) {
  const observer = new MutationObserver(ready);
  const timer = setTimeout(() => { observer.disconnect(); send({code:"timeout"}); }, 4000);
  function ready() {
    const label = document.querySelector(".dfl-spinner")?.getAttribute("aria-label");
    if (label !== (index < 2 ? "加载中" : "Cargando")) return;
    observer.disconnect();
    clearTimeout(timer);
    queueMicrotask(() => inspect(index));
  }
  observer.observe(document.body, {subtree:true, attributes:true, childList:true});
  queueMicrotask(ready);
}

export default function handoff() {
  api.addEventListener("handoff", check);
  return {name, content:h(Panel), onDismount() {
    api.removeEventListener("handoff", check);
    if (step !== 7 || mounted !== 1 || cleaned !== 1 || clicks[0] !== 1 || clicks[1] !== 2 ||
        document.querySelector("#root > *, [data-decky-focus]")) throw new Error("handoff teardown");
  }};
}
