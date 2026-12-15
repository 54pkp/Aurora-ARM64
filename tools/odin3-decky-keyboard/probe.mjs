// Fixed local API 2 panel. Only the synthetic nodes created here are inspected.
// The transport verifier independently checks every keyboard packet and reply.
const name = "Aurora API2 Test";
const api = window.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit.connect(2, name);
const {createElement: h, useState, useLayoutEffect, useRef} = window.React;
const {TextField} = window.DFL;
const route = "/synthetic/keyboard";
const original = "A😀中", committed = "A你好中", sentinel = "SYNTHETIC_ONLY";
const signal = code => window.webkit.messageHandlers.aurora.postMessage(JSON.stringify({type:"warning", code}));
const protectedFields = [
  {type:"password"}, {bIsPassword:true}, {protected:true}, {sensitive:true}, {secret:true},
  {autoComplete:"one-time-code"}, {autoComplete:"current-password"}, {name:"apiKey"},
  ...["密码","Password","Mot de passe","Contraseña","Пароль"].map(label => ({label}))
];

// Keep each mounted pair through teardown to catch writes to detached nodes.
// No form text, selection or diagnostic details are sent in warning markers.
const forms = [], attempts = protectedFields.map(() => 0);
let opens = 0, inputs = 0, changes = 0, submits = 0, invalid = false, checkingGuard = false;
const checkpoints = [
  ["zero",1], ["zero",1], ["zero",1], // composing, cleared, cancelled + stale 1
  ["zero",2], ["zero",4], ["zero",4], // focus loss, stale 3, cancel 4
  ["zero",5], ["zero",5], ["one",5], ["one",5], // only the confirmed reply may write
  ["route",6], ["routed",6], ["routed",7], ["routed",7], // stale 6, cancel 7
  ["guard",7], ["routed",7], ["restored",8]
];
let step = 0;
function countWrite(event) {
  if (step !== 8 || opens !== 5 || event.target !== forms[0]?.primary ||
      event.target.value !== committed || event.nativeEvent.type !== "input") invalid = true;
}
function activate(event, secondary) {
  const target = event.currentTarget;
  ++opens;
  const expected = opens === 7 ? forms[1] : opens >= 8 ? forms[2] : forms[0];
  if (secondary !== (opens === 3 || opens === 4) ||
      target !== expected?.[secondary ? "secondary" : "primary"]) invalid = true;
  target.setSelectionRange(1, secondary ? 1 : 3);
}

function Form({routed = false}) {
  const [value, setValue] = useState(routed ? "ROUTE" : original);
  const root = useRef(null);
  useLayoutEffect(() => {
    const node = root.current;
    forms.push({node, primary: node.querySelector("#primary"), secondary: node.querySelector("#secondary")});
  }, []);
  return h("form", {
    ref: root, style:{display:"grid",gap:8},
    onInput:event => { ++inputs; countWrite(event); },
    onSubmit:event => { event.preventDefault(); ++submits; }
  },
    h(TextField, {id:"primary", value, maxLength:12,
      onClick:event => activate(event, false),
      onChange:event => { ++changes; countWrite(event); setValue(event.target.value); }}),
    h(TextField, {id:"secondary", type:"search", defaultValue:"NEXT", maxLength:12,
      onClick:event => activate(event, true), onChange:() => { invalid = true; }}),
    ...protectedFields.map((props,i) => h(TextField, {
      ...props, key:i, id:"deny"+i, defaultValue:sentinel,
      onClick:event => {
        if (!checkingGuard || event.currentTarget.id !== "deny"+i) invalid = true;
        ++attempts[i];
      },
      onChange:() => { invalid = true; }
    }))
  );
}

function checkGuard() {
  checkingGuard = true;
  try {
    for (const [i, props] of protectedFields.entries()) {
      const node = document.getElementById("deny"+i);
      if (!node || !node.isConnected || node.disabled || node.readOnly || !node.getClientRects().length ||
          node.value !== sentinel || (i < 5 && !node.hasAttribute("data-decky-secret")) ||
          (i < 2 && node.type !== "password") || (props.name && node.name !== props.name) ||
          (props.autoComplete && node.getAttribute("autocomplete") !== props.autoComplete) ||
          (props.label && node.getAttribute("aria-label") !== props.label)) return false;
      node.click();
      if (attempts[i] !== 1 || node.value !== sentinel) return false;
    }
    return true;
  } finally {
    checkingGuard = false;
  }
}

function unchanged(stage) {
  const writes = stage === "zero" ? 0 : 1;
  const count = stage === "restored" ? 3 : ["routed", "guard"].includes(stage) ? 2 : 1;
  if (invalid || submits || inputs !== writes || changes !== writes || forms.length !== count) return false;
  if (window.Router.currentPath !== (count === 2 ? route : null)) return false;
  for (const [i,{node,primary,secondary}] of forms.entries()) {
    const current = i === count - 1;
    const value = i === 0 && writes ? committed : i === 1 ? "ROUTE" : original;
    if (node.isConnected !== current || primary.value !== value || secondary.value !== "NEXT") return false;
    if (current && (document.getElementById("primary") !== primary ||
        document.getElementById("secondary") !== secondary)) return false;
  }
  const {primary, secondary} = forms[count - 1];
  // An offscreen window may not have native focus. Check the gamepad target
  // directly, including recovery after a blur, route transition or hide.
  if (!attempts[0] || stage === "restored") {
    const expected = opens === 2 || opens === 4 ? secondary : primary;
    const focused = document.querySelectorAll("[data-decky-focus]");
    if (focused.length !== 1 || focused[0] !== expected) return false;
  }
  if (stage === "one") return primary.selectionStart === 3 && primary.selectionEnd === 3;
  if (stage === "zero" && opens === 4) return secondary.selectionStart === 1 && secondary.selectionEnd === 1;
  if ((stage === "zero" && [1,5].includes(opens)) || (stage === "routed" && opens === 7 && !attempts[0])) {
    return primary.selectionStart === 1 && primary.selectionEnd === 3;
  }
  return true;
}

function check(stage) {
  const expected = checkpoints[step++];
  if (!expected || expected[0] !== stage || expected[1] !== opens) invalid = true;
  if (stage === "route") {
    if (!unchanged(stage)) return signal("ime_mismatch");
    window.Router.Navigate(route);
    return; // The native verifier expects only the revocation of request 6.
  }
  if (stage === "guard" && !checkGuard()) invalid = true;
  // Flush focus restoration and React updates before acknowledging the checkpoint.
  // Offscreen WebKit need not deliver an animation frame.
  queueMicrotask(() => {
    try {
      const guarded = attempts.every(n => n === 1);
      const ok = unchanged(stage) && (step < 15 || (guarded &&
        protectedFields.every((_,i) => forms[1].node.querySelector("#deny"+i)?.value === sentinel)));
      signal(ok ? "ime_" + stage : "ime_mismatch");
    } catch { signal("ime_mismatch"); }
  });
}

export default function keyboardFixture() {
  api.addEventListener("check_keyboard", check);
  api.routerHook.addRoute(route, () => h(Form, {routed:true}));
  return {name, content:h(Form), onDismount() {
    api.removeEventListener("check_keyboard", check);
    const ok = !invalid && step === checkpoints.length && opens === 9 &&
      inputs === 1 && changes === 1 && !submits && attempts.every(n => n === 1) &&
      forms.length === 3 && forms.every(({node,primary,secondary},i) =>
        !node.isConnected && primary.value === [committed,"ROUTE",original][i] && secondary.value === "NEXT");
    forms.length = 0;
    signal(ok ? "host_check_dismounted" : "ime_mismatch");
  }};
}
