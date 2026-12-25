# Odin 3 HDR Lab (offline only)

This helper creates a plan and checks **already saved** evidence. It does not
connect to a device, read live sysfs/debugfs, execute shell commands, start a
game, switch a display mode, touch production or give a device PASS. Lab scope
is the internal DSI-1 display. The older exp/odin3-dsi-hdr branch is research
input, not a merge/install target: review a minimal candidate against current
takeover/reset behavior before considering deployment.

From the repository root (Python 3.9+, standard library only):

    python -B tools/odin3-qa-suite/hdr_lab/hdr_lab.py plan
    python -B tools/odin3-qa-suite/hdr_lab/hdr_lab.py template > hdr-evidence.json
    python -B tools/odin3-qa-suite/hdr_lab/hdr_lab.py validate hdr-evidence.json
    python -B tools/odin3-qa-suite/hdr_lab/hdr_lab.py stage3-contract
    python -B tools/odin3-qa-suite/hdr_lab/hdr_lab.py review-stage3 report.json --scope panel
    python -B -m unittest discover -s tools/odin3-qa-suite/hdr_lab -p test_hdr_lab.py -v

The template is the v1 schema layout; for a nonexistent or unproven field keep
null (omission is also reported). Numbers are not strings. Paths/log lines are
not stored in the evidence record: retain originals under the operator's QA
policy and include lower-case SHA-256 digests of redacted evidence. Use opaque
aliases for window IDs and approval reference, not usernames or serial numbers.

## Three distinct stages

1. **Offline:** inspect the minimal candidate against the current base, review
   takeover/reset and regression checks, verify the proposed restore procedure,
   and record immutable source/candidate commits and evidence. Synthetic inputs
   go under fixture, even if they contain realistic numbers.
2. **Read-only baseline:** only in an already authorized QA session, record one
   boot/compositor identity, DSI-1 active and nominal 120 Hz, primary-plane
   direct scanout in a stable game window, saved DRI state, raw backlight
   readings, and complete kernel error-capture baseline.
3. **Controlled test:** only after separate explicit hardware approval and a
   reversible, verified stop/restore procedure. Record the same measurements
   in the active trial and in a stable restored window. Stop if any red line
   changes or safe rollback cannot be established. This helper does not provide
   device commands, does not authorize the test and does not perform rollback.

## Evidence fields and provenance

- **Identity/window:** use a run-local digest of boot ID and compositor process
  identity (including start time); don't replay these across unrelated records.
  captured_ns is the same-boot monotonic capture endpoint for the saved
  snapshot. Use distinct window IDs for baseline, trial and restored. Raw DRI
  evidence must be from the same stable interval as that phase's scanout data
  and identify DSI-1's active nonzero CRTC and primary plane. The stable display
  state digest covers DSI-1 mode, transform, active color configuration and
  other settings chosen for rollback, not changing FB IDs or timestamps.
- **Scanout:** report both the nominal mode in Hz and the same-window
  primary-aligned result from a reviewed physical capture. HDR trial binding
  must come from that same report (plane-lut-consistent), not from the isolated
  buffers, connector capabilities, or earlier SDR scanout. Menu frames can
  legitimately compose, so the hard 120 Hz/direct checks use stable game
  windows; review menus and recovery separately. See the
  [existing same-flip evidence contract](../../../docs/odin3-hdr.zh-CN.md).
- **Journal:** counts are three cumulative nonnegative error counts, from the
  same defined boot/log basis and classification rules. If a line matches more
  than one category, count it in all matching categories; never treat a missing
  category as zero. Include the stable counting-basis digest and the digest of
  each saved canonical redacted capture. For trial/restored, recompute the
  exact previous capture's digest over its verified prefix in the next
  current-boot capture. Set complete only when capture was authorized,
  untruncated and uninterrupted, with cursor/order and classifier checked.
  A missing/rotated/restarted source cannot prove zero. Use the display-error
  notes in [redline_audit.py](../redline_audit.py) as classifier reference, but
  do not run its live collector through this helper. Existing aggregate display
  errors alone do not attest three category counts.
