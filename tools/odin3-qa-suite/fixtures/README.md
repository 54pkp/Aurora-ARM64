# Offline Decky fixtures: Armada Emulation, Armada Store, Wine Cellar

These Python 3.9+ fixtures are **synthetic only**. They are not Decky plugins, install packages, Steam shortcuts, product protocol implementations, or device evidence. No sockets, real backend calls, executable shortcuts, credentials, subscriptions, Steam VDF/userdata or saves are needed. The sample Android IDs are inert metadata. Never import these assets into a live profile.

## Run the fixture gate

From this directory:

    python -B fixture_gate.py validate-sample
    python -B fixture_gate.py rehearse-restore
    python -B -m unittest -v test_fixtures

The rehearsal creates a fresh agy-test-run-* directory beside these sources, seeds three exact JSON payloads and a SHA-256/size manifest, edits only the synthetic state, restores the baseline, verifies the bytes and hashes, and cleans up. It reports device_qa: not_run even on success. SHA-256 here is for byte comparison, not for authorizing an external manifest.

For an in-process integration, use FixtureGate as a context manager and pass that object to MockBackend. MockBackend.read supports catalog/status and selected offline views; begin and settle simulate an install, update, replacement or removal with deterministic task IDs. For example, start a store update of agy-test-store-gallery to 2.0.0, settle it failed, then start and settle a new retry successful. A terminal task cannot be applied again. The outcome is synthetic, not an install receipt. No service is started. The Wine response borrows the UpdateState label for a view fixture; it is deliberately **not** a WebSocket endpoint or the Wine Cellar wire schema.

## Restore gate and stop rules

1. The helper creates its own resolved parent-bound run, not a path supplied by a caller. Filenames are fixed. The initial bytes and marker are held in memory; on-disk metadata cannot authorize other paths. Reparse points, symlinks, hardlinks, unexpected entries, changed markers and oversized files stop restore before edits. Missing known payloads can be recreated; missing markers cannot.
2. Use a single, isolated writer. Stop mock consumers before restore; this is not a sandbox for a concurrent or untrusted process. Restore replaces changed/missing payloads atomically per file and verifies all payloads byte-for-byte; it is not a multi-file crash transaction. The context manager restores then removes only its known entries and empty owned directory, never recursively.
3. Any gate failure is BLOCKED, not clean. Do not erase unknown entries, follow links or trust an edited manifest. An interrupted process can leave a synthetic run directory; this helper intentionally cannot resume an existing directory. Inspect separately before manually removing an identified fixture directory, never by wildcard. Under no circumstance point the workflow at a Steam, Wine, Decky, or real account root.

## Store first-open, search, and cleanup rehearsal

Run `python -B store_preview.py` or `python -B -m unittest -v test_store_preview`
from this directory. This Store-only path reuses the synthetic Android search but
does not run the original page, its updater, an external search helper, or queued
work. The in-memory adapter refuses an unknown/nonempty mock task queue. A search
issues a new view; selection is scoped to that exact view and a visible row.
Cancel changes no records. The rehearsal now confirms one selected synthetic
Android catalog entry, demonstrates failure plus explicit retry, and records one
nonlaunchable shortcut only after the successful mock task. Its in-memory session
can be started and stopped only with the owned receipts; this executes no process
and never switches the desktop. Cleanup refuses unfinished tasks or an active
session, removes only the owned mock install/shortcut and verifies the complete
baseline. The rehearsal reads only the synthetic sample and writes no files.\r\nIt performs no real import, install, launch, exit, update or reload.

Device QA is separate: establish an independently isolated account, cache and
queues before opening the original Store (opening may itself have side effects).
Obtain separate approval for external search, import/install or reverse actions.
A real import needs an owned, verified APK and exact private shortcut readback.
Never use this fixture as an APK, Steam shortcut, or proof of UI/QA PASS.

## Matrix cross-reference

IDs follow [the product matrix](../../../docs/odin3-features.zh-CN.md) and [game-mode QA notes](../../../docs/odin3-game-mode.zh-CN.md). These mappings describe fixture inputs, not status changes.

| Rows | Fixture available | Not verified or not modeled |
| --- | --- | --- |
| P03a.01-.02 | Emulator catalog and installed versus available status. | Actual plugin read/authorization. |
| P03a.03-.07 | Synthetic install, replace, update, cancel and removal, retaining the installed version on failure. | Real packages, processes, download and rollback. |
| P03a.08 | Byte-restore of the fixture state. | Real emulator config reset and save preservation. |
| P03b.01-.05 | Dummy shortcut metadata and plugin-owned removal model. | Creation/launch through Aurora, reload and desktop session actions. |
| P04a.01-.03 | Fake catalog and Android search/selection candidates (no import). | Real search, picker, app state or import. |
| P04a.04-.08 | Single-item mock tasks and failure/cancel/retry without duplicate install; more than one fake entry exists. | Real installation/replacement, batch update orchestration, and the blocked P04a.08 device failure case. |
| P04b.01-.06 | Inert Store shortcut metadata; removal keeps the user-owned fixture record. | Real creation, launch/exit, reload or app switch. P04b.05/.06 remain unverified by these assets. |
| P05a.01-.06 | Offline status and available tools for synthetic management-view inputs. | UI, actual bridge/authorization, settings persistence and reconnect behavior. |
| P05b.01-.07 | Fake Wine/Proton variants, install/remove model, protected in-use tool, default ID, stale-selection sample. | Actual tool/version application, app launch, installation/removal and stale-selection UI. |

A future device run needs separate, action-specific permission for installs, replacements, writes, launch/reload/switch or service access, even on an isolated QA account. It also needs independently verified isolation, pre/post restore evidence and real result receipts. This lane did not perform or authorize any of those operations; no P03/P04/P05 PASS is implied.
