# Odin 3 release packaging audit and QA-to-formal cutover

**Scope:** source audit of `2b4ea523`. No CI run, device session, download, deployment, or release approval is implied. The commands below are an operator runbook, not installation hooks. A directory that boots from QA is useful rollback evidence; it is **not** proof of artifact provenance, a passing CI run, or a production-ready release.

## 1. Follow the bytes from CI to the launcher

| Component | Producer / evidence at this revision | What must arrive on the handheld |
|---|---|---|
| Release | [.github/workflows/linux-arm64.yml](../../.github/workflows/linux-arm64.yml), “Verify native binaries and package” and final artifact upload | Actions artifact **Aurora-Linux-aarch64** contains `Aurora-Linux-aarch64.tar.gz` and `Aurora-Linux-aarch64.tar.gz.sha256`. The outer Actions download container, the inner tar, and an individual executable have different hashes. Pin the **inner tar** separately. |
| Native payload | ARM64 Linux job builds Rust release binaries and checks ELF machine plus `ldd` for the four main components | Root `aurora`, `libVkLayer_aurora_overlay.so`, `libaurora_htmlsurface.so` and `libexec/aurora-html-helper` are AArch64. No unresolved libraries, `steamclient.so`, or `steamwebhelper` may appear in those native dependency checks. Check GNU/Linux ABI and the target image's installed libraries, not merely the filename or architecture. |
| Guest compatibility | `odin3-steamclient-guest` (32/64-bit Windows guests) and `odin3-steamclient-linux-x64` artifacts or verified cached inputs feed the ARM64 packaging job | Root `steamclient32.dll` and `steamclient64.dll` are the project's stand-alone guests, not Valve's installed DLLs. `libexec/steamclient/{aarch64,x86_64}/steamclient.so` are distinct ELF shared objects for distinct machines. CI checks guest hashes and architecture/exports; these are not dependencies of the main ELF. Do not “fix” missing dependencies by copying system Steam files into the bundle. |
| Shell / display | [launch-aurora](../../packaging/odin3/launch-aurora), [start-aurora-wayland](../../packaging/odin3/start-aurora-wayland), [start-aurora-sway](../../packaging/odin3/start-aurora-sway) | Root contains those three executable wrappers. `libexec/odin3-planes` is the AArch64 libdrm helper; `libexec/odin3-shell-graphics` and `libexec/odin3-fex-wayland.json` are bundled support files. Maintain permissions and relative paths. |
| HTML | [aurora-html-helper](../../packaging/odin3/aurora-html-helper) and the launcher's fallback checks | Shell wrapper `aurora-html-helper` is at the **root**; the binary it executes lives in **libexec**. System WebKitGTK 4.1 is distinct from an optional private `webkit/usr` tree, which requires its matching layout and `bwrap`. CI's normal archive does not promise the private runtime. Missing webview should not block the local library. |
| Decky / data | [stage-host](../../packaging/odin3/decky/stage-host) plus package keyboard checks | `libexec/decky/{start-host,bridge.py,host.js,NOTICE}` is staged runtime content. `Odin3-Decky-Host-Check` is a **separate testing artifact**, not required files to merge by hand. Root also contains `LICENSE`, generated `README.md` and `README.zh-CN.md`, `icon.png` and `PINYIN-NOTICE.txt`. No user data belongs in the tar. |

The CI job first validates the four native files (`readelf -h`, `ldd`); then stages the bundle, validates the guest pair/objects, tars **one** `Aurora-Linux-aarch64/` root and runs [odin3-bundle.py](../../tools/odin3-bundle.py). Its manifest check rejects stray Steam client/webhelper files and unexpected DLLs. After writing a SHA-256 sidecar, CI checks the **archive** again with [the offline checker](../../tools/odin3-bundle-check/check.py). Host libraries (e.g. Wayland, EGL/GL, xkbcommon, D-Bus, libdrm; WebKit for the helper) belong to the target OS or an explicitly audited private runtime. Use `readelf -d` for static inspection. Run `ldd` only on trusted binaries in an appropriate disposable image; unpacking a tar or checking its hash is not a dependency test.

### Who actually starts Aurora?