- **Brightness:** target_nits = 650 is the intended DSI-1 profile, not a
  reading. Use a calibrated panel-side photometer, document pattern/window,
  stability and uncertainty in the referenced record, and use the same trial
  window as the corroborating DRI/scanout evidence. The conservative numeric
  gate is measured peak minus stated positive uncertainty >= 650 cd/m².
  Backlight requested/actual/max are **raw** integers from the same output,
  not nits; they cannot substitute for optical measurement. Keep requested
  brightness fixed and compare raw maximum throughout, actual with baseline
  after restoration. Do not increase brightness to force a nominal pass.
- **Rollback:** the separately approved operator performs only the documented
  scoped, reversible return to baseline and records its evidence. A reboot,
  compositor replacement, modeset outside the controlled scene, new display
  errors, lost scanout, blank frame or a mismatch after restore means stop.
  Preserve the record, do not retry automatically or reuse an earlier zero.
  Verify actual backlight and stable display state restored before proceeding.

Exit 0 from validate means MANUAL_REVIEW_REQUIRED, **not** acceptance. Exit 1
means STOP (reported hard-gate violation). Exit 2 means BLOCKED, FIXTURE_ONLY,
or INVALID. Deltas are null when their evidence continuity is not established.
The helper validates declared relationships; it cannot attest provenance,
sample completeness, calibration, or actual hardware effects.

## Stage 3 runner contract alignment (`stage3-hdr-lab-v1`)

`hdr_lab.py` provides pure offline helpers (`stage3_contract`,
`map_stage3_core_counts`, `from_stage3_report`, `parse_stage3`,
`read_saved_stage3`, and `review_stage3`) plus the `stage3-contract` and
`review-stage3` CLI subcommands to audit an already-saved Stage 3 Lab runner
report (`stage3-hdr-lab-v1`) without executing device commands or fabricating
missing hardware/optical evidence:

- **Aligned step & schema contract**: `S0` (`s0_baseline`), `Step 1`
  (`step1_static_and_120hz_baseline`), `Step 2` (`step2_optin_650nit_stress`,
  omitted cleanly in `--step1-only` runs), and `Step 3`
  (`step3_rollback_and_redlines`); clauses `S03.05`, `W06.05`, `W17.10`,
  `W21.05`; `DSI-1` internal-only `1080x1920 @ 120000 mHz` (`120 Hz`);
  `650 nits` 82,720-byte PQ LUT (`257` 1D + `17^3` 3D, `/etc/aurora/odin3/dsi650-pq.lut`);
  core kernel error buckets (`dpu <- dpu_plane_atomic_update`,
  `lut <- lut_skip + lut_timeout`, `enc35 <- enc35`) and extended kernel error
  keys (`flip_done_timeout`, `dpu_underrun`, `dsi_error`,
  `dpu_colorop_or_crtc_err`) with fail-closed rolling-wave review below.
- **Preflight & HDR safety guards**: enforces that HDR is **never** enabled
  prematurely in Step 1 (`sway_outputs_baseline.dsi1.hdr` must not be `true`),
  all four default-off fail-closed gates (`unset_both`, `only_gate`,
  `only_nits`, `wrong_nits`) pass before opt-in (`WLR_ODIN_DSI_HDR=1`,
  `ARMADA_HDR_NITS=650`, `ENABLE_HDR_WSI=1`), Step 3 restores SDR
  (`hdr_restored_sdr=true`), redlines (`boot_same`, `sway_wlroots_restored_exact`,
  `vela_power_ro_zero_writes`, `hostjs_same`, `loader_same`, `prod_same`,
  `manifests_same`, `app_ron_restored_exact`) remain intact, and `clause_verdicts`
  never claim `PASS` without active HDR, valid LUT, and zero DPU/watchdog errors.
- **Preserved strict boundaries**: a clean full or `--step1-only` Stage 3
  report maps to `BLOCKED` (exit 2) until independent raw backlight readings,
  cryptographic journal prefix digests, same-window plane-LUT commit binding,
  and calibrated photometer measurements (`peak - uncertainty >= 650 cd/m²`)
  are supplied. Any premature HDR, default-off gate failure, un-restored SDR,
  kernel/watchdog abort, runner error, redline drift, false-pass verdict,
  60 Hz/vblank drop, lost direct scanout, or compositor swap (`--sway-lab-dir`
  changing `libwlroots-0.20.so` SHA-256) maps directly to `STOP` (exit 1).

