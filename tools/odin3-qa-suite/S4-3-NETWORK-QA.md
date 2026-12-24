# S4-3 — isolated network-cut rehearsal and next QA gates

This is a **synthetic transport rehearsal**, not an Aurora binary, a runnable
Steam/CDN/Workshop/Cloud emulator, or device acceptance. It never changes a
network interface, firewall, DNS, proxy, sshd, Wi-Fi, real account, official
VDF, real save, or an installed title. All responses are generated fixed bytes.
The default action is a read-free plan; the only socket action is explicit.

From this repository's tools/odin3-qa-suite/fixtures directory (Python 3.9+):

    python -B s4_3_network_rehearsal.py plan
    python -B s4_3_network_rehearsal.py rehearse
    python -B -m unittest -v test_s4_3_network_rehearsal test_fixtures

The rehearsal uses two simultaneous IPv4 127.0.0.1:0 listeners with separate
random fixture-only request markers. Direct socket connections to the
literal loopback address ignore proxy environment and perform no name
resolution. Each listener accepts only its exact generated GET routes; no
upstream, arbitrary host/port/path, write endpoint, executable, or command
is configurable. Fault state is owned in-memory, limited to one route and
restored in a finally block. Download/update cut after half a body with a
declared complete Content-Length. Cloud closes its own connection before
headers. Management traffic and other listeners are not interfered with
(the content health GET is only a synthetic independence control; it does
not probe SSH). Closing the context closes its private listener and bounded
worker. FixtureGate creates a fresh sibling fixture directory and restores
its known JSON bytes with digest verification; installed/save bytes here
are just inert hex values. No input paths or existing data roots accepted.
Unexpected entries/links/marker substitutions block cleanup; inspect a
leftover synthetic run rather than recursively deleting it. Hard process
termination can leave that synthetic directory, but cannot leave network
rules or external service changes: none are created.

Output: stdout JSON, exit 0 for a plan or verified fixture rehearsal, exit
2 for a blocked/failed rehearsal. Device QA and every product row remain
not_run even when fixture_result=passed. Do not update SSoT from this output.

## Single preflight entry for subsequent QA

From the same fixtures directory:

    python -B s4_3_isolation_preflight.py plan
    python -B s4_3_isolation_preflight.py rehearse
    python -B -m unittest -v test_s4_3_isolation_preflight

The explicit rehearse action executes just the owned loopback fixture.
Each row records the fixed service/route/mode, baseline/interrupted/recovered
state digests, both independent control GET byte digests in all three
phases, observed cut length and verified recovered content digest. The
report contains original/restored fixture file digests and sizes after
cleanup; no real save bytes, paths, connection tokens, or host credentials.
The download prefix, old Workshop revision and Cloud pending identity
are checked by the scenario before the corresponding receipt is emitted.

For the two-stage route, use a trusted dedicated Linux ARM64 staging host
and the exact same reviewed prebuilt artifact SHA-256 pins as below:

    python3 -B s4_3_isolation_preflight.py run --client /qa-staged/client-test --client-sha256 CLIENT_SHA256 --depot /qa-staged/depot-test --depot-sha256 DEPOT_SHA256

The run action first calls the existing pinned native bwrap/FD runner with
the unchanged arguments and requires all seven exact tests and separate
namespace receipts before opening any synthetic listener. Then it performs
the three loopback scenarios with no product binary or network settings
involved. The stages are separate observations; even a combined successful
receipt is not an integrated Aurora download, live Cloud reconnect, or
independent host-management rollback proof. There is no fallback to an
unisolated native invocation. A stage failure returns exit 2, identifies
the blocked stage, provides a fixed gate reason when safe, and never
promotes a product status. A completed stage
can remain in the report when the later stage blocks. Rehearse alone
does not accept artifact options and labels native as not_run; a successful
combined result is both_fixture_stages_passed. All product rows and device
QA remain not_run; do not promote SSoT. No network interface, SSH, Wi-Fi,
firewall, proxy, DNS, existing fixture paths, or real saves are modified.

## Runnable independent-worker synthetic matrix (Windows or Linux)

    python -B s4_3_rehearsal_matrix.py plan
    python -B s4_3_rehearsal_matrix.py run
    python -B -m unittest -v test_s4_3_rehearsal_matrix

