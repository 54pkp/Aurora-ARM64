# W40B-02: one-child DISPLAY verification (QA only)

**Disposition: FAIL.** This harness does not fix Wine CSD or prove Xwayland can
launch a game. Prior QA saw a Sway display absent from the Aurora QA service
MainPID. That is not evidence against the production supervisor: its
`odin_sway.rs` startup handoff already verifies IPC and Wayland peer PIDs and
propagates the compositor's optional DISPLAY separately. See the Wave 42A/42D
entries in [the Odin 3 runbook](../../../docs/odin3-game-mode.zh-CN.md).

## Offline, then separately authorized read-only QA

These tests are cross-platform, use the Python 3.9+ standard library, and do
not touch Linux /proc, systemd, sockets, or a device:

    cd tools/odin3-qa-suite/w40b02_display
    python -B -m unittest -v

Only on a separately authorized, isolated Linux QA system, in the existing
unprivileged QA user context, identify the *QA* Aurora service and its current
MainPID, and the known Sway compositor PID. Do not infer a compositor from
the first running Sway, a display number from chronological order, or replace
the existing session. Operator selects the two processes; for a known user
unit, `systemctl --user show --property=MainPID --value "$QA_UNIT"` is read-only.

    python3 -B verify_display.py --sway-pid "$QA_SWAY_PID" --qa-pid "$QA_MAIN_PID"

The helper requires the service's complete existing XDG_RUNTIME_DIR, SWAYSOCK
and WAYLAND_DISPLAY. It checks same user, process start identities and
namespaces, canonical private runtime paths, and Linux SO_PEERCRED on both
the IPC and Wayland sockets. It sends no protocol requests. For the local
X11 display it verifies the pathname and optional abstract listener in
/proc/self/net/unix against FDs of that compositor (or an explicitly selected,
verified direct Xwayland child, `--xwayland-pid PID`). It does **not** connect
to X11 or trigger lazy Xwayland. No listener or insufficient proc permissions
is BLOCKED, not a reason to use sudo or try an unverified value.

Linux /proc/PID/environ may show only the initial environment. If Sway does
not expose DISPLAY there, pass `--source-pid PID` for an already-running QA
process whose initial environment contains it and whose three context keys
match the QA MainPID exactly. X socket ownership is still required. Unset or
conflicting context values, foreign peers, ambiguous/missing listeners, and
observed PID/socket changes all refuse handoff. The helper reads only the
selected PIDs, filters display keys, and never emits a raw environment, auth
file, or credential. DISPLAY verification is not X11 authorization: if the
child would need credentials not already scoped to this QA session, stop.

## Prepare one child, not a service update

Reuse the same switches and request one address immediately before a
separately approved **diagnostic** child from the existing QA launcher context:

    qa_display=$(python3 -B verify_display.py --sway-pid "$QA_SWAY_PID" \
      --qa-pid "$QA_MAIN_PID" --emit-display) || exit 2
    env DISPLAY="$qa_display" "$APPROVED_QA_DIAGNOSTIC"
    unset qa_display

Add source/child PID options above only when the evidence requires them.
`APPROVED_QA_DIAGNOSTIC` stands for an explicitly approved local inspection
program, not a game or installer. The helper starts no child itself and
cannot alter an already-running MainPID. It prepares exactly DISPLAY, not
a copied environment; run only from a launcher that already has the same
verified QA context. Never `eval` the output. The peer check is point-in-time:
if the session changes, stop and verify again. Do not use `systemctl
set-environment`, a unit drop-in, an exported/global DISPLAY, or a production
launch override.

## Stop, rollback, and future A/B record

Stop if either PID/start identity, socket cohort, session/account, selected
output, scanout mode, or QA workspace baseline changes. On exit there is no
process-wide or persistent DISPLAY to roll back: end only the approved QA
child if needed and discard the local variable. Leave Sway, services, boot,
production paths, Steam VDF/saves, and user preferences untouched. Later
device A/B or preference changes need separate scope and an approved
before/after restoration plan; this helper does neither.

Copy [acceptance-template.json](acceptance-template.json) to a private QA
evidence directory for an authorized future run. Keep the same Sway instance,
build, test title, viewport, and refresh mode. A is the proven native
Wayland baseline (actual shell `xdg_shell`); B is the proven Xwayland
case (actual shell `xwayland`). Record actual backend, not only the
saved preference: process-side env flags (presence only), same-session
window shell, screenshot review for the top titlebar strip, direct scanout
and 120 Hz before/during/after, placeholder/multi-window behavior, and
post-run cleanup. Keep captures private; do not include credentials, full
environment dumps, or personal screen contents. A verified DISPLAY or a
missing titlebar without verified backend/evidence is not PASS.
