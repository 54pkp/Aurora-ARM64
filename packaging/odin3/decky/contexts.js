// K09: the page input layer and the SteamUI service layer must not share one
// readOnly flag. The original Wine Cellar UI must stay navigable (tabs, About,
// category switching, read-only dialogs) so write buttons can be clicked and
// then rejected by the host; only services (SteamUI writes, external links,
// Steam restart) are read-only. NPU and every other plugin keep the existing
// single context unchanged.
export function contextsFor(context) {
  const local = context && context.localBridge && typeof context.localBridge.url === "string";
  if (!local) return {ui: context, services: context};
  return {
    ui: Object.freeze({...context, readOnly: false}),
    services: Object.freeze({...context, readOnly: true}),
  };
}
