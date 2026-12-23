# P06b Turnip selector read: review draft, disabled

**Draft only.** This change contains a dependency-free policy fixture; it does not issue a capability, add a route, enable the Turnip row, or change any default. The same-name check in `host.jsx::connect` remains in force for both API versions. Do not generalize it to accept another plugin name or return a foreign bridge handle.

## Narrow contract

- A future host-owned adapter may consider only the authenticated LSFG-VK + SGSR instance reading the Armada Control Turnip selector. The non-legacy, exact `patch_tweaks` empty-operations request (`args: [[]]`) is the only modeled intent. No write/remove, legacy fallback, generic method dispatch, or cross-game query. The current AppID must come from the host, not the request.
- An independent owner decision on Aurora's native confirmation surface must bind source and target identities and their verified instances, this exact read action, current account and AppID, view and context generation, and an exclusive expiration measured on the host's monotonic clock. The fixture caps the window at 30 seconds; this is not a deployed setting. No persisted, ambient, or session trust satisfies it. A missing or failed check denies access.
- A future implementation must atomically consume the one-use review on dispatch. Re-read the live context before dispatch and before delivery, including expiration and generation; discard delayed output on close, cancellation, owner/account/game/view change, or source/target replacement, even if values later match again. The pure fixture checks bound values and an unused marker; it cannot prove authenticity, atomic consumption, view invalidation, or asynchronous behavior.
- Follow the existing local `read_armada_selector` projection path after independent review, not a remote RPC or raw config reply. Only the finite typed Turnip mode and necessary selector state for the current game (with its existing applicable default) are in scope. Do not return other games, environment values, paths, or credentials; ambiguous or missing evidence cannot be made to look enabled.

## Promotion gates

Run `node --test packaging/odin3/decky/turnip-read-contract.test.mjs` from the worktree root. This covers the isolated decisions only. #3 must review the broker design and identity source, then require native one-use/race tests, proof of current-game-only response, and zero dispatch on rejection. In a separately approved same-build QA run, correlate the genuine view/AppID, native receipt, projected read and UI result; check stale/cancel/cross-game cases and zero writes. Do not change P06b.02–.06 status on this fixture or on a read result.


## Wave52-S review: why this remains inert

At baseline `8f770b22`, there is no safe feature switch to enable:

- `host.jsx:657-662` binds API 2 and legacy API 1 to the current plugin name. The existing `host.test.mjs:192-207` rejects a foreign name without dispatch. Keep this intact; do not return a generic foreign handle or revive the legacy fallback.
- `host/runtime.rs:4920-4993` resolves the generic cross-plugin target from a name, not a verified installed/loaded incarnation. The non-strict generic path dispatches before Turnip review/projection; it is not an opt-in and must not back this feature. The dedicated read must not fall through to that path or alter default/strict policy. Metadata name/version/author alone are not both live instance identities.
- `host/runtime.rs:54-79` has distinct running/viewed policies. Pin an unambiguous current game from the host, not the request; #3 must settle the allowed running/viewed view (fail closed on conflict or missing data). Existing `Queue::decide` consumes a pending review and checks its deadline/context; completion checks `ContextFence` generation (`:1923-1928,2988-3026,5809-5823`) but not a dedicated review deadline or the target incarnation. Do not treat a successful generic review as this contract.
- For a separately reviewed implementation, bind the already authenticated source document and a verified target/config incarnation, owner, game and unique view/context epoch in the native pending record. Confirm the exact disclosure once, take before any read, and revalidate the exclusive monotonic deadline plus both incarnations/epoch immediately before result delivery. Cancellation/replacement/closing is terminal. Use a dedicated host-owned projected read, with no write branch, fallback or direct Loader RPC; preserve the existing current-game selector projection and do not export raw config.
- Required before enabling: #3 reviews the trusted identity source and owner-visible disclosure copy, then native integration tests demonstrate zero I/O when authorization is rejected before dispatch, single accepted read under replay/cancel races, no replies after deadline/context or instance changes, zero writes, and exact typed scope. Only after that, same-build device QA can claim selector UI behavior; this diff is not P06b acceptance.

The extended Node fixture models the receipt race and a finite selector specimen with no production imports. It cannot establish native UI behavior, trusted identity acquisition, or the production schema, and it neither reads config nor opens the bridge.
