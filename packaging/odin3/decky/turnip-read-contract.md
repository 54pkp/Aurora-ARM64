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

## Wave52-U candidate: native gate, not enabled

`host/runtime/turnip_read_opt_in.rs` is built **only under cfg(test)**. It advances the design to a per-attempt native state machine, not a renderer bridge, a feature flag, or a grant. Default and strict runtime policy stay unchanged. It accepts only the exact non-legacy empty tweaks read, refuses client-supplied scope, requires a matched one-shot native decision, and pins the same active/viewed nonzero AppID, owner, unique document and view/context generations plus verified source and target incarnations. Its monotonic 30 s deadline begins with review, is exclusive, and also applies at actual read admission and delivery. It consumes once, cancels terminally, and checks the existing finite selector projection against the admitted AppID.

**Do not wire yet.** The current generic cross-plugin route, even with a confirmed result, is not this gate. Before integration, #3 must review (1) a trusted per-view source bundle/document incarnation that invalidates on replacement or revoke, (2) an independently verified target package/config incarnation tied to the actual Armada read and invalidated on replacement, and (3) a dedicated owner-visible native disclosure showing source, target and exact current-game read. Do not mint a Loader permission or return a cross-plugin handle. Serialize cancel/close/account/game/view/code/target changes with admission and delivery; a worker queued before the deadline must check again immediately before I/O. The owner then confirms only that read. Require the ARM64 native tests, a real entry-point negative proving zero forwarding/reads/writes on rejection, and same-build UI/readback QA before considering any status move. Read-only selector evidence cannot establish write/apply/refresh linkage or calibration rollback (P06b.02-.06 remain BLOCKED).


## Wave52-V production entrance: wired to stop, not to read

The native `call_plugin_method` entrance now has a reservation seam before any argument normalization or generic Loader dispatch. The source latch `RESERVE_TURNIP_READ_FOR_REVIEW` is **false** in release: strict, default, and unrelated routes are unchanged. There is no user, plugin, environment, Cargo-feature, or saved-grant switch. Changing this source latch alone in a review build reserves only the LSFG → Armada `patch_tweaks` family on the existing eligible non-strict local route; it still sends only a denial and cannot start a native prompt, read a config, forward an RPC, or deliver data. Even matching host owner, active/viewed game and exact empty read are not authorization. Do **not** ship the review latch changed.

The existing one-shot broker stays test-only. Promotion needs #3 review of three independently testable boundaries:

1. **Identity:** bind the current authenticated source document and a verified Armada/config incarnation to the same request, not the display names or a cached manifest. The reader's existing file identity checks compare metadata around open; they do not supply owner approval or a versioned target/config proof. The eventual safe reader must tie the approved monotonic target identity to the actual config descriptors/revision it reads.
2. **Owner action:** present a dedicated native Allow-once/Deny sheet for those identities, current running/viewed AppID and selector-only data (including the applicable default). Request/sheet ID, owner, view/context epochs and exclusive TTL must survive review, admission and delivery; no generic Confirmed, remembered consent, permissive default or alternate dispatch fallback.
3. **Race and scope:** only a serialized take may admit I/O, and delivery must re-verify the deadline/identity and drop canceled or stale replies; enforce single consumption, zero calls/reads/writes for a rejected request, and projection to the current game's finite selector. Prove this at the actual native entrance before any separately authorized same-build device QA.

Node contract includes a static tripwire for the hard-disabled reservation and placement. Native Rust admission/clock regressions are not offline Node tests, and a missing Cargo run does not qualify P06b for PASS.

## Wave52-W enablement decision: NO-GO

There is still no supported opt-in switch, and this patch does not add one.
A read-only helper returning a narrow projection is not, by itself, an
authorized selector. The existing local reader checks a pathname and opened
file metadata, but does not prove that an independently reviewed Armada
configuration incarnation is the one read. The current authenticated view
and a displayed target name do not together attest two live incarnations.
The generic confirmation mechanism is not proof of the dedicated native
one-shot for this disclosure. Do not enable a review latch, return a foreign
bridge handle, or synthesize a successful selector reply while any of these
proofs is missing.

Before reconsidering, verify both identities including what the opened
configuration descriptors actually represent, show the scoped native
read-only decision, and serialize admission and reply with cancellation.
The same request **and** sheet identifier must match at decision, admission
and delivery; an unrelated callback must neither start a read nor consume
the matching attempt. Collect zero I/O on denial and no late delivery from
the real ingress in an isolated test before device QA. The Rust fixture
covers matching attempt keys only; the Node tripwire checks the broker is
test-only and that the inert reservation contains no read or dispatch hook.
These are not deployed UI, write, refresh-rate or calibration evidence.


