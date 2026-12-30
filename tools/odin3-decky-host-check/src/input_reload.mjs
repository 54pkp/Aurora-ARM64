// This fixed ESM is selected only for the two input_reload documents. It
// cannot send wire messages or request a service. Native Accept opens the
// production TextField; the checks read only this module's own synthetic input.
export default function plugin() {
  const name = "Aurora API2 Test";
  const init = window.__DECKY_SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED_deckyLoaderAPIInit;
  const api = init.connect(2, name);
  let field = null, changes = 0, phase = 0;
  const has = (value, count) => field != null && field.value === value && changes === count;
  const inspect = point => {
    if (point === "pristine") {
      phase = phase === 0 && field?.isConnected && has("", 0) ? 1 : -1;
    } else if (point === "finished") {
      phase = phase === 1 && field?.isConnected && has("fresh", 1) ? 2 : -1;
      // A normal Back is the ordered barrier after both input actions. If
      // the DOM check failed, onDismount below refuses the lifecycle receipt.
      window.Router.GoBack();
    } else {
      phase = -1;
    }
  };
  api.addEventListener("inspect_input", inspect);
  return {
    name, alwaysRender: true,
    content: window.React.createElement(window.DFL.TextField, {
      "aria-label": "Fixture edit", defaultValue: "", maxLength: 12,
      ref(node) { if (node) field = node; },
      onChange() { changes++; },
    }),
    onDismount() {
      // release() unmounts React before this callback. Retain only our fixed
      // field until here, so both the zero-write and one-write cases are real.
      const ok = (phase === 0 && has("", 0)) || (phase === 2 && has("fresh", 1));
      api.removeEventListener("inspect_input", inspect);
      field = null;
      if (!ok) throw new Error("input reload fixture mismatch");
    },
  };
}
