// K09 strict mode keeps the page input layer and SteamUI service layer apart.
// The original Wine Cellar UI must stay navigable so write buttons can be
// clicked and then rejected by the host; only services are forced read-only.
// Wave 52 default mode (strictConsent=false from the native host) must not add
// a JavaScript-side permission lock: the Rust host has already decided whether
// this document-token view is full-local-allow and supplies its readOnly value.
// Missing strictConsent keeps legacy fail-closed K09 behaviour for old hosts.
export function contextsFor(context) {
  const local = context && context.localBridge && typeof context.localBridge.url === "string";
  if (!local) return {ui: context, services: context};
  if (context.strictConsent === false) return {ui: context, services: context};
  return {
    ui: Object.freeze({...context, readOnly: false}),
    services: Object.freeze({...context, readOnly: true}),
  };
}
