// Synthetic original ESM. All sessions run exactly these bytes.
const manifest = {name: "Aurora API2 Test"};
const init = window.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit;
const api = init.connect(2, manifest.name);
const apply = api.callable("apply_probe");
const post = value => window.webkit.messageHandlers.aurora.postMessage(JSON.stringify(value));
const React = window.React;
const h = React.createElement;
let dismounted = false;

function Panel() {
  const [state, setState] = React.useState("");
  React.useEffect(() => {
    let settle;
    const progress = new Promise(resolve => { settle = resolve; });
    const onProgress = (label, seq) => settle({label, seq});
    // Only the native test driver can ask the fixture to exercise the
    // duplicate-id failure. The production ID counter remains unmodified.
    const replay = (id, type) => post({type, id, method: "apply_probe", args: ["伪造", 99]});
    // Capture only the real JS request watchdog for a synthetic expiry.
    // No production timeout or native permission is overridden.
    let expire, expiring = false;
    const expireProbe = () => {
      if (!expire) return;
      expiring = true;
      expire();
    };
    api.addEventListener("expire_probe",expireProbe);
    api.addEventListener("progress", onProgress);
    api.addEventListener("check_duplicate", replay);
    (async () => {
      if (api._version !== 2) throw new Error("API");
      let refused = false;
      const timer = window.setTimeout;
      let first;
      try {
        window.setTimeout = (fn,ms,...args) => {
          const handle=timer.call(window,fn,ms,...args);
          if(ms===110000)expire=()=>{clearTimeout(handle);fn(...args)};
          return handle;
        };
        first = apply("拒绝", 7);
      } finally {window.setTimeout=timer;}
      try { await first; }
      catch (e) {
        if (expiring) {
          if (e.message !== "Decky request timed out. Check the result before retrying.") throw e;
          if (!dismounted) setState("watchdog");
          return;
        }
        refused = e.message === "Not approved";
      }
      if (!refused) throw new Error("refusal");
      const [receipt, event] = await Promise.all([apply("确认", 7), progress]);
      if (receipt.text !== "确认回执" || event.label !== "事件" || event.seq !== 17) throw new Error("receipt");
      if (!dismounted) setState(receipt.text + event.label);
    })().catch(() => { if (!dismounted) setState("failed"); });
    return () => {
      api.removeEventListener("expire_probe",expireProbe);
      api.removeEventListener("progress", onProgress);
      api.removeEventListener("check_duplicate", replay);
    };
  }, []);
  const success = state === "确认回执事件";
  // Repeated first glyph and U+FFFD provide two independent visual controls.
  const cells = success ? Array.from(state + state[0] + "\uFFFD") : [];
  return h("div", {style:{position:"fixed", inset:0, backgroundColor:"#101923", margin:0, padding:0}},
    h("div", {style:{position:"absolute", left:0, top:0, height:40, width:480,
      backgroundColor:success ? "#1c9958" : state === "watchdog" ? "#e7af3c" : state ? "#be2333" : "#245686"}}),
    cells.map((text,i) => h("span",{key:i, style:{
      position:"absolute",display:"block",textAlign:"center",left:28+52*i,top:72,width:52,height:64,
      lineHeight:"64px",fontFamily:"'Noto Sans CJK SC', 'Noto Sans CJK TC', sans-serif",
      fontSize:34,fontWeight:"400",color:"#ffffff",padding:0,margin:0}},text))
  );
}

export default function plugin() {
  return {name:manifest.name, content:h(Panel), onDismount() {
    dismounted = true;
    // The host only acknowledges a completed synchronous dismount.
  }};
}
