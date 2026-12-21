# Progress history

Earlier dated progress notes, moved from the README on 2026-12-21. For current status see the [README](../README.md) and the [21–22 Dec progress report](odin3-2026-12-21-progress.zh-CN.md); the full 1:1 ledger is [here](odin3-steam-1to1-acceptance.md).

简体中文：[odin3-progress-history.zh-CN.md](odin3-progress-history.zh-CN.md)

## 22 Dec 2026 · Waves 1A–6

At `2b4ea523`, all 44 Wave 1A–6 lanes were merged and four local checks had passed. [ARM64 CI 50881543266](https://github.com/54pkp/Aurora-ARM64/actions/runs/50881543266) was still running at the cutoff. This is a 22 Dec QA handoff, not a release or a new hardware run.

**On Odin 3:** Six of the final eight failures passed retest: cross-page and idle direct scanout (60/60 each), 200 Vulkan frames with a clean exit, return to Home after exit, full-screen refocus, and two logout/relogin cycles. The menu guard is attached, but the physical Menu and Guide+X presses remain unverified. Two other fixes, repeated suspend/wake and per-frame presentation feedback, still need Wave 6 device results.

**Gamepad-only blind checks:** Home, main menu, library/search filters, game detail and properties, OSK, QAM, media and settings passed in the tested states. Cross-column focus, soundtrack art/layout and selected QAM details still need a handheld retest. The Odin 3 panel falls back to SDR; the NPU control remains read-only.

[Full dated device ledger](odin3-2026-12-21-progress.zh-CN.md#wave-1-6) · [Hybrid acceptance](odin3-steam-1to1-acceptance.md)

## 21 Dec 2026 · 23:41 UTC+8 snapshot

W201 had merged at `80b26fab`; ARM64 CI [50835442514](https://github.com/54pkp/Aurora-ARM64/actions/runs/50835442514) was `in_progress`. The deployed QA candidate was still `.aurora-qa-7677afc8-2338`, from `7677afc8` (CI [50829372194](https://github.com/54pkp/Aurora-ARM64/actions/runs/50829372194): `success`). Six W201 group E patches were awaiting pre-merge review. QA counts did not change.

## 21 Dec 2026 · 22:55 UTC+8

W194B through W200 are on main at `7f15c854`; the deployed QA candidate is W198. No new handheld UI frame met the 2% threshold in W10–W13a. See the [dated report](odin3-2026-12-21-progress.zh-CN.md) for candidates, CI and the distinction between scored sort rows and the filter diagnostic.

**VVVVVV, TUNIC, and Toukiden 2 (approved Steam handoff) all ran fullscreen on Odin 3 with zero Gamescope.** All 17 Round-1 physical-screen failures are now cleared (17/17 passed). Keep your current launcher available while end-to-end checklist regression continues.

<a name="整体进度"></a>

## Overall progress

**Desktop feature port.** [19 upstream features](odin3-core-coverage.zh-CN.md) have an entry point or implementation on ARM64. These range from sign-in and library management to game launch and cloud saves. Full workflows still need testing. Upstream lists Remote Play and Game Recording as unsupported.

**Handheld game mode.** The [first physical test](odin3-game-mode.zh-CN.md#2026-12-15-实体屏复测) used [build `2a5005a`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49537374552) with the Gamescope WSI layer disabled and Simplified Chinese selected.

[Build `7bc2aea`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49561785978) passed 1,469 ARM64 tests with 3 ignored. On the 120 Hz internal screen, saved sign-in failed before the network was ready. After a manual retry, Aurora found 109 installation records on the SD card and 13 on internal storage. One SD record is a soundtrack. The Installed view showed 121 games.

**On-device tests.** Round 1 covered 86 scenarios. Of those, 58 passed, 17 failed, 8 were blocked and 3 were observations. All 17 failures passed their second-round retests. In [round 3](odin3-game-mode.zh-CN.md#第三轮内屏回归), [build `300253b`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49795854604) ran VVVVVV at 1920 × 1080 on the 120 Hz internal display. Closing the game returned focus to its details page by the second 200 ms check after closing the window. After a display ownership error on reboot, restarting Steam Game Mode restored the display.

**December 17 device checks.** [Build `c009c82`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49835015576) passed 2,115 automated tests with 3 ignored. Odin 3 resumed from sleep at Home and in VVVVVV, retaining game focus and the audio stream. The trailer played and the Tech Collections visibility change was reversed. Collection preview failed, three downloads returned HTTP 403, and five saved performance settings had no corresponding variables in the game process. Focus recovery and direct scanout remain open. [Device evidence and retest queue](odin3-game-mode.zh-CN.md)

**Current limitations.** Download errors remain unexplained. Resume during downloads, physical input after wake, cloud conflicts, in-game text entry, TUNIC Steamworks integration and direct scanout remain open. [Remaining checks by prerequisite](odin3-game-mode.zh-CN.md#尚未整项通过的-70-项) · [Issues for targeted retesting](odin3-game-mode.zh-CN.md#待测清单与执行顺序)

**December 19 source and builds.** The ARM64 branch includes [`950d4fea`](https://github.com/54pkp/Aurora-ARM64/commit/950d4fea8b57bed4ef88a40398a4655c517bf6f1), which ties performance-conflict replies to the current game session. Its [formal ARM64 verification](https://github.com/54pkp/Aurora-ARM64/actions/runs/50463539691) passed. The earlier formal build [`1d5766e5`](https://github.com/54pkp/Aurora-ARM64/actions/runs/50460697896) blocks cross-library moves when an existing Proton compatibility directory could contain saves or the directory cannot be verified. It does not recover saves from past moves.

**December 19 on Odin 3.** In a temporary test of `7e7edc56`, with keyboard prompts enabled in the Steam skin, Home opened the left menu and Esc returned focus to the same Hades card. In Customization → Themes (not Keyboard Themes), the first Esc returned to the source row and the second returned to Home. At 07:54 UTC the device returned to its pre-test `69c01a0d` build without rebooting. A separate QA-only build observed late-loading cover art and focus retention after a nonempty library filter, not first-frame confirmation handling. These checks did not deploy a new default build.

**What is still separate.** The standalone desktop window and its Settings → Interface path were checked in an isolated offscreen ARM64 session, not on the physical display. Live Wi-Fi was not tested in this batch. Steam Game Mode visual parity is paused until phase three. The acceptance counts below are the existing checklist snapshot, not new CI totals.

**December 19 closeout.** The [formal ARM64 run for `a4fc1a34`](https://github.com/54pkp/Aurora-ARM64/actions/runs/50478438626) passed the named achievement notification and snapshot isolation regression. This was a test-only change, not a device update. On Odin 3, VVVVVV's ordinary title-screen Quit returned the existing Aurora session to the foreground; the historical urgent-window failure did not trigger. The target-window capture and same-title decoy rejection passed in an isolated ARM64 session, not on the physical seat. See the [test handoff and remaining prerequisites](archive/odin3-2026-12-19-handoff.zh-CN.md).

**Aurora v3.1 · December 19, 21:39 UTC+8.** [W01](https://github.com/54pkp/Aurora-ARM64/actions/runs/50488072039) passed the Guide shortcut, Decky reconnection and parked-window tests on ARM64. [W02–03](https://github.com/54pkp/Aurora-ARM64/actions/runs/50489203561) also passed CI. The combined build includes Sway startup retry handling, forum navigation and media pagination fixes. Physical verification is pending.

**December 20 updates · 04:05 UTC+8.** [`315172ef`](https://github.com/54pkp/Aurora-ARM64/commit/315172ef21fd317361c22dd916fcc353b65ac95a) keeps failed leaderboard downloads distinct from valid empty pages, so a failed request no longer clears the last good total or hands out a usable entries handle. [`20d85eb6`](https://github.com/54pkp/Aurora-ARM64/commit/20d85eb681f0e88de9212a8d5bcbbe0412339462) fixes the narrow inline-metadata clamp and the compact property-rail hit target in the Steam skin, and removes the dedicated Steam QAM close glyph while AuroraDefault keeps its own close control. Windows local and ARM64 named regressions, the aarch64 check, i18n and 33 Python guards passed. No device deployment; real Steam, physical-screen and controller checks remain unverified.

**December 20 G10/G11 group · 04:10 UTC+8.** [`2391b390`](https://github.com/54pkp/Aurora-ARM64/commit/2391b3909fef25e3804591b8a31af0fd3f622330) stops an open left menu from swallowing Guide+X, revokes a pending keyboard handoff when capture is released, retires replacement-layer failures before resync, refuses another Aurora instance during focus restore, and gives Steamworks floating keyboards geometry verified against the game window at the real scale, including 150% avoidance. ARM64 named tests 19/19, the merge-prep aarch64 check, i18n 8/8 and 33 Python guards passed. On the handheld only the standalone test binary ran; no package was deployed, and physical Guide+X, controller and 1:1 checks remain unverified. See the [handoff](archive/odin3-2026-12-19-handoff.zh-CN.md) for the `4c845f02` and `5e44f113` backfill.

**December 20 W05 and early5 · 05:15 UTC+8.** [`8115a7ab`](https://github.com/54pkp/Aurora-ARM64/commit/8115a7ab54b69133ec96375ea63c068d4a5e14e3) completes the Steam-mode pass across Home, power dialogs, the nested left menu, settings, detail and controller, and OSK. ARM64 named tests 62/62 passed (QA v4, 05:04:01, exit 0; v1 56/62 → v3 61/62 → v4 62/62, after seven `TexturesDelta` clears, 22 missing keys in each of four locales, and a handoff test-clock fix), with aarch64 check exit 0, i18n 8/8, 33 Python guards and static 62/62. [`5c163ab5`](https://github.com/54pkp/Aurora-ARM64/commit/5c163ab571cbaed93ecb55c4ee3955ecf36ec285) adds the w01-01 IPC reconnect increment, the w01-03 scanout archive evidence and the w02-04 A05.02 test: ARM64 named tests 14/14 (QA, 05:10:11, exit 0), aarch64 check exit 0, i18n 8/8 and 33 Python guards passed (four `.map(Vec::as_slice)` errors were fixed before the check). An on-device A/B smoke of `31133c11` passed overall: seat switch, watchdog auto-return and an unchanged A state. Physical 1:1 sign-off is still withheld; G11 request-identity isolation is not done; audit findings A-02 (the first QAM "Refresh devices" row is clipped) and A-03 (an extra "per-app volume" row) remain open and are not counted as passes. See the [handoff](archive/odin3-2026-12-19-handoff.zh-CN.md).

**December 21 · 17:42 UTC+8.** [`bf373a54`](https://github.com/54pkp/Aurora-ARM64/commit/bf373a5445a4332a04d6c9d4943e2de6220be501) lands the W177 bridge P0 (PICS localization, library counts/sort, BP launch popup, playtime/presence); its [Linux ARM64 CI run](https://github.com/54pkp/Aurora-ARM64/actions/runs/50765212475) passed and the artifact was deployed to the handheld QA candidate. The offline gap-scene mock replication reached **535/537** under the frozen W170 broad non-art 2% metric, with gap16-20 and gap16-21 still open. On-device QA W1–W5 reached 244 valid gaps (31 NA, 3 invalid, 259 not captured) with **0 Aurora-UI gap items passing 2%**. The six P1 bridge packs are merged into a candidate but blocked by independent audit and not on main; the four P2 packs remain candidates. See [December 21 progress](odin3-2026-12-21-progress.zh-CN.md).