The new explicit run is a stronger local synthetic precheck: each of the
three fixed case IDs executes serially in its own fresh Python worker with
a separate FixtureGate root and two ephemeral IPv4 loopback listeners.
The parent sets a 30-second child timeout, uses its own interpreter in
isolated/no-site mode with the trusted sibling fixture source explicitly
selected, and verifies the exact case, unique nonce, actual child PID,
process exit, state and rollback receipts before starting the next case.
The server-side **actual accepted GET ledger** now must match the exact
ordered target cut/retry and independent control requests for each case;
no extra retry, missing control, or incidental connection error counts.
No caller-selected paths, executable, network destination, root, or
arbitrary child command is accepted. A successful worker proves only
its synthetic local transport and restore, not OS network isolation,
real host management-channel health or production acceptance.

Output JSON contains three separate validated fixture receipts on exit
0 (synthetic_workers_passed) and native_status/device_qa/product_status
all not_run. Exit 2 stops at the first failure; later cases remain
not_run. A timeout stops only the child that this launcher created and
marks its cleanup unproven (the OS closes its sockets; it may have left
its synthetic agy-test-run-* root). Never automatically delete or adopt
an unproven root: stop, inspect only the owned synthetic fixture location,
and have an authorized operator verify identity/marker before cleanup.
Before and after each worker the matrix checks only the fresh-root name
prefix in its own fixture-source directory and refuses any unresolved
leftover (including links or unexpected entries). No contents are read
or removed by this gate. Keep the existing pinned
native preflight run separately; this matrix does not run ARM64/bwrap.
No external transport, interface, firewall, SSH, Wi-Fi, DNS, real device
or save is touched. Do not convert fixture success to SSoT PASS.

## Intentional-abort recovery matrix

    python -B s4_3_rehearsal_matrix.py abort

This is a separate negative rehearsal, not normal transaction completion.
Each fixed worker throws a private, deliberate fixture exception *inside*
the local target's fault context, after the actual partial-body/disconnect
witness and both control probes, but before re-fetch publication. The
exception unwind must release all owned fault settings; the target's full
bytes are then read once only as a transport-availability probe, never
committed. The prepared fixture-state digest must remain identical in
baseline/interrupted/transport_restored_no_commit; no next chunk request,
new installed revision, or cleared Cloud pending marker is allowed in
this abort path. The original FixtureGate files must still restore exactly
and the fresh root be removed. Unexpected exceptions, wrong case/mode,
failed recovery, changed state, or extra request block; no fallback.

Exit 0 reports synthetic_abort_workers_recovered_no_commit, each receipt
abort_recovered_no_commit, with application_commit false. The nonce/PID
envelope also binds run vs abort, so a normal completion receipt cannot
satisfy this gate or vice versa. The independent process timeout/leftover
guard still applies, but intentional abort is only a controlled Python
exception, **not** an external signal or hard-kill trial. No real account,
network interface, sshd, Wi-Fi or existing save is involved. ARM64/native
and all product/device rows remain not_run. Run normal and abort matrices
separately if QA needs both outcomes; do not promote SSoT or call this
production cancellation proof.

## Independent parent-process loopback witness

    python -B s4_3_independent_witness.py plan
    python -B s4_3_independent_witness.py run
    python -B -m unittest -v test_s4_3_independent_witness

Earlier per-case control GETs were served by two owned listeners in the
same child. This separate precheck adds a third owned, ephemeral
loopback listener in the parent, independent of the faulted child
process. Neither its address nor marker is provided to the child.
The fixed six workers (three normal and three abort) run serially.
The child emits a bounded case/mode/nonce/PID-bound fault event **inside**
the actual fault scope and waits for a matching acknowledgement on its
private stdin pipe. During that held-fault barrier the parent obtains a
real byte-verified GET from its own listener. Only then does it send the
acknowledgement tied to the exact event SHA and control bytes. The child
rechecks the fault and prepared state before release, verifies recovery,
and binds the event to its final receipt. The parent also probes before
launch and after completion, and requires exactly three accepted GETs.
This is causal evidence of a separate synthetic control connection
remaining usable during the scoped interruption, not timestamp-only
correlation and not a measurement of the real sshd or physical network.

