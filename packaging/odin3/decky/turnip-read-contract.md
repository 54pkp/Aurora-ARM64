# P06b Turnip selector read: review draft, disabled

**Draft only.** This change contains a dependency-free policy fixture; it does not issue a capability, add a route, enable the Turnip row, or change any default. The same-name check in `host.jsx::connect` remains in force for both API versions. Do not generalize it to accept another plugin name or return a foreign bridge handle.

## Narrow contract

- A future host-owned adapter may consider only the authenticated LSFG-VK + SGSR instance reading the Armada Control Turnip selector. The non-legacy, exact `patch_tweaks` empty-operations request (`args: [[]]`) is the only modeled intent. No write/remove, legacy fallback, generic method dispatch, or cross-game query. The current AppID must come from the host, not the request.
- An independent owner decision on Aurora's native confirmation surface must bind source and target identities and their verified instances, this exact read action, current account and AppID, view and context generation, and an exclusive expiration measured on the host's monotonic clock. The fixture caps the window at 30 seconds; this is not a deployed setting. No persisted, ambient, or session trust satisfies it. A missing or failed check denies access.
- A future implementation must atomically consume the one-use review on dispatch. Re-read the live context before dispatch and before delivery, including expiration and generation; discard delayed output on close, cancellation, owner/account/game/view change, or source/target replacement, even if values later match again. The pure fixture checks bound values and an unused marker; it cannot prove authenticity, atomic consumption, view invalidation, or asynchronous behavior.
- Follow the existing local `read_armada_selector` projection path after independent review, not a remote RPC or raw config reply. Only the finite typed Turnip mode and necessary selector state for the current game (with its existing applicable default) are in scope. Do not return other games, environment values, paths, or credentials; ambiguous or missing evidence cannot be made to look enabled.

## Promotion gates

Run `node --test packaging/odin3/decky/turnip-read-contract.test.mjs` from the worktree root. This covers the isolated decisions only. #3 must review the broker design and identity source, then require native one-use/race tests, proof of current-game-only response, and zero dispatch on rejection. In a separately approved same-build QA run, correlate the genuine view/AppID, native receipt, projected read and UI result; check stale/cancel/cross-game cases and zero writes. Do not change P06b.02–.06 status on this fixture or on a read result.