* An existing desktop shortcut or an operator can select `…/Applications/Aurora/launch-aurora`. The wrapper resolves its physical directory, restores the user's normal config context, and executes that release's `aurora --steam-deck --odin-default-zh-cn …`. It installs no service. The DRM role starts a controller guard tied to the wrapper process; a synthetic probe is a **different** mode.
* The package's KWin route is `start-aurora-wayland --drm → kwin_wayland → ./launch-aurora → aurora`. It refuses to nest in a live display, seeds KWin's **Aurora-private** config, and restores the caller's config context. `--virtual` requires an isolated probe environment. The Sway route uses `start-aurora-sway → aurora --odin-sway`; when the physical supervisor signals its documented repeated-failure result (75), the wrapper can offer the configured desktop fallback without modifying boot defaults. A desktop fallback is not a successful Aurora launch.
* Host display manager, systemd user units, gamescope session selection and any local launch override are **outside this archive**. The [reference acceptance notes](../odin3-steam-1to1-acceptance.md) identify `gamescope-session-plus@steam` as the official Steam session. Do not assume it resolves to Aurora, install an override, or replace its entry point. On the target the operator may **read** the selected desktop entry / current session and `systemctl --user cat <actual-unit>` plus `systemctl --user show -p ExecStart -p FragmentPath -p DropInPaths <actual-unit>`. Resolve the executable for the intended Aurora PID using `readlink -f /proc/<pid>/exe`. Record which selector the existing consumer actually uses. If it still points directly to QA, an atomic formal selector change alone will not reroute it: test by explicit formal launch first. A persistent session change requires separate authorization.

## 2. Promotion protocol (operator only)

**Objective:** promote a *verified* release from QA use at `/var/home/armada/.aurora-qa-fast/Aurora-Linux-aarch64/` to the public path `/var/home/armada/Applications/Aurora/`. Leave the QA copy, Steam installation, normal desktop entry and user state untouched. This design uses the public path as a symlink; stable consumers can keep using `…/Aurora/launch-aurora`.

1. **Acquire identity and stop conditions.** Record release owner's approved run ID, workflow, git commit, exact artifact name and independently obtained inner-tar SHA-256; the sidecar downloaded next to the tar is not independent provenance. Record host architecture, expected OS/runtime, account, active release (path and known-good artifact hash), session route, free space/inodes, filesystem/device ID and the presence of a working recovery terminal. Retain the prior good tar and extracted runtime for rollback. If QA contains ad hoc mutable files or an unverified rebuilt binary, do not promote that directory or use it as the only rollback copy: restage the approved tar and retest. Do not invent a reference hash.
2. **Verify without execution.** As ordinary `armada`, create a user-owned, private, absolute `…/odin3-bundle-check-<id>` directory, containing only the correctly named tar and sidecar. Do not use symlinked/untrusted inputs. Use a trusted copy of the checker:

   ```sh
   python3 -I -B /path/to/trusted/tools/odin3-bundle-check/check.py \
     --sandbox "$box" --file Aurora-Linux-aarch64.tar.gz \
     --sha256 "$INDEPENDENT_INNER_TAR_SHA256" --allow-ci-guests
   ```

   Save its exit status and JSON (`checksum: sidecar+pin`, profile, byte/entry counts, `executed: false`). `provenance: unverified` is deliberate: independently authenticate the originating release and compare the recorded pin. A checksum authenticates neither publisher nor contents by itself. The checker rejects unsafe layouts; do not bypass it for a private/different bundle. Confirm free space on the **destination** too: stage, expanded A/B, rollback archive and margin. Stop if any check disagrees.