Exit 0 requires all six distinct verified worker receipts, each
with parent before/during/after control SHA, exact held-fault event
SHA and closed listener, plus the existing state/rollback/cleanup
witnesses. Exit 2 stops at the first missing/wrong event, acknowledgement,
control, worker result, provenance mismatch or leftover fixture; unknown
cleanup stays unproven and no later cases launch. Timeout can stop only
the worker this harness created. No caller-supplied endpoints, executable,
shell, fixture root, network controls, real save or service credentials.
The parent witness is strictly synthetic; external_management_status,
native_status, device_qa and each product_status remain not_run. Do
not use this result as actual host-management or product QA proof;
the pinned ARM64/native gate and independent approved device evidence
remain separate prerequisites.

For an explicitly scoped rehearsal, select exactly one fixed row and mode:

    python -B s4_3_independent_witness.py run-one --row L08.11 --mode run
    python -B s4_3_independent_witness.py run-one --row L11.08 --mode abort
    python -B s4_3_independent_witness.py run-one --row G01c.06 --mode run

Both options are required and only the three rows shown and modes `run` /
`abort` are accepted. The selected worker uses the same held-fault,
independent control and rollback gates; the five other cases are not run.
A separate scoped schema and `scoped_independent_loopback_witness_passed`
result distinguish one case from the six-worker gate. This does not authorize
device operation or promote any product row.

## Mapping to the real QA task

| ID | What the executable fixture checks | Required before production QA |
| --- | --- | --- |
| L08.11 | Actual short TCP body, full verified chunk preserved, retry at incomplete chunk, final combined hash, independent cloud control reachable. | A positively identified disposable download worker, private library/account and true scoped fault on its transport. There is currently no proven endpoint override for the full Aurora login+CDN path. |
| L11.08 | Complete v1 fixture bytes/identity remain on interrupted v2 transfer, one verified fresh v2 replaces only after complete receipt; local-save fixture unchanged. | A real private Workshop item with a fully installed old version, an independently verified newer version and actual update receipt. A first install, metadata refresh, Sync-now or copied old ACF is not an update. |
| G01c.06 | Separate cloud connection drop while content health remains reachable; exact pending identity and unchanged local-save bytes; explicit readback after restoration. | A dedicated disposable AppID/save root/account with separate Cloud transport, known old and new versions, and actual Cloud-specific failure/retry or conflict evidence. |

### Next QA — stop conditions and evidence (not implemented as live actions)

1. Record the deployed candidate binary hash/build, exact disposable fixture
   identity, process instance/connection generation, and previous private
   state hashes. Keep a separate independently working management channel.
   No device-side privileged network cutoff: qa-dsh21 L08.11 failed the
   CAP_NET_ADMIN and independent rollback preflight. A product integration
   needs an explicitly opted-in **test transport** (such as a child-only
   loopback adapter with fixed endpoints, not a global proxy or protocol
   impersonation); first prove only the intended connection can fail and
   independently recover. If the product has no such injection seam, leave
   the physical/real case BLOCKED. Do not apply interface/firewall changes.
2. For L08.11 correlate a nonzero verified transfer and typed Link Offline /
   Reconnecting / Online with the same owner, AppID, original job and retry
   generation, exact reconnect ticket/confirmation and acknowledged resume.
   The actual local acceptance code uses HeldDownload and
   crates/client/src/session.rs tests
   late_same_job_is_spent_once_and_only_after_persist,
   replacement_job_other_account_and_old_generation_never_relabel and
   disk_ticket_is_snapshot_only_and_manual_offline_revokes_it.
   Record committed chunk counts/hashes before/after and final manifest;
   do not infer no repeated verified bytes from a progress percentage.
3. For L11.08 inspect the private record returned by
   client::workshop::workshop_record_path/read_workshop_inventory in
   crates/client/src/workshop.rs (not official Steam content). Record same
   item/AppID/volume, complete pre-update old content hash/revision and
   genuinely newer candidate. Confirm product staging/commit and exact
   final item revision/hash/receipt; failure must preserve prior intact
   published content and other private items. No real subscription/ACF,
   real game saves, unrelated library, or account write is authorized by
   this rehearsal. If no disposable older complete item and real newer
   candidate, leave BLOCKED.