## Wave52-X: bind readback to observed configuration, not just AppID

**Still no supported opt-in or UI switch.** The source latch stays false,
the broker remains test-only, and neither existing strict/normal behavior
nor the same-plugin binding in `host.jsx::connect` changes. Do not use a
generic Loader call, a remembered confirmation, or the review latch as a
substitute for the dedicated native route.

The fixture separates the Armada runtime incarnation from the config
revision and requires both in review, approval, admission, and delivery.
Delivery validates the reader's observed scope: a well-formed selector for
the same AppID with missing or different acquisition evidence is dropped
and cannot reopen the receipt. Proof metadata stays out of the reply.

Prerequisites remain missing: `loader::Loaded` supplies name/version/disabled
metadata, and the local reader checks files around open but does not attest
the coherent approved factory+override revision from the actual input
descriptors (including the absence of an override). A source bundle
fingerprint is not either target proof. Provide an independently verifiable
versioned target/config reader and dedicated native once-only decision;
prove admission/cancel/delivery and zero unauthorized I/O at the real entry
point, without echoing the requested revision as read evidence. Only then
review an explicit, default-off native entry. A verified read could populate
an observed selector; it does not enable sysmem/GMEM writes, apply, refresh
linkage or calibration rollback. The original Armada UI evidence in
`docs/odin3-game-mode.zh-CN.md` (qa-dsh33/34) shows no Turnip controls.
P06b.02-.06 remain BLOCKED.


## Wave52-Y: isolated acquisition seam, production still off

The test-only broker now admits the provider once and passes only the vetted
AppID, not the expected target/config revision. Delivery requires coherent
provider observations on both sides of acquisition, matching the reviewed
scope, and rechecks the live view/owner/context and the deadline. Tests
exercise zero provider calls on default denial/cancellation, replay,
configuration changes during acquisition, missing evidence, and stale
delivery. Neither the provider evidence nor the review key is exposed.

This is fixture wiring, not an identity source: real observations must come
from the independently verified target and the actual coherent descriptor
pair, including verified absence of an override. Same-path metadata samples
and values echoed from the request do not qualify. No Loader method,
configuration read, renderer switch, or new production prompt is wired;
existing behavior and the false release latch are unchanged. P06b remains
blocked on the trusted provider, dedicated native decision and isolated
entry-point evidence.


## Wave52-AA: verify prepared inputs before reading content

The cfg(test) contract now models **preflight -> content admission ->
delivery**. An approved one-shot starts only one preflight. The isolated
provider receives only AppID, then returns its independently observed scope
and a closure bound to that prepared input. If the scope is missing or
wrong, or the live owner/game/view/incarnations or monotonic TTL no longer
match after preflight, the closure is not called. A lost or failed attempt
cannot be replayed. After reading, require independently observed continuity
and check the live context and deadline again before delivery.

This proves zero fixture preflights without approval and zero fixture
content reads on bad preparation. It does not prove real descriptor
provenance, serialization, or that a production denial causes zero I/O.
The production prerequisites remain a verified local target incarnation,
one coherent trusted factory/override generation bound to the actual opened
descriptors (including authoritative absence), and the dedicated native
read-only disclosure. A name/version/disabled tuple, standalone pathname
metadata and generic native approval are not those proofs. Do not change
the release latch, strict/default policy, or the renderer; P06b.02-.06
remain BLOCKED. A projected read never proves sysmem/GMEM apply.

## Wave52-AB: dedicated native consent specimen and typed observation, still disabled

The test-only broker now has a separately modeled native sheet with an exact
source, target, current host AppID and **read-only current-game selector plus
applicable default** disclosure. Opening a sheet cannot admit preflight or
content. Its non-clonable answer is tied to the issued Review (request and
sheet, scope and monotonic lifetime); foreign/stale answers cannot consume
the current attempt. Explicit AllowOnce or Deny must come from the trusted
native owner, not a renderer, remembered consent or global setting.
A matching denied/expired/revoked attempt is terminal.

After existing independent preflight/readback checks, delivery now returns the
finite native SelectorReceipt, not Value. It contains AppID, an observed
global leaf and an optional current-game enabled/leaf pair; missing, null,
empty, sysmem and gmem are separately represented, not effective-mode
inference. Other keys, other games and raw/proof payloads fail closed. It
does not serialize into a renderer response or mint a capability.