### RE-8 G.2 rolling baseline evidence (offline only, HDR remains frozen)

`stage3-contract` now reports `rollback_baseline_wave: null`, not a default
recoverable binary. The Charter's wave110 minimum is an eligibility floor,
not a pin, discovery result, or authority to run a QA session. No earlier
wave is eligible for parking or rollback.

To review a future **saved** report, the approved QA producer must supply
a top-level `rolling_wave` object with schema `odin3-rolling-wave-v1`:

| Field | Required evidence |
|---|---|
| `verified_waves` | Nonempty pre-run list of reviewed anchors, each object containing `wave`, `binary_sha256`, `evidence_sha256` (reference to reviewed boot/redline evidence), `boot_ok: true`, `redlines_ok: true`. Distinct canonical wave names, binary digests and evidence digests. |
| `verified_waves_sha256` | SHA-256 of that exact list using `qa_run_wrapper.digest()` (sorted object keys, compact ASCII JSON, array order retained); never an invented hash. |
| `previous_verified_wave` | Actual highest verified numeric/suffix wave from the manifest; explicit lower anchors, unverified directory entries and names alone cannot select a baseline. |
| `candidate_wave`, `candidate_sha256`, `candidate_evidence_sha256` | Strictly newer wave and fresh actual binary/reviewed candidate-evidence digests, not renamed prior bytes or reused receipts. |
| `candidate_checks` | All seven **explicit JSON booleans**, not truthy strings/numbers: `candidate_boot_ok`, `cases_ok`, `redlines_ok`, `app_ron_restored_ok`, `dsi_120hz_ok`, `fs_guard_ok`, `sway_stacking_ok`. |
| `wave_decision` | Exact saved dict returned by the reviewed `qa_run_wrapper.decide_post_qa_wave_action` policy, including action, parked/latest/previous wave, rollback flag and reasons. |

Bind the manifest to actual saved observations: `s0_baseline.aurora_exe` and
`s0_baseline.aurora_sha256` match the selected prior QA anchor;
`step3_rollback_and_redlines.restored_exe` and `restored_sha256` match the
policy-selected parked wave and binary hash. Only the existing
`/var/home/armada/Applications/.aurora-qa-fast/` (or `/home/armada/` alias)
regular wave filenames qualify in the observation contract. This is a
recorded identity comparison, not a filesystem probe. Step 3 must also
explicitly attest Tab/Home, runner and app.ron byte restoration, 120 Hz
direct scanout, all existing redline booleans, and unchanged VDF/userdata/
boot/saves manifests. No production binary is a QA anchor.

- **All seven checks true**: keep candidate N parked; latest verified advances
  to N only if that observed SHA and clean final redlines match. This is
  rolling SDR QA bookkeeping, not an HDR/device PASS.
- **Boot or safety-redline failure**: the wrapper chooses the previous highest
  verified anchor, not an arithmetic or historical fallback. Verify its exact
  hash and clean recovered state. The failed trial remains STOP even if
  recovery evidence is consistent.
- **Only a QA case failed**: wrapper keeps candidate parked but unverified;
  latest verified remains the prior anchor, the report remains BLOCKED, and
  neither promotion nor rollback is authorized. A stale wrapper that tries
  to roll back on case failure alone is refused; an updated policy is required.
- **Missing/malformed/contradictory evidence**: missing evidence stays
  BLOCKED with unknown restoration, explicit downgrade, false proof or wrong
  parked binary is STOP. Legacy `restored_wave42g` alone never establishes
  restoration (an explicit obsolete restore is STOP). Older saved reports
  lack this contract and cannot be promoted.

The reviewer imports the repo-local wrapper's pure name normalization,
verified-manifest selection and decision functions. It never invokes its CLI,
enumerates a staged directory, resolves a live process, writes a manifest,
rolls back or activates HDR. Digests establish consistency of supplied
records only, not authenticity or independent hardware evidence; existing
same-window, photometer, default-off and watchdog constraints remain. This
change is an offline contract; the frozen Stage 3 producer has not been
modified or run, and must separately provide genuine evidence before use.