4. For G01c.06 the existing product mock uses MockCloudSession +
   sync_reviewed_inner(CloudTransport::MockLocal) and the test
   mock_cloud_session_mixed_conflict_keep_cloud_preserves_local_only.
   It is a local disk transport, **not independent live Cloud reconnect**;
   demo mode alone may include real installed games. Do not launch it
   against an existing account/library: require a new disposable root and
   prove every install_dir, Steam root, local/remote save, backup and
   pending-marker destination is confined. For the real acceptance trace
   cloud-specific loss with content/CM unaffected, exact pending identity,
   no writes during failure, explicit conflict review or completed verified
   retry, and byte-for-byte restore. No importing, syncing, or altering
   any real save to exercise this plan.
5. Capture before/after fixture and private-state snapshots, independent
   management health, typed event receipts (with credentials/paths redacted)
   and the existing redline audit for the authorised QA scope before
   judging a real case. Missing identity, stale ticket, replay, unexpected
   state change, other account/service affected, or no verified restore
   means stop and report failed/blocked. The script never clears these
   gates by itself and never runs a live QA scenario.

## Optional next executable gate: native product libtest fixtures

The new s4_3_product_fixtures.py plan lists seven precise prebuilt ARM64
libtest cases (not a live Steam run). It covers the real depot verified
partial installation and held-resume handler, private Workshop legacy
publication and private record, and MockCloudSession failure/recovery
read-only check. Use an independently reviewed build containing the new
Rust tests. Do not compile or invoke Cargo from this helper.

    python -B s4_3_product_fixtures.py plan
    python -B -m unittest -v test_s4_3_product_fixtures

On a dedicated Linux ARM64 QA host, stage two independently verified
read-only, executable, canonical ELF artifacts outside target/ and pass
their exact build SHA256 (replace placeholder paths and digest strings):

    python3 -B s4_3_product_fixtures.py run --client /qa-staged/client-test --client-sha256 CLIENT_SHA256 --depot /qa-staged/depot-test --depot-sha256 DEPOT_SHA256

The run requires a trusted /usr/bin/bwrap with explicit FD mounting
and namespace info support (see the
[bubblewrap v0.11.0 implementation](https://github.com/containers/bubblewrap/blob/v0.11.0/bubblewrap.c)).
The only allowed tests are the exact listed names; there is no shell, arbitrary command, external URL, or
fallback mode. Binaries are checked for regular nonlinked read-only
ARM64 ELF, byte digest and identity before/after, and mounted with bwrap's native
`--ro-bind-fd`. The ordinary path-binding option is not a substitute
for pinning the opened executable. Use a single trusted QA staging owner; the hash is
identity evidence, not provenance of a caller-supplied binary. The
operator must establish the build provenance separately. A new sandbox
per test has isolated network and PID namespaces and no host home/profile,
network service or real game library; /tmp and /s4qa (including private
HOME, XDG config/data/cache) are tmpfs. Only allowed read-only system
runtime directories and that precise artifact are mounted, no host /run
or account credentials. The timeout and namespace process lifetime own
cleanup; no firewall, Wi-Fi or SSH change. For each exact test the runner
requires a separate bubblewrap info-FD JSON receipt with nonzero mount,
network and PID namespace inode IDs different from the runner's own.
Those IDs appear as namespace_ids in successful fixture results. Child
stdout alone cannot qualify. An unsupported or unavailable namespace,
unrecognized info receipt, missing libs/test, missing matching hash,
zero tests or failed fixture returns BLOCKED/2, never a non-isolated
fallback. The namespace IDs and exact libtest success are evidence of
an isolated fixture run, not independent host-state/rollback evidence.
Record build provenance and external QA rollback evidence separately.
Actual Linux ARM64 namespace execution has not been run by this
Windows coding lane.

Even seven successful native tests only establish product-code fixture
coverage (including the mock Cloud list check, not live Cloud
reconnect; Workshop legacy complete-body publication, not a real UGC
server transfer). The separate TCP rehearsal above proves a local fault
and recovery mechanism, not the product's real external-service path.
All three SSoT product_status values remain not_run. No automated
product operation is authorized by this route.