3. **Stage on the same local filesystem.** Keep `/var/home/armada/Applications/Aurora-releases/<tar-sha>/` per immutable release; `/var/home/armada/Applications/Aurora` is only the selector. Use a new user-owned private staging directory on that filesystem (`umask 077`), not a folder shared with a downloader. Recheck the exact tar hash immediately before extracting it **unprivileged** there (`tar --no-same-owner --no-same-permissions -xzf … -C "$stage"`); the archive guard must already have rejected unsafe entries. Check `launch-aurora`/ELF modes and inventory *inside* the single expected root. Publish that complete tree only to a **new** version directory, never merge into an existing hash-named directory; serialize promotion with a single operator/exclusive maintenance lock. Preserve the previous version. Never replace an ELF, overlay, helper or DLL in a running tree (`ETXTBSY`, mixed binaries, lazy-loaded-library mismatch).
4. **Preflight the existing selector and rollback.** For an existing symlink, `readlink -e` must resolve to a trusted, versioned, user-owned release under `Aurora-releases/` (or the explicitly verified QA path if this is a migration). A dangling symlink, wrong owner, an unexpected path or a pre-existing **real directory** at `Applications/Aurora` is a stop condition: do not replace it with `mv -T`. Migrate a legacy install in a separate downtime window with its own recovery plan. With no selector on a new install, first establish and smoke-test a selector to the verified **previous** version; absent a working previous version, do not promise ten-second rollback. If QA is the previous version, either retain that exact verified, immutable QA tree or stage its known-good tar into its own release directory. Do not rename a live QA tree. Acquire the same exclusive local lock for preparing and switching; nobody else may mutate selector or staging.
5. **Prepare both moves before switching.** The following illustrates a GNU/Linux local filesystem **after** those preconditions. `next` and `prev` are verified absolute physical paths; `prev` must be the current resolved selector. Do not substitute untrusted strings. Keep the private transaction directory for rollback. Both links use absolute targets so moving the link cannot change its meaning.

   ```sh
   apps=/var/home/armada/Applications
   formal=$apps/Aurora
   test -L "$formal"                     || exit 1
   test "$(readlink -e -- "$formal")" = "$prev" || exit 1
   test -d "$next" && test -x "$next/launch-aurora" || exit 1
   test -d "$prev" && test -x "$prev/launch-aurora" || exit 1
   txn=$(mktemp -d -- "$apps/.aurora-switch.XXXXXXXX") || exit 1
   ln -s -- "$prev" "$txn/rollback" || exit 1
   ln -s -- "$next" "$txn/forward"  || exit 1
   test "$(stat -c %d -- "$txn")" = "$(stat -c %d -- "$apps")" || exit 1
   # Hold the maintenance lock; graceful exit of this Aurora only, no Steam/DM stop.
   mv -Tf -- "$txn/forward" "$formal" || exit 1
   test "$(readlink -e -- "$formal")" = "$next" || exit 1
   ```

   Select a safe time for a graceful exit/explicit launch; a process already running remains mapped to the old tree. Do not interpret a selector switch as a process restart. Do not run `rsync --delete`, in-place copy to `aurora`, recursive permission/ownership changes, systemd enables, display-manager restarts or `sudo`. No Steam `config.vdf`, `shortcuts.vdf`, `localconfig.vdf`, `userdata`, saves/compatdata, Aurora settings or OS session defaults are migration inputs. If the candidate requires a destructive user-data migration, stop: binary rollback cannot undo a database/schema upgrade.
6. **Accept or roll back.** First use isolated demo/read-only state and verify the resolved executable/hash and the expected libraries, startup, UI, display/input, local library and optional HTML/Decky degradation. On physical DRM, the operator must choose a free intended session; do not take over a live graphical session. Confirm normal desktop/Steam launch still works and QA/previous release are unchanged. Where continuity of user settings matters, prefer existing approved non-invasive baselines or disposable fixtures; do not upload private VDFs/saves. Record runtime, release hashes and pass/fail in the change record. A static review or Windows cross-compile does not qualify.
7. **Ten-second rollback target:** with the same lock, known-good previous target, ready terminal, prepared rollback link and healthy same local filesystem, the critical path is one local rename and one read:

   ```sh
   test -L "$formal" && test "$(readlink -e -- "$formal")" = "$next" || exit 1
   test "$(readlink -e -- "$txn/rollback")" = "$prev" || exit 1
   mv -Tf -- "$txn/rollback" "$formal" || exit 1
   test "$(readlink -e -- "$formal")" = "$prev" || exit 1
   ```

   Rehearse and measure rollback on the intended filesystem before cutover. **<10 s is an objective for selector restoration only**, not a guarantee to recover a corrupt filesystem, terminate a hung app, reinitialize a compositor, or return a playable UI. Then exit only the identified candidate, relaunch prior version explicitly, verify `/proc/<pid>/exe` and smoke it; retain the failed candidate for offline diagnosis. If selection/health fails, stay with the QA/previous launcher or ordinary desktop. No automatic reboot/service change or cleanup of old releases during recovery.

## 3. Windows gate usage and evidence

Use [tools/odin3-prepush-check.ps1](../../tools/odin3-prepush-check.ps1) at the worktree being promoted. `-DryRun` is safe with an absent bootstrap; it prints commands without executing even Git, Python or Cargo. For real offline checking pass a known-good local `-BaseRef` (normally integration branch), preseeded cross toolchain/cache and, optionally, `-EnvBootstrapScript` pointing to the W194 layout marker or a trusted literal `.psd1` environment map. No supplied PS1 is executed. `-CargoTargetDir` and `-ZigCC` override the preset. `-SkipWorkspaceCheck` only skips the final five-package cross-check.

Review each timed result, not just exit zero: Windows can compile the same synthetic resume fixture and its Linux-only test code; that is not running loopback D-Bus. Run the original Python test on a trusted native Linux runner, or supply `-RequireResumeRuntime -ResumeWslDistro <name>` for an explicitly selected WSL distro with offline dependencies. The static NPU scan detects direct write patterns in production sources, not arbitrary dynamically constructed paths; inspect hardware-facing changes and reject actual writes. Capture source revision, actual commands, outputs and any `SKIP`/`DEFERRED` status. This audit includes **no** Cargo, CI, hardware or deployment outcome.