No production hook, latch change, real confirmation UI, identity provider,
file access, Loader call, write or device action is added. Both incarnations,
the actual coherent descriptor revision and a real dedicated native owner
answer remain unproven; this is a test-only integration seam, not permission
to enable P06b or evidence of apply/refresh/rollback. Node's wire specimen and
static checks are isolated tests, not the native Rust tests nor device QA.

## Wave52-AC: attempt-local sheet/result identity (production remains off)

The assigned base 71db70bc did not contain AB commit d2fb2b64: all three
restricted Git blobs matched its parent 41000cb9 exactly. The AB test-only
changes are restored in this worktree before adding the following regression,
without altering the assigned base or any production ingress.

A private, non-serialized process-local attempt seal is minted for a
successful review in the test broker. It is carried by the issued native
sheet/answer and the admitted acquisition result. A foreign sheet or
receipt with coincident request/sheet IDs, scope, revisions and clock
ticks cannot consume the matching attempt. Cancellation and terminal
delivery discard the local seal. The test models two independent brokers
with deliberately identical fixture values, rejects cross-attempt
approval and delivery, then accepts the actual matching result.

This does not authenticate a plugin, supply a real native user action,
attest configuration descriptors, enable a switch, or constitute a
production capability. The actual identity/consent provider and serialized
native entrance remain unproven. Release latch stays false; no device,
configuration, cross-plugin or write operation is opened. P06b.02-.06 stay
BLOCKED. The Node tripwire is static; the Rust fixture requires separately
authorized native testing.

## Wave52-AE: existing native fence to fixture-only review and readback

The three AC file blobs at assigned base e55c9d38 are identical to bb1ae561
even though that original SHA is not an ancestor. This change does not recover
or repeat the AC patch.

A test-only call exercises the same reservation classifier and ContextFence
used by the native ingress. Running/viewed game, owner, generation and closed
state are sampled live from the fence. Independent fixture-only instance and
configuration proofs still have to match before the existing native sheet
can open. The same one-shot broker requires an explicit answer and delivers
only its typed current-game observation. Tests cover untouched strict and
malformed routes, zero fixture preflight on missing proof/sheet-only/denial,
one accepted read, and account round-trips with the same visible owner/game:
a change during preflight admits no content; after a read it drops the reply.
The test-only classifier helper is not a release latch or an entry in the
production dispatcher. No real approval, trusted input provider, config read,
Loader call, store/write or successful product evidence is added.
P06b.02-.06 stay BLOCKED until independent dual live identities, coherent
descriptor provenance and native assent are established and tested through
the actual isolated native route.

## Wave52-AF: stock Turnip row root-cause and isolated UI contract

Recorded evidence is QA42 (aurora.wave53, P06b.02-.06 BLOCKED), with the
original installed LSFG page on the running/visible TUNIC game. Its
`04c-opt-top.png` / `04d-opt-down1.png` and 12-item focus walkthrough
record the unavailable Turnip row and no dropdown focus. Earlier QA33
shows the identical meaning; QA34's Armada Control root is the target
plugin, not the source and has no Turnip selector.

The exact archived LSFG frontend in
`D:\Aurora-Tools\qa-evidence\qa-dsh42\device-src\lsfg-index.js` has
SHA256 `4e4e29b1a30d0302e8d011577a8e6abb48d5d09f050ab444408fa5b6efc25e35`
(132168 bytes, matches SHA256SUMS). The archived Armada main/tweaks
SHA256 are b63c44f0… and de64e856… respectively. Reading code, not executing
either backend: original patchTweaks first requests foreign API 2, catches
the connection error and retries API 1. The current host.jsx connect
same-name guard rejects both before call(). The stock effect sets
unavailable on rejection, leaves tweaks null and disables the row. This reproduces the observed symptom from current
source in isolation; the historical QA42 session does not include a
correlated native request trace proving exactly where that run failed.
The empty backend patch normally loads tweaks without saving, but this is
NOT proof of safe native cross-plugin dispatch or verified descriptor identity.

Run the optional archive regression with an explicitly supplied evidence
path (PowerShell, from this worktree):

```powershell
$env:AURORA_P06B_LSFG_ARCHIVE = 'D:\Aurora-Tools\qa-evidence\qa-dsh42\device-src\lsfg-index.js'
node --test packaging/odin3/decky/turnip-stock-archive.test.mjs
```

