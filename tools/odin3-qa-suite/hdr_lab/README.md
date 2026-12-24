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

`hdr_lab.py` provides pure offline helpers (`map_stage3_core_counts` and
`from_stage3_report`) to map an already-saved Stage 3 Lab runner report
(`stage3-hdr-lab-v1`) into a draft `odin3-hdr-lab-evidence-v1` record without
executing device commands or fabricating missing hardware/optical evidence:

- **Aligned hard gates**: `DSI-1`, nominal `120 Hz` (`120000 mHz`), target
  `650 nits`, three phases (`baseline` / `trial` / `restored`), same-boot check,
  single primary-plane direct scanout, and core kernel error buckets
  (`dpu <- dpu_plane_atomic_update`, `lut <- lut_skip + lut_timeout`,
  `enc35 <- enc35`) with fail-closed rollback.
- **Preserved strict boundaries**: a clean software/DRM Stage 3 report maps to
  `BLOCKED` (exit 2) until independent raw backlight readings, cryptographic
  journal prefix digests, same-window plane-LUT commit binding, and calibrated
  photometer measurements (`peak - uncertainty >= 650 cd/m²`) are supplied. Any
  kernel/watchdog abort, 60 Hz drop, lost direct scanout, or compositor swap
  (`--sway-lab-dir` changing `libwlroots-0.20.so` SHA-256) maps directly to
  `STOP` (exit 1).