The test verifies the original archive digest/size, evaluates only the
Turnip component/function slice and current host.connect definition in
an isolated JS realm with inert hooks, and runs no real backend/RPC or
user input. Without the archive the evidence-dependent cases are explicitly
skipped. Negative host guard reproduces both rejected connects, zero calls
and disabled UI props. A deliberately synthetic finite readback establishes
only shape/label/options/selection compatibility (Auto/SYSMEM/GMEM, missing,
null, empty, global inheritance and disabled override). These are dropdown
props, NOT a rendered device row, gamepad focus, saved setting, or driver mode.

Critical NO-GO: the stock component ignores read_only/selector_only markers
for enabling the row; once tweaks is non-null, not busy and game override is
not disabled it exposes the write callback. The handler fetches again then
submits a nonempty patch. A fixture-only callback tests rejection before any
write. A narrow selector projection MUST NOT become a write-plan input:
a synthetic full TU_DEBUG value with noubwc,sysmem preserves noubwc when
switching to GMEM; a selector-only projection loses it. Do not disclose raw
flags to solve this; a read-only surface must be explicitly distinguished
from a separately reviewed safe host-owned write protocol. Do not fake
enabled=false, which misrepresents actual config.

No bridge handle, UI enablement, actual selector receipt, native consent,
verified live identity or runtime route is added. Production gate remains
off. Promotion requires the independently trusted dual identities and
descriptor scope, explicit native read decision, honest read-only UI / no
write access, native race and denial tests and separately authorized
same-build QA confirming actual UI state. P06b.02-.06 remain BLOCKED.

## Wave52-AG: isolated honest read-only presentation candidate

AF proved a finite readback populates writable stock dropdown props. AG
tests the opposite, a deliberately inert candidate on the same pinned archive.
An in-memory source specimen keeps the original bilingual labels, options,
mode resolution and description, but removes the entire cross-plugin bridge,
write planner and change handler. Its only delivery is a synthetic scoped
reviewed current-game selector. Both receipt markers and exact finite shape
must be present; no other-game/raw field, wrong app, missing proof or malformed
response can populate the selection. Missing proof now has a null selection,
not a fabricated Auto. With proof, actual selected mode and disabled-by-Armada
state remain honest, with explicit read-only description; the controls stay
disabled with no handler. Tests verify the actual Chinese option labels and
read-only props, reject synthetic attempted selection and check that no
generic connection/patch can occur. No source or capability in the installed
plugin changes; no generic host route, foreign handle, actual native proof,
real UI rendering, focus or approval, or hardware QA is claimed.

This is not the requested writable product dropdown, and cannot be promoted
by changing the release latch. A genuinely selectable setter requires a
separate approved write contract preserving hidden flags and independently
verified identities; a read-only observation must never be that input.
For future real integration, the trusted native host must construct and
invalidate the observed receipt rather than accept the fixture's boolean
or markers as authorization. The current host source and QA42 symptom remain
consistent; the archived Armada wrapper delegates load_tweaks to
armada_game_tweaks.load, whose actual merge implementation is not in the
available QA42 source archive. Do not equate the locally constructed
projection with the backend's actual merged defaults without proving it.
P06b.02-.06 stay BLOCKED.

## Wave52-AH: retire an already-delivered selector as well as pending reads

The stock effect depends on AppID only. An AppID remaining the same does
not prove the reviewed owner, view or descriptor incarnation is unchanged.
Dropping a late native response alone cannot clear data already delivered
into UI state. The AG isolated specimen now binds displayed observation
to a fresh non-serializable fixture scope identity (never reused). On each
render a missing/mismatched scope immediately hides the previous selection;
effect cleanup and live-scope check also drop late successes/rejections.
The same AppID can receive a replacement only from a freshly admitted
fixture scope. The actual current Dropdown renderer uses selected label,
then strDefaultLabel, then generic Select; the disabled candidate supplies
an explicit localized unavailable label with null selection instead.

Tests use synthetic render and hook/async lifecycle including shared AppID
epoch replacement, old worker finishing after the newest, closure before
delivery, and reissue after malformed receipt. No foreign bridge or write
handler returns. This is isolated props-level evidence, not a real React
mount, trusted native provider, authorization or actual focus/render QA.
A production design must atomically revoke the display token on account,
view, code, configuration or target changes and bind it to independently
verified native observation; neither this test scope nor the frontend may
mint the authority. Production hard gate unchanged; P06b.02-.06 BLOCKED.
