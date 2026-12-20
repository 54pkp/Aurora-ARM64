<p align="center">
  <img src="docs/media/aurora-banner.png" alt="Aurora for Odin 3" width="100%">
</p>

<p align="center">
  <a href="README.zh-CN.md" title="Read this page in Simplified Chinese"><img src="docs/media/readme-zh-CN.svg" width="136" height="34" alt="简体中文"></a>
</p>

# Aurora · Odin 3 / Linux ARM64

A standalone game mode for **AYN Odin 3 running Armada Linux**. The goal is to use Aurora from sign-in through game launch, the in-game menu and resume. The interface uses Rust and egui. Games use native Wayland where possible, with Xwayland, FEX, Wine or Proton when needed.

**Development preview · 20 Dec 2026, 12:29 UTC** · [Progress](#overall-progress) · [Module status](#module-status) · [Try the build](#linux-arm64-fork) · [ARM64 builds](https://github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml) · [Upstream project](#upstream-overview)

**VVVVVV, TUNIC, and Toukiden 2 (approved Steam handoff) all ran fullscreen on Odin 3 with zero Gamescope.** All 17 Round-1 physical-screen failures are now cleared (17/17 passed). Keep your current launcher available while end-to-end checklist regression continues.

<a name="整体进度"></a>

## Overall progress

**Desktop feature port.** [19 upstream features](docs/odin3-core-coverage.zh-CN.md) have an entry point or implementation on ARM64. These range from sign-in and library management to game launch and cloud saves. Full workflows still need testing. Upstream lists Remote Play and Game Recording as unsupported.

**Handheld game mode.** The [first physical test](docs/odin3-game-mode.zh-CN.md#2026-12-15-实体屏复测) used [build `2a5005a`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49537374552) with the Gamescope WSI layer disabled and Simplified Chinese selected.

[Build `7bc2aea`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49561785978) passed 1,469 ARM64 tests with 3 ignored. On the 120 Hz internal screen, saved sign-in failed before the network was ready. After a manual retry, Aurora found 109 installation records on the SD card and 13 on internal storage. One SD record is a soundtrack. The Installed view showed 121 games.

**On-device tests.** Round 1 covered 86 scenarios. Of those, 58 passed, 17 failed, 8 were blocked and 3 were observations. All 17 failures passed their second-round retests. In [round 3](docs/odin3-game-mode.zh-CN.md#第三轮内屏回归), [build `300253b`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49795854604) ran VVVVVV at 1920 × 1080 on the 120 Hz internal display. Closing the game returned focus to its details page by the second 200 ms check after closing the window. After a display ownership error on reboot, restarting Steam Game Mode restored the display.

**December 17 device checks.** [Build `c009c82`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49835015576) passed 2,115 automated tests with 3 ignored. Odin 3 resumed from sleep at Home and in VVVVVV, retaining game focus and the audio stream. The trailer played and the Tech Collections visibility change was reversed. Collection preview failed, three downloads returned HTTP 403, and five saved performance settings had no corresponding variables in the game process. Focus recovery and direct scanout remain open. [Device evidence and retest queue](docs/odin3-game-mode.zh-CN.md)

**Current limitations.** Download errors remain unexplained. Resume during downloads, physical input after wake, cloud conflicts, in-game text entry, TUNIC Steamworks integration and direct scanout remain open. [Remaining checks by prerequisite](docs/odin3-game-mode.zh-CN.md#尚未整项通过的-70-项) · [Issues for targeted retesting](docs/odin3-game-mode.zh-CN.md#待测清单与执行顺序)

**December 19 source and builds.** The ARM64 branch includes [`950d4fea`](https://github.com/54pkp/Aurora-ARM64/commit/950d4fea8b57bed4ef88a40398a4655c517bf6f1), which ties performance-conflict replies to the current game session. Its [formal ARM64 verification](https://github.com/54pkp/Aurora-ARM64/actions/runs/50463539691) passed. The earlier formal build [`1d5766e5`](https://github.com/54pkp/Aurora-ARM64/actions/runs/50460697896) blocks cross-library moves when an existing Proton compatibility directory could contain saves or the directory cannot be verified. It does not recover saves from past moves.

**December 19 on Odin 3.** In a temporary test of `7e7edc56`, with keyboard prompts enabled in the Steam skin, Home opened the left menu and Esc returned focus to the same Hades card. In Customization → Themes (not Keyboard Themes), the first Esc returned to the source row and the second returned to Home. At 07:54 UTC the device returned to its pre-test `69c01a0d` build without rebooting. A separate QA-only build observed late-loading cover art and focus retention after a nonempty library filter, not first-frame confirmation handling. These checks did not deploy a new default build.

**What is still separate.** The standalone desktop window and its Settings → Interface path were checked in an isolated offscreen ARM64 session, not on the physical display. Live Wi-Fi was not tested in this batch. Steam Game Mode visual parity is paused until phase three. The acceptance counts below are the existing checklist snapshot, not new CI totals.

**December 19 closeout.** The [formal ARM64 run for `a4fc1a34`](https://github.com/54pkp/Aurora-ARM64/actions/runs/50478438626) passed the named achievement notification and snapshot isolation regression. This was a test-only change, not a device update. On Odin 3, VVVVVV's ordinary title-screen Quit returned the existing Aurora session to the foreground; the historical urgent-window failure did not trigger. The target-window capture and same-title decoy rejection passed in an isolated ARM64 session, not on the physical seat. See the [test handoff and remaining prerequisites](docs/odin3-2026-12-19-handoff.zh-CN.md).

**Aurora v3.1 · December 19, 21:39 UTC+8.** [W01](https://github.com/54pkp/Aurora-ARM64/actions/runs/50488072039) passed the Guide shortcut, Decky reconnection and parked-window tests on ARM64. [W02–03](https://github.com/54pkp/Aurora-ARM64/actions/runs/50489203561) also passed CI. The combined build includes Sway startup retry handling, forum navigation and media pagination fixes. Physical verification is pending.

**December 20 updates · 04:05 UTC+8.** [`315172ef`](https://github.com/54pkp/Aurora-ARM64/commit/315172ef21fd317361c22dd916fcc353b65ac95a) keeps failed leaderboard downloads distinct from valid empty pages, so a failed request no longer clears the last good total or hands out a usable entries handle. [`20d85eb6`](https://github.com/54pkp/Aurora-ARM64/commit/20d85eb681f0e88de9212a8d5bcbbe0412339462) fixes the narrow inline-metadata clamp and the compact property-rail hit target in the Steam skin, and removes the dedicated Steam QAM close glyph while AuroraDefault keeps its own close control. Windows local and ARM64 named regressions, the aarch64 check, i18n and 33 Python guards passed. No device deployment; real Steam, physical-screen and controller checks remain unverified.

**December 20 G10/G11 group · 04:10 UTC+8.** [`2391b390`](https://github.com/54pkp/Aurora-ARM64/commit/2391b3909fef25e3804591b8a31af0fd3f622330) stops an open left menu from swallowing Guide+X, revokes a pending keyboard handoff when capture is released, retires replacement-layer failures before resync, refuses another Aurora instance during focus restore, and gives Steamworks floating keyboards geometry verified against the game window at the real scale, including 150% avoidance. ARM64 named tests 19/19, the merge-prep aarch64 check, i18n 8/8 and 33 Python guards passed. On the handheld only the standalone test binary ran; no package was deployed, and physical Guide+X, controller and 1:1 checks remain unverified. See the [handoff](docs/odin3-2026-12-19-handoff.zh-CN.md) for the `4c845f02` and `5e44f113` backfill.

**December 20 W05 and early5 · 05:15 UTC+8.** [`8115a7ab`](https://github.com/54pkp/Aurora-ARM64/commit/8115a7ab54b69133ec96375ea63c068d4a5e14e3) completes the Steam-mode pass across Home, power dialogs, the nested left menu, settings, detail and controller, and OSK. ARM64 named tests 62/62 passed (QA v4, 05:04:01, exit 0; v1 56/62 → v3 61/62 → v4 62/62, after seven `TexturesDelta` clears, 22 missing keys in each of four locales, and a handoff test-clock fix), with aarch64 check exit 0, i18n 8/8, 33 Python guards and static 62/62. [`5c163ab5`](https://github.com/54pkp/Aurora-ARM64/commit/5c163ab571cbaed93ecb55c4ee3955ecf36ec285) adds the w01-01 IPC reconnect increment, the w01-03 scanout archive evidence and the w02-04 A05.02 test: ARM64 named tests 14/14 (QA, 05:10:11, exit 0), aarch64 check exit 0, i18n 8/8 and 33 Python guards passed (four `.map(Vec::as_slice)` errors were fixed before the check). An on-device A/B smoke of `31133c11` passed overall: seat switch, watchdog auto-return and an unchanged A state. Physical 1:1 sign-off is still withheld; G11 request-identity isolation is not done; audit findings A-02 (the first QAM "Refresh devices" row is clipped) and A-03 (an extra "per-app volume" row) remain open and are not counted as passes. See the [handoff](docs/odin3-2026-12-19-handoff.zh-CN.md).

<!-- odin3-progress:begin -->

### Feature acceptance

**Feature checks passed: 611/842 (72.6%).** 9 failed, 194 blocked, 28 untested. 3 unsupported checks are excluded.

| Module | In scope | Passed | Failed | Blocked | Untested | Excluded |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Builds, sessions and rollback | 41 | 37 | 1 | 3 | 0 | 0 |
| Wayland, direct scanout and HDR | 108 | 92 | 4 | 7 | 5 | 0 |
| Accounts, offline mode and Chinese support | 84 | 77 | 0 | 7 | 0 | 0 |
| Home, library and installation | 97 | 82 | 0 | 15 | 0 | 0 |
| Game launch, overlay and cloud saves | 112 | 84 | 1 | 23 | 4 | 3 |
| Controllers and in-game keyboard | 40 | 25 | 2 | 9 | 4 | 0 |
| System controls, performance and suspend | 82 | 65 | 0 | 15 | 2 | 0 |
| Store, social features and community | 79 | 67 | 0 | 12 | 0 | 0 |
| Decky Loader and plugin UI host | 40 | 35 | 0 | 5 | 0 | 0 |
| Plugin features and interoperability | 159 | 47 | 1 | 98 | 13 | 0 |
| **Total** | 842 | 611 | 9 | 194 | 28 | 3 |

[Feature evidence](docs/odin3-features.zh-CN.md) tracks the latest documented result across builds. Each in-scope check counts once. A saved setting and its effect in a running game are separate checks. Scenario verdicts remain independent.

### Scenario acceptance

**56/118 acceptance checks passed (47.5%).** 42 in development, 1 untested and 19 with known gaps.

| Module | Total | Verified | In development | Untested | Known gaps |
| --- | ---: | ---: | ---: | ---: | ---: |
| Builds, sessions and rollback | 7 | 4 | 2 | 0 | 1 |
| Wayland, direct scanout and HDR | 23 | 15 | 7 | 0 | 1 |
| Accounts, offline mode and Chinese support | 11 | 8 | 3 | 0 | 0 |
| Home, library and installation | 11 | 7 | 4 | 0 | 0 |
| Game launch, overlay and cloud saves | 17 | 8 | 7 | 1 | 1 |
| Controllers and in-game keyboard | 5 | 0 | 5 | 0 | 0 |
| System controls, performance and suspend | 9 | 5 | 4 | 0 | 0 |
| Store, social features and community | 8 | 3 | 5 | 0 | 0 |
| Decky Loader and plugin UI host | 6 | 5 | 1 | 0 | 0 |
| Plugin features and interoperability | 21 | 1 | 4 | 0 | 16 |
| **Total** | 118 | 56 | 42 | 1 | 19 |

Each row of the [acceptance checklist](docs/odin3-game-mode.zh-CN.md) has equal weight. This retains the original verdict for each scenario, including isolated device tests where specified. The 7 historical baselines and build records are excluded. This percentage measures verification coverage. It cannot predict the remaining work or the share of games that will run.

<!-- odin3-progress:end -->

## Steam official game-mode 1:1 acceptance

**Definitions (from 2026-12-20).** Only an **official reference image overlaid with a real Odin 3 screenshot for the same interface** counts. An **official reference image** is a **1920x1080 zh-CN screenshot captured on the handheld while switched to the official Steam client (`gamescope-session-plus@steam`)** — same device, same language, ready for direct overlay; online material is interim reference only. **Done** = in some round an official reference image and an Odin 3 photo were overlaid and the pixel difference was ≤1%, verified by Dot; **Pending** = the overlay comparison has not been done yet; **Not done** = not implemented, or overlay difference >1%; **Suspected** = seen with a difference awaiting a ruling. Old-pack photos, spec excerpts, unit tests and CI are leads only and do not count as Done.

**Pass criterion (overlay ≤1%).** For the same interface, the **official reference image** (captured on the official Steam client) and the **Odin 3 real screenshot** are overlaid (aligned at the same resolution and scale); the interface passes only if the **screen difference is ≤1%**. **>1% counts as failed/suspected**, with the difference % and the main difference areas recorded in the table. In **Round 14**, 23 regular pairs + 8 same-game The Witness pairs were measured (candidate `72ab629d` = W26+W27 × 82 official images): regular **0 passed** (diff 10.26%–85.18%, median 26.77%, mean 36.45%; #08 input same as R11, not comparable → comparable 22 pairs mean 37.65→37.09, median 28.59); same-game detail three states 12.15–12.17%, menu/properties greatly improved (w04 11.99, w05 13.54, w06 9.89, w07 10.29); the same-game group failed the strict 0/±0 gate **8/8** (min 35.167% / 729,219 px); formal counts remain Done 0 / Pending 20 / Not done 1 / Suspected 6; the "Latest diff% / round" column now carries R14 diagnostic values (tolerance 16 / ±8 px; values not measured keep prior with a note) and the Status column is unchanged.

| Round | Date | Total | Done | Pending | Not done | Suspected | Notes |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| Round 1 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | No interface has had the overlay comparison yet (every "Latest diff%" is unmeasured). Suspected counts six interface items; OBS-001 and the CM TlsFailure are two cross-interface observations listed below and do not occupy one of the 27 items. |
| Round 2 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 20 overlay pairs (candidate `5cb02734` × 82 official images): 0 passed; diff 21.01–92.54%; comparable 19-pair mean 59.06→46.01% (−13.05pp); this round measured `5cb02734` (W07–W09), not the latest `c0c412ce` (W10+W11); formal counts unchanged, R2 is diagnostic |
| Round 3 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 overlay pairs (candidate `c0c412ce` × 82 official images): 0 passed; diff 10.21–91.88% (median 40.74%, mean 45.85%); 20 comparable pairs: 19 improved, 1 flat; mean 48.32→42.68% (−5.64pp); sort menu 10.21% best (44.64→10.21, +34.44pp); Home 66.29 (+23.97), left menu 31.21 (+20.13), power 45.22 (+8.38), QAM quick settings 41.15 (+4.28), library 65.12 (+3.89); properties rail 31.43 flat; measured `c0c412ce` (W10+W11), not the latest W13; formal counts unchanged, R3 is diagnostic |
| Round 4 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 overlay pairs (candidate `205f63cf` = W11b+W12 × 82 official images): 0 passed; diff 10.20–91.88% (median 40.74%, mean 46.14%); vs R3 nearly flat/slightly worse (16 pairs ≤0.05pp, 2 slightly better, 5 worse: Accessibility −2.72, Display −1.53, Customization −1.36, Controller −1.26, Gear −0.07); sort menu 10.20% best; W12 settings round 2 gave no improvement; formal counts unchanged |
| Round 5 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 overlay pairs (candidate `5f142287` = W13 × 82 official images): 0 passed; diff 10.21–91.75% (median 40.77%, mean 46.06%); vs R4 nearly flat (21 pairs ≤0.05pp; only QAM Performance +1.40pp and Detail controller-focus +0.37pp slightly better; none worse); Home 66.29 unchanged, QAM Quick Settings 41.17; W13 round 2 gave no improvement; formal counts unchanged |
| Round 6 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 overlay pairs (candidate `734039e8` = W14 + W15 library date strip × 82 official images): 0 passed; diff 10.21–91.88% (median 43.35%, mean 45.21%); vs R5: 7 improved, 8 worse, 8 flat; mean improved 0.86pp; Home 66.29→48.27 (+18.01), Properties rail 31.43→21.86 (+9.57), Left menu 31.21→25.44 (+5.78); QAM 5 pages −2.5–2.6pp, Power −3.68, Manage −1.85; formal counts unchanged |
| Round 7 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 overlay pairs (candidate `ed106390` = W15 × 82 official images): 0 passed; diff 10.21–91.88% (median 43.35%, mean 45.21%); identical to R6 (W15 has no visual change; per-pair delta ≤0.06pp); all 23 pairs re-measured in parallel in 56.8 s (serial ~5 min); formal counts unchanged |
| Round 8 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 overlay pairs (candidate `1b57c202` = W16 × 82 official images): 0 passed; diff 10.21–91.88% (median 34.69%, mean 43.12%); vs R7: 10 improved, 4 worse, 9 flat; mean improved 2.09pp, median improved 8.66pp; Power 48.90→29.36 (+19.55), Manage submenu 50.04→34.69 (+15.34), Gear 38.98→30.57 (+8.40), Properties rail 21.91→20.61 (+1.30); QAM Quick Settings 44.51, Performance 48.26 slightly worse; sort menu 10.21% best, Accessibility 18.62%; 23 pairs in parallel in 59.9 s; formal counts unchanged |
| Round 9 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 regular overlay pairs (candidate `7a68189d` = W16+W17 × 82 official images): 0 passed; diff 10.31–92.18% (median 28.99%, mean 40.92%); vs R8: 11 improved, 5 worse, 7 flat; mean improved 2.20pp, median improved 5.70pp; Manage 34.69→27.42 (+7.27), QAM 5 pages +6.4–6.8, Display 24.91 (+3.90), Controller 19.56 (+2.69), Power 26.78 (+2.58), Gear 28.99 (+1.59); uninstalled detail 90.22 (−1.25), controller-focus 92.18 (−0.30); same-game The Witness group 8 pairs: diagnostic 18.16–74.99%, strict 0/±0 8/8 failed (min 897,622 px / 43.288%); sort menu 10.31% best; formal counts unchanged, R9 is diagnostic |
| Round 10 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 regular overlay pairs (candidate `b0b93304` = W18+W19 × 82 official images): 0 passed; diff 10.30–92.32% (median 26.77%, mean 39.91%); vs R9: 11 improved, 4 worse, 8 flat; mean improved 1.00pp, median improved 2.22pp; QAM Performance 41.66→36.40 (+5.25), Display 24.91→22.09 (+2.82), Controller 19.56→17.09 (+2.47), Gear 28.99→26.53 (+2.46), Customization 21.73→19.38 (+2.35), Keyboard 27.49→25.34 (+2.15), Manage 27.42→25.34 (+2.08), System 24.31→22.78 (+1.53), Accessibility 18.64→17.22 (+1.42), Quick Settings 37.71→36.75 (+0.96); detail three states slightly worse by 0.14–0.18pp; same-game The Witness group 8 pairs: diagnostic 17.12–75.06%, strict 0/±0 8/8 failed (min 897,895 px / 43.301%); sort menu 10.30% best; formal counts unchanged, R10 is diagnostic |
| Round 11 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 regular overlay pairs (candidate `17154481` = W20+W21 × 82 official images): 0 passed; diff 10.26–92.30% (median 29.89%, mean 39.48%); **#08 Properties rail input changed to uninstalled SCREEN PLATFORMER properties (29.89%, non-same-state), not comparable → comparable 22 pairs: mean 40.79→39.91 (+0.88pp), median 30.95→28.60 (+2.35pp), 5 improved / 1 worse / 16 flat**; **Home 48.27→30.44 (+17.83pp, new Home layout)**, Controller 17.09→15.70 (+1.38); Display −0.22; same-game The Witness group 8 pairs: diagnostic 17.06–75.04%, strict 0/±0 8/8 failed (min 897,889 px / 43.301%); w08 Power 27.55% not comparable due to cloud-sync error toast (regular pair 26.77%); sort menu 10.26% best; **uninstall confirmation dialog appeared for the first time** (#18 now has an Aurora capture); formal counts unchanged, R11 is diagnostic |
| Round 12 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 regular overlay pairs (candidate `937fdf87` = W24 × 82 official images): 0 passed; diff 10.27–85.19% (median 29.89%, mean 37.42%); vs R11: 10 improved, 4 worse, 8 flat (#08 input same as R11, unchanged) → **comparable 22 pairs mean 39.91→37.77 (+2.14pp), median 28.60→28.60**; **W24 detail hero breakthrough: uninstalled detail 90.36→67.07 (+23.29), gear-focus 92.03→84.17 (+7.86), play 90.53→83.33 (+7.20), controller-focus 92.30→85.19 (+7.11)**; System 21.71 (+1.05), Friends 34.93 (+0.52), Display 22.00 (+0.31); worse: Notifications 35.40 (−0.25), Gear 26.56 (−0.08), Quick Settings 36.81 (−0.08), Performance 36.45 (−0.06), Customization 19.40 (−0.02); **same-game The Witness three states 73–75→12.26–12.28 (+61~63pp, offset [0,0])**; strict 0/±0 8/8 failed (min 897,929 px / 43.303%); sort menu 10.27% best; measured `937fdf87` (W24), not the latest W25; formal counts unchanged, R12 is diagnostic |
| Round 13 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 regular overlay pairs (candidate `621e6106` = W25 × 82 official images): 0 passed; diff 10.26–85.19% (median 29.89%, mean 37.31%); vs R12: 2 improved, 0 worse, 21 flat (Δ≤0.05pp) → **comparable 22 pairs mean 37.77→37.65, median 28.60→28.59**; **QAM Quick Settings 36.81→34.35 (+2.46pp, W25 status-row change)**, Friends 34.93→34.80 (+0.13); Keyboard 25.22→25.27 (−0.05); others ≤0.01pp; same-game The Witness same as R12 (12.27/12.28/12.28/18.75/20.67/16.81/17.78/26.40), strict 0/±0 8/8 failed (min 897,929 px / 43.303%); sort menu 10.26% best; measured `621e6106` (W25), not the latest W26 (`59098e2d`); formal counts unchanged, R13 is diagnostic |
| Round 14 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 regular overlay pairs (candidate `72ab629d` = W26+W27 × 82 official images): 0 passed; diff 10.26–85.18% (median 26.77%, mean 36.45%); vs R13 **5 improved / 3 worse / 15 flat** (row-by-row; includes non-same-state #08 Properties; comparable 22 pairs: 4 improved / 3 worse / 15 flat; QA summary says 4/2/17, inconsistent with its table — table used here) → comparable 22 pairs mean 37.65→37.09, median 28.59 (unchanged); **W26/W27 menu/properties gains: Properties rail 29.89→22.52 (+7.37), Manage submenu 25.28→18.29 (+6.99), Gear menu 26.56→20.73 (+5.83)** (offsets [4,4]/[0,−2]/[2,4]); Notifications 35.40→34.55 (+0.85), Display 22.00→21.79 (+0.21); worse: Controller 15.61→16.99 (−1.38), Friends 34.80→34.90 (−0.10), Quick Settings 34.35→34.37 (−0.03); **same-game The Witness: Gear 18.75→11.99 (+6.76), Properties 20.67→13.54 (+7.13), Manage 16.81→9.89 (+6.92), uninstall focus 17.78→10.29 (+7.49), detail trio 12.15–12.17**; strict 0/±0 8/8 failed (min 729,219 px / 35.167%, w05 Properties); sort menu 10.27% best; measured `72ab629d` (W26+W27), not the latest W28 (`c5512adf`); formal counts unchanged, R14 is diagnostic |

**Counting rule.** Total 27 = Done 0 + Pending 20 + Not done 1 + Suspected 6; each interface is placed in exactly one class. The six suspected interface items are Top bar, Bottom bar prompt sets, Home, QAM Quick Settings, QAM Help and Power menu. The cross-interface/startup observations OBS-001 (EBUSY) and CM TlsFailure appear under Suspected observations below and are not counted in the 27. Round 2 Lane 08 ruling: 24 pairs independently recomputed, 13 groups matched; formal counts stay as tabulated (Done 0 / Pending 20 / Not done 1 / Suspected 6); a separate **diagnostic observation 0/9/1/17** (Done/Pending/Not done/Suspected) is recorded as non-formal and does not change the Status column.

**Round 2 overlay and ruling (2026-12-20).** QA ran `tools/odin3-1to1-overlay.py --tolerance 16 --max-shift 8` on **20 pairs**: candidate `5cb02734` (W07–W09) captures in `full-ui-capture-5cb02734-1345/` × official captures in `official-steam-shots-1248/` (82 images, 1920x1080 zh-CN); **0 pairs passed**, diff **21.01%–92.54%** (median 43.89%, mean 48.32%). Against R1, the comparable 19-pair mean went **59.06% → 46.01% (−13.05pp)** and the median 63.43% → 43.14%; 18 pairs improved (1 pair changed game and is not comparable). Data: `qa-4c845f02/overlay-measure-round2.md` (per-pair JSON/diff PNGs in `overlay-measure-round2/`; R1 in `overlay-measure-round1.md`). **Note: this round's Aurora captures are `5cb02734` (W07–W09), not the latest `c0c412ce` (W10+W11)** — the next round must re-capture and re-measure. Lane 08 Round 2 ruling: 24 pairs independently recomputed (including Top bar 97.98%, Bottom bar 89.90%, Manage submenu 48.82%, etc.), 13 groups matched; formal counts remain **Done 0 / Pending 20 / Not done 1 / Suspected 6** (Status column unchanged); a diagnostic observation 0/9/1/17 is recorded separately (non-formal).

**Round 3 overlay (2026-12-20).** QA ran the same tool (`tools/odin3-1to1-overlay.py --tolerance 16 --max-shift 8`) on **23 pairs**: candidate `c0c412ce` (W10+W11) captures in `full-ui-capture-c0c412ce-1418/` (41 images) × official captures in `official-steam-shots-1248/` (82 images); **0 pairs passed**, diff **10.21%–91.88%** (median 40.74%, mean 45.85%). Of the 20 comparable pairs, **19 improved and 1 stayed flat** (Properties left rail 31.43%→31.43%), mean **48.32% → 42.68% (−5.64pp)**, median 43.89% → 40.43%; **Library sort menu 10.21% is the current best** (44.64→10.21, +34.44pp; offset [1,−1]), Home 66.29 (+23.97), Left menu 31.21 (+20.13), Power 45.22 (+8.38), QAM Quick Settings 41.15 (+4.28), Library 65.12 (+3.89); detail ~92% (VVVVVV ↔ official The Witness, different game, not comparable); new pairs: Accessibility 20.12%, Uninstalled detail 88.97%, Detail controller-focus 91.88%. Data: `qa-4c845f02/overlay-measure-round3.md` (per-pair JSON/diff PNGs in `overlay-measure-round3/`). **This round's Aurora captures are `c0c412ce` (W10+W11), not the latest W13** — the next round must re-capture and re-measure. Formal counts remain **Done 0 / Pending 20 / Not done 1 / Suspected 6** (Status column unchanged).

**Rounds 4–8 overlay (2026-12-20).** Same tool/tolerance/alignment (`--tolerance 16 --max-shift 8`); 23 pairs per round (82 official images × 39–41 captures per candidate); **0 pairs passed in every round**; formal counts remain **Done 0 / Pending 20 / Not done 1 / Suspected 6** (Status column unchanged).

- **R4 (`205f63cf` = W11b+W12)**: diff 10.20%–91.88%, median 40.74%, mean 46.14%; vs R3 nearly flat / slightly worse (16 pairs ≤0.05pp, 2 slightly better, 5 worse: Accessibility −2.72, Display −1.53, Customization −1.36, Controller −1.26, Gear −0.07); sort menu 10.20% best; W12 settings round 2 gave no improvement.
- **R5 (`5f142287` = W13)**: diff 10.21%–91.75%, median 40.77%, mean 46.06%; vs R4 nearly flat (21 pairs ≤0.05pp; only QAM Performance +1.40pp and Detail controller-focus +0.37pp slightly better; none worse); Home 66.29 unchanged, QAM Quick Settings 41.17; W13 round 2 gave no improvement.
- **R6 (`734039e8` = W14 + W15 library date strip)**: diff 10.21%–91.88%, median 43.35%, mean 45.21%; vs R5: 7 improved, 8 worse, 8 flat; mean improved 0.86pp; Home 66.29→48.27 (+18.01), Properties rail 31.43→21.86 (+9.57), Left menu 31.21→25.44 (+5.78); QAM 5 pages −2.5–2.6pp, Power −3.68, Manage −1.85.
- **R7 (`ed106390` = W15)**: diff 10.21%–91.88%, median 43.35%, mean 45.21%, identical to R6 (W15 has no visual change; per-pair delta ≤0.06pp); all 23 pairs re-measured in parallel in **56.8 s** (serial ~5 min).
- **R8 (`1b57c202` = W16)**: diff 10.21%–91.88%, **median 34.69%, mean 43.12%**; vs R7: 10 improved, 4 worse, 9 flat; mean improved 2.09pp, median improved 8.66pp; **Power 48.90→29.36 (+19.55), Manage submenu 50.04→34.69 (+15.34), Gear 38.98→30.57 (+8.40), Properties rail 21.91→20.61 (+1.30)**; QAM Quick Settings 43.74→44.51 (−0.78), Performance 47.59→48.26 (−0.67) slightly worse; sort menu 10.21% still best, Accessibility 18.62% new settings low; 23 pairs in parallel in **59.9 s**, single-window 360 s capture (41 images).

**Speed-up (from R7).** Overlay runs in parallel on 8 workers: 23 pairs in **56.8–59.9 s** (serial ~5 min; R7 56.8 s verified against serial, R8 59.9 s); capture switched to a **360 s watchdog single-window capture** (R8 `full-ui-capture-1b57c202-1600/`: 50 shots in one window, 41 used); cadence is **two waves per candidate**. Data: `qa-4c845f02/overlay-measure-round4.md` … `overlay-measure-round8.md` (per-pair JSON/diff PNGs in `overlay-measure-round4/` … `overlay-measure-round8/`).

**Round 9 overlay (2026-12-20, candidate `7a68189d` = W16+W17).** The 23 regular pairs (VVVVVV etc., **non-same-game**) use `--tolerance 16 --max-shift 8` diagnostics; the **8 same-game The Witness pairs** run both 16/±8 diagnostics and the **`--tolerance 0 --max-shift 0` strict gate** (full original frame; any RGB channel difference = 1 differing pixel; denominator 2,073,600; **pass at ≤20,736 pixels**; no cropping/masking/shifting/rounding; **the gate applies to all 27 items**; this round only the 8 Witness re-capture pairs ran the strict gate (8/8 failed; w08 Power is a mixed state and is not a same-state formal judgment), and the other 23 regular pairs are non-/mixed same-state → N/A as the formal same-state score). Inputs: official `official-steam-shots-1248/` (82 images) × Aurora `full-ui-capture-7a68189d-1708/` (50 images = 41 regular + 9 The Witness; `ab-smoke-7a68189d.md` smoke PASS). Data: `qa-4c845f02/overlay-measure-round9.md` (`overlay-measure-round9/regular/`, `/witness/`, `/witness-strict/`). All 39 measurements (23 regular + 8 diagnostic + 8 strict) ran on 8 parallel workers in **79.4 s**. Independent adjudication `w20-r9-judge.md` (17:21) recomputed 39/39 consistently.

- **Regular 23 pairs**: **0 passed**; diff **10.31%–92.18%** (median **28.99%**, mean **40.92%**); vs R8 **11 improved / 5 worse / 7 flat**, mean improved 2.20pp, median improved 5.70pp; Manage submenu 34.69→27.42 (+7.27), QAM 5 pages +6.4–6.8 (Quick Settings 37.71, Notifications 35.11, Friends 35.78, Performance 41.66, Help 36.40), Display 24.91 (+3.90), Controller 19.56 (+2.69), Power 26.78 (+2.58), Gear 28.99 (+1.59); worse: uninstalled detail 90.22 (−1.25), detail controller-focus 92.18 (−0.30), gear-focus 91.91 (−0.16), Library 65.25 (−0.13), sort 10.31 (−0.10), Accessibility 18.64 (−0.02). Sort menu 10.31% still best.
- **Same-game The Witness group (8 pairs; w08 Power is a mixed state)**: **strict 0/±0 8/8 failed** (min 897,622 px / 43.288%, max 1,908,728 / 92.049%, all far above the 20,736 limit); 16/±8 diagnostic mean 40.87%, range 18.16–74.99%. **Independent adjudication (`w20-r9-judge.md`)**: w08 Power has official library background/sleep focus vs Aurora home background/switch-to-desktop focus → mixed state, not same-state; in the R1 same-metric recompute Properties (right favourite → left rail General), Manage (back → Hide) and Power (different background/focus) are also mixed states, not usable for causality or acceptance; valid same-state R1 comparisons: Gear 65.79→19.13 (improved), Detail play 72.21→73.49 (worse by 1.27pp), Detail gear 72.57→74.97 (worse by 2.41pp); controller-focus / uninstall-focus were not paired in R1.
- **Same-game vs non-same-game (VVVVVV)**: detail three states 73–75% vs 90–92% (same-game lower by ~17pp), Gear 19.13% vs 28.99%, Manage 18.16% vs 27.42%; Properties 20.68% vs 20.60% close, Power 26.40% (mixed state) vs 26.78%. → **Non-same-game (VVVVVV) 91.69/91.75/91.88 are no longer a same-state baseline; the real detail values are 73–75%.** The adjudication also notes: regular #23's official `o-48` is actually play focus, so it cannot be subtracted against `o-41` controller focus; same-game captures may still differ in input hints, play data and activity areas.

| Same-game The Witness pair (official ↔ Aurora) | 16/±8 diag | offset | strict 0/±0 pixels | strict % | pass? | same-round non-same-game |
| --- | ---: | --- | ---: | ---: | --- | ---: |
| w01 Detail · Play (`o-40` ↔ `detail_the-witness_focus-play.png`) | 73.49% | [0,5] | 1,885,854 | 90.946% | ❌ | 90.42% |
| w02 Detail · controller focus (`o-41` ↔ `detail_the-witness_focus-controller.png`) | 74.99% | [0,5] | 1,908,728 | 92.049% | ❌ | 92.18% |
| w03 Detail · gear focus (`o-42` ↔ `detail_the-witness_focus-gear.png`) | 74.97% | [0,5] | 1,907,884 | 92.008% | ❌ | 91.91% |
| w04 Gear menu (`o-44` ↔ `detail_the-witness_context-menu_focus-favorite.png`) | 19.13% | [0,4] | 1,893,684 | 91.323% | ❌ | 28.99% |
| w05 Properties · General (`o-46` ↔ `detail_the-witness_properties-general.png`) | 20.68% | [8,8] | 897,622 | 43.288% | ❌ | 20.60% |
| w06 Manage submenu (`o-55` ↔ `detail_the-witness_manage-menu_focus-hide.png`) | 18.16% | [1,4] | 1,755,046 | 84.638% | ❌ | 27.42% |
| w07 Manage · uninstall focus (`o-56` ↔ `detail_the-witness_manage-menu_focus-uninstall.png`) | 19.18% | [1,4] | 1,778,445 | 85.766% | ❌ | — |
| w08 Power menu (`o-63`, game-independent) | 26.40% | [8,−8] | 1,842,418 | 88.851% | ❌ | 26.78% |

> **Formal gate**: full original frame `tol=0 / shift=0` (any RGB channel difference counts 1 pixel; ≤20,736/2,073,600 = ≤1%; no cropping/masking/shifting/rounding) → **applies to all 27 items**; this round only the 8 Witness re-capture pairs ran the strict gate and 8/8 failed (w08 Power is a mixed state, not a same-state formal judgment; the other 7 same-state pairs also all exceed the threshold); the other 23 regular pairs are non-/mixed same-state, and items without a same-state formal score are recorded as N/A. 16/±8 is diagnostic only and does not sign 1:1. **Independent adjudication `w20-r9-judge.md` (17:21)**: formal 27 items remain 0/20/1/6; all R9 percentages here are diagnostic, not strict acceptance; #12 Library 65.25% (up 0.13pp from R8 65.12%, slightly worse; the 64.99% in the dispatch is not supported by the original images/metric and is not adopted); #1/#2 have no independent R9 regular pair, so band statistics are not mixed in; valid same-state R1 comparisons are only Gear / Detail play / Detail gear (see above).

**Round 10 overlay (2026-12-20, candidate `b0b93304` = W18+W19).** The 23 regular pairs (VVVVVV etc., **non-same-game**) use `--tolerance 16 --max-shift 8` diagnostics; the **8 same-game The Witness pairs** run 16/±8 diagnostics plus the **`--tolerance 0 --max-shift 0` strict gate** (full original frame; any RGB channel difference = 1 differing pixel; denominator 2,073,600; **pass at ≤20,736 pixels**; no cropping/masking/shifting/rounding; the gate applies to all 27 items). Inputs: official `official-steam-shots-1248/` (82 images) × Aurora `full-ui-capture-b0b93304-1745/` (50 images = 41 regular + 9 The Witness; `ab-smoke-b0b93304.md` smoke PASS). Data: `qa-4c845f02/overlay-measure-round10.md` (`overlay-measure-round10/regular/`, `/witness/`, `/witness-strict/`). All 39 measurements (23 regular + 8 diagnostic + 8 strict) ran on 8 parallel workers in **79.7 s**. **On-demand this round**: W18+W19 changed Home/library/QAM/settings/detail/game_menus/chrome → all 23 regular pairs and the 8 Witness pairs were re-measured.

- **Regular 23 pairs**: **0 passed**; diff **10.30%–92.32%** (median **26.77%**, mean **39.91%**); vs R9 **11 improved / 4 worse / 8 flat**, mean improved 1.00pp, median improved 2.22pp; improved: QAM Performance 41.66→36.40 (+5.25), Display 24.91→22.09 (+2.82), Controller 19.56→17.09 (+2.47), Gear 28.99→26.53 (+2.46), Customization 21.73→19.38 (+2.35), Keyboard 27.49→25.34 (+2.15), Manage 27.42→25.34 (+2.08), System 24.31→22.78 (+1.53), Accessibility 18.64→17.22 (+1.42), Quick Settings 37.71→36.75 (+0.96), Friends +0.21, Power +0.01; worse: detail (VVVVVV) play 90.42→90.60 (−0.18), gear-focus 91.91→92.06 (−0.15), uninstalled detail 90.22→90.35 (−0.14), controller-focus 92.18→92.32 (−0.14). Sort menu 10.30% still best; Controller 17.09% and Accessibility 17.22% next lowest. Note offsets changed broadly (W18/W19 layout shifts: detail three states [1,8], Gear [8,5], Manage [3,5], settings pages [3,4]/[3,5]/[0,5]) → layout is moving; part of the diff change comes from alignment.
- **Witness re-capture group (8 pairs; w08 Power is a mixed state, not a same-state formal judgment)**: **strict 0/±0 8/8 failed** (min 897,895 px / 43.301% (w05 Properties), max 1,908,423 / 92.034% (w02), all far above the 20,736 limit); 16/±8 diagnostic mean 40.55%, range 17.12–75.06%. Almost no gain vs R9 (−0.11 to +1.34pp); valid same-state R1 comparisons: play 72.21→73.60 (worse by 1.39pp), gear 72.57→75.06 (worse by 2.49pp), Gear menu 65.79→18.70 (improved); Properties/Manage/Power R1 comparisons are mixed-state, not acceptance. Same-game vs non-same-game: detail 73.60/75.06/75.06 vs 90.60/92.32/92.06; Gear 18.70 vs 26.53; Manage 17.12 vs 25.34; Properties 20.60 vs 20.60; Power 26.40 vs 26.77 → same-game real values 73–75%, non-same-game 90–92% is not a same-state baseline.

| Witness re-capture pair (R10; official ↔ Aurora) | R10 16/±8 diag | R9 | Δ(pp) | strict 0/±0 pixels | strict % | pass? | same-round non-same-game |
| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| w01 Detail · Play (`o-40` ↔ `detail_the-witness_focus-play.png`) | 73.60% | 73.49% | −0.11 | 1,885,567 | 90.932% | ❌ | 90.60% |
| w02 Detail · controller focus (`o-41` ↔ `detail_the-witness_focus-controller.png`) | 75.06% | 74.99% | −0.07 | 1,908,423 | 92.034% | ❌ | 92.32% |
| w03 Detail · gear focus (`o-42` ↔ `detail_the-witness_focus-gear.png`) | 75.06% | 74.97% | −0.09 | 1,907,986 | 92.013% | ❌ | 92.06% |
| w04 Gear menu (`o-44` ↔ `detail_the-witness_context-menu_focus-favorite.png`) | 18.70% | 19.13% | +0.43 | 1,894,109 | 91.344% | ❌ | 26.53% |
| w05 Properties · General (`o-46` ↔ `detail_the-witness_properties-general.png`) | 20.60% | 20.68% | +0.08 | 897,895 | 43.301% | ❌ | 20.60% |
| w06 Manage submenu (`o-55` ↔ `detail_the-witness_manage-menu_focus-hide.png`) | 17.12% | 18.16% | +1.04 | 1,755,892 | 84.678% | ❌ | 25.34% |
| w07 Manage · uninstall focus (`o-56` ↔ `detail_the-witness_manage-menu_focus-uninstall.png`) | 17.84% | 19.18% | +1.34 | 1,778,508 | 85.769% | ❌ | — |
| w08 Power menu (`o-63`, game-independent; mixed state) | 26.40% | 26.40% | 0.00 | 1,842,418 | 88.851% | ❌ | 26.77% |

> The strict 0/±0 gate applies to all 27 items; this round only the 8 Witness re-capture pairs ran the strict gate and 8/8 failed (w08 Power is a mixed state, not a same-state formal judgment; the other 7 same-state pairs also all exceed the threshold), and the other 23 regular pairs are non-/mixed same-state → items without a same-state formal score are recorded as N/A; 16/±8 is diagnostic only and does not sign 1:1. Valid same-state R1 comparisons are only Gear menu / Detail play / Detail gear; Properties/Manage/Power R1 comparisons are mixed-state, not acceptance. **Formal 27 items remain 0/20/1/6; all R10 percentages here are diagnostic, not strict acceptance.**

**Round 11 overlay (2026-12-20, candidate `17154481` = W20+W21).** The 23 regular pairs (VVVVVV etc., **non-same-game**) use `--tolerance 16 --max-shift 8` diagnostics; the **8 same-game The Witness pairs** run 16/±8 diagnostics plus the **`--tolerance 0 --max-shift 0` strict gate** (full original frame; any RGB channel difference = 1 differing pixel; denominator 2,073,600; **pass at ≤20,736 pixels**; no cropping/masking/shifting/rounding; the gate applies to all 27 items). Inputs: official `official-steam-shots-1248/` (82 images) × Aurora `full-ui-capture-17154481-1817/` (50 images = 41 regular + 9 The Witness; `ab-smoke-17154481.md` smoke PASS). Data: `qa-4c845f02/overlay-measure-round11.md` (`overlay-measure-round11/regular/`, `/witness/`, `/witness-strict/`). All 39 measurements (23 regular + 8 diagnostic + 8 strict) ran on 8 parallel workers in **87.1 s**. **On-demand this round**: W20+W21 changed chrome/library/QAM/settings/detail/Home/game_menus/PIN → all 23 regular pairs and the 8 Witness pairs were re-measured.

- **Regular 23 pairs**: **0 passed**; diff **10.26%–92.30%** (median 29.89%, mean 39.48%); **⚠ #08 Properties rail input changed, not directly comparable to R10**: W20/W21 uninstall now opens a **confirm dialog** (no longer lands on VVVVVV properties) → no VVVVVV properties capture this round; 08 uses `detail_screen-platformer_properties-general_focus-favorite.png` (SCREEN PLATFORMER, **uninstalled**, focus Install/choose install location) → **29.89%** (R10 used VVVVVV properties 20.60%) → **comparable 22 pairs (excluding 08)**: mean 40.79→**39.91** (+0.88pp), median 30.95→**28.60** (+2.35pp); **5 improved / 1 worse / 16 flat**; **Home 48.27→30.44 (+17.83pp, W20/W21 new Home layout, offset [4,0])**, Controller 17.09→15.70 (+1.38); other changes ≤0.25pp (sort +0.04, detail play +0.07, gear-focus +0.03, Gear menu +0.05, Manage +0.06, Friends +0.11, System +0.03, controller-focus +0.03 etc.); worse: Display 22.09→22.31 (−0.22) mainly. Current lowest (comparable): sort menu 10.26%, Controller 15.70%, Accessibility 17.26%, Customization 19.38%, System 22.75%, Display 22.31%, Manage 25.28%, Keyboard 25.35%, Left menu 25.44%, Gear 26.48%, Power 26.77%.
- **Witness re-capture group (8 pairs; w08 Power is a mixed state, not a same-state formal judgment)**: **strict 0/±0 8/8 failed** (min 897,889 px / 43.301% (w05 Properties), max 1,907,972 / 92.013% (w02), all far above the 20,736 limit); 16/±8 diagnostic mean 40.67%, range 17.06–75.04%. W20/W21 had no material effect on same-game detail (other 7 pairs within 0.10pp of R10); **w08 note**: the r2 power capture (y-15) has a bottom-right toast "Steam 云出现错误（请求超时）" (r2 18:11:00 `Steam Cloud sync error app_id=210970 … request timed out`), while r1 power (t1-49) has no toast → w08 27.55% vs R10 26.40% differs by 1.15pp due to the toast, not an interface change; regular 10-power-menu stays 26.77% → **use the regular pair 26.77% for Power**. Same-game vs non-same-game: detail 73.5–75.0 vs 90.5–92.3 (lower by ~17pp); Gear 18.80 vs 26.48; Manage 17.06 vs 25.28; Properties 20.60 (Witness) vs 29.89 (uninstalled SCREEN PLATFORMER, non-same-state, reference only); Power 26.77 (regular).
- **New evidence: uninstall confirmation dialog appears for the first time** (`ab-smoke-17154481.md` 18:17; `full-ui-capture-17154481-1817/detail_vvvvvv_uninstall-confirm_focus-cancel.png`): Manage→Uninstall (red focus)→Enter → dialog "要卸载 VVVVVV 吗？" (focus **Cancel**; buttons Cancel / Uninstall; body "删除 72.4 MB 文件，游戏文件夹内存档会删除，Steam 云存档不受影响") → no longer Properties; Esc closes (not uninstalled, VDF 9 unchanged) → Home. **#18 Uninstall confirmation now has an Aurora capture for the first time**; formal pairing with official `o-57` / strict gate still pending → still N/A.

| Witness re-capture pair (R11; official ↔ Aurora) | R11 16/±8 diag | R10 | Δ(pp) | strict 0/±0 pixels | strict % | pass? | same-round non-same-game |
| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| w01 Detail · Play (`o-40` ↔ `detail_the-witness_focus-play.png`) | 73.52% | 73.60% | +0.08 | 1,884,210 | 90.867% | ❌ | 90.53% |
| w02 Detail · controller focus (`o-41` ↔ `detail_the-witness_focus-controller.png`) | 75.04% | 75.06% | +0.02 | 1,907,972 | 92.013% | ❌ | 92.30% |
| w03 Detail · gear focus (`o-42` ↔ `detail_the-witness_focus-gear.png`) | 75.02% | 75.06% | +0.04 | 1,907,128 | 91.972% | ❌ | 92.03% |
| w04 Gear menu (`o-44` ↔ `detail_the-witness_context-menu_focus-favorite.png`) | 18.80% | 18.70% | −0.10 | 1,894,864 | 91.380% | ❌ | 26.48% |
| w05 Properties · General (`o-46` ↔ `detail_the-witness_properties-general.png`) | 20.60% | 20.60% | 0.00 | 897,889 | 43.301% | ❌ | — (non-same-state 29.89% uninstalled) |
| w06 Manage submenu (`o-55` ↔ `detail_the-witness_manage-menu_focus-hide.png`) | 17.06% | 17.12% | +0.06 | 1,747,002 | 84.250% | ❌ | 25.28% |
| w07 Manage · uninstall focus (`o-56` ↔ `detail_the-witness_manage-menu_focus-uninstall.png`) | 17.78% | 17.84% | +0.06 | 1,778,475 | 85.767% | ❌ | — |
| w08 Power menu (`o-63`; mixed state; includes cloud-sync error toast) | 27.55% | 26.40% | −1.15 | 1,842,437 | 88.852% | ❌ | 26.77% |

> The strict 0/±0 gate applies to all 27 items; this round only the 8 Witness re-capture pairs ran the strict gate and 8/8 failed (w08 Power is a mixed state and includes a cloud-sync error toast, not a same-state formal judgment; the other 7 same-state pairs also all exceed the threshold), and the other 23 regular pairs are non-/mixed same-state → items without a same-state formal score are recorded as N/A; 16/±8 is diagnostic only and does not sign 1:1. Valid same-state R1 comparisons are only Gear menu / Detail play / Detail gear; Properties/Manage/Power R1 comparisons are mixed-state, not acceptance. **Formal 27 items remain 0/20/1/6; all R11 percentages here are diagnostic, not strict acceptance.**

**Round 12 overlay (2026-12-20, candidate `937fdf87` = W24).** The 23 regular pairs (VVVVVV etc., **non-same-game**) use `--tolerance 16 --max-shift 8` diagnostics; the **8 same-game The Witness pairs** run 16/±8 diagnostics plus the **`--tolerance 0 --max-shift 0` strict gate** (full original frame; denominator 2,073,600; pass at ≤20,736 pixels; no cropping/masking/shifting/rounding; the gate applies to all 27 items). Inputs: official `official-steam-shots-1248/` (82 images) × Aurora `full-ui-capture-937fdf87-1921/` (50 images = 41 regular + 9 The Witness; `ab-smoke-937fdf87.md` smoke PASS). Data: `qa-4c845f02/overlay-measure-round12.md` (`overlay-measure-round12/regular/`, `/witness/`, `/witness-strict/`). All 39 measurements (23 regular + 8 diagnostic + 8 strict) ran on 8 parallel workers in **75.3 s**. **On-demand this round**: W24 changed detail hero / uninstall confirmation dialog / settings / library etc. → all 23 regular pairs and the 8 Witness pairs were re-measured. **Note: this measured `937fdf87` (W24), not the latest W25 (`621e6106`).**

- **Regular 23 pairs**: **0 passed**; diff **10.27%–85.19%** (median 29.89%, mean 37.42%); vs R11 **10 improved / 4 worse / 8 flat** (#08 input same as R11, unchanged); **comparable 22 pairs** mean 39.91→**37.77** (+2.14pp), median 28.60→28.60; **W24 detail hero breakthrough**: uninstalled detail 90.36→**67.07** (+23.29pp), gear-focus 92.03→**84.17** (+7.86), play 90.53→**83.33** (+7.20), controller-focus 92.30→**85.19** (+7.11) (offsets also changed: [8,0]/[5,−1]/[4,−1]/[8,−1]); others: System 22.75→21.71 (+1.05), Friends 35.45→34.93 (+0.52), Display 22.31→22.00 (+0.31), Keyboard +0.13, Controller/Accessibility +0.09; worse: Notifications 35.15→35.40 (−0.25), Gear menu 26.48→26.56 (−0.08), Quick Settings 36.73→36.81 (−0.08), Performance 36.39→36.45 (−0.06), Customization 19.38→19.40 (−0.02). Current lowest: sort 10.27%, Controller 15.61%, Accessibility 17.17%, Customization 19.40%, System 21.71%, Display 22.00%, Manage 25.28%, Keyboard 25.22%, Left menu 25.44%, Gear 26.56%, Power 26.77%; highest: controller-focus 85.19%, gear-focus 84.17%, play 83.33%, uninstalled detail 67.07%, Library 65.25%, Home 30.43%.
- **Same-game The Witness group (8 pairs; w08 Power is a mixed state, not a same-state formal judgment)**: **W24 cut the same-game detail three states from 73–75% to 12.26–12.28% (+61~63pp)** — offset becomes **[0,0]** (W24 hero layout aligns with official), the biggest single improvement since R1; strict 0/±0 **8/8 failed** (min 897,929 px / 43.303% (w05 Properties); w01–w03 fell from ~90–92% to 79–81% (1.65–1.67M px) → still ~80× above the 20,736 limit); 16/±8 diagnostic mean **17.15%** (R11 40.67%), range 12.26–26.40%; w04 18.75, w05 20.67, w06 16.81, w07 17.78, w08 26.40 (basically flat vs R11). Same-game vs non-same-game: detail 12.26/12.28/12.28 vs 83.33/85.19/84.17 (lower by 71–73pp); Gear 18.75 vs 26.56; Manage 16.81 vs 25.28; Properties 20.67 (Witness) vs 29.89 (uninstalled SCREEN PLATFORMER, non-same-state); Power 26.40 vs 26.77 → same-game detail three states 12.26–12.28% are now the best "Detail" level, but 1:1 only counts strict 0/±0 (8/8 failed).

| Witness re-capture pair (R12; official ↔ Aurora) | R12 16/±8 diag | R11 | Δ(pp) | strict 0/±0 pixels | strict % | pass? | same-round non-same-game |
| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| w01 Detail · Play (`o-40` ↔ `detail_the-witness_focus-play.png`) | 12.26% | 73.52% | +61.26 | 1,647,101 | 79.432% | ❌ | 83.33% |
| w02 Detail · controller focus (`o-41` ↔ `detail_the-witness_focus-controller.png`) | 12.28% | 75.04% | +62.76 | 1,672,066 | 80.636% | ❌ | 85.19% |
| w03 Detail · gear focus (`o-42` ↔ `detail_the-witness_focus-gear.png`) | 12.28% | 75.02% | +62.74 | 1,671,994 | 80.632% | ❌ | 84.17% |
| w04 Gear menu (`o-44` ↔ `detail_the-witness_context-menu_focus-favorite.png`) | 18.75% | 18.80% | +0.05 | 1,893,993 | 91.338% | ❌ | 26.56% |
| w05 Properties · General (`o-46` ↔ `detail_the-witness_properties-general.png`) | 20.67% | 20.60% | −0.07 | 897,929 | 43.303% | ❌ | — (non-same-state 29.89%) |
| w06 Manage submenu (`o-55` ↔ `detail_the-witness_manage-menu_focus-hide.png`) | 16.81% | 17.06% | +0.25 | 1,746,131 | 84.208% | ❌ | 25.28% |
| w07 Manage · uninstall focus (`o-56` ↔ `detail_the-witness_manage-menu_focus-uninstall.png`) | 17.78% | 17.78% | 0.00 | 1,778,378 | 85.763% | ❌ | — |
| w08 Power menu (`o-63`; mixed state) | 26.40% | 27.55% | +1.15 | 1,842,412 | 88.851% | ❌ | 26.77% |

> The strict 0/±0 gate applies to all 27 items; this round only the 8 Witness re-capture pairs ran the strict gate and 8/8 failed (w08 Power is a mixed state, not a same-state formal judgment; the other 7 same-state pairs also all exceed the threshold), and the other 23 regular pairs are non-/mixed same-state → items without a same-state formal score are recorded as N/A; 16/±8 is diagnostic only and does not sign 1:1. Valid same-state R1 comparisons are only Gear menu / Detail play / Detail gear; Properties/Manage/Power R1 comparisons are mixed-state, not acceptance. **Formal 27 items remain 0/20/1/6; all R12 percentages here are diagnostic, not strict acceptance.**

**Round 13 overlay (2026-12-20, candidate `621e6106` = W25).** The 23 regular pairs (VVVVVV etc., **non-same-game**) use `--tolerance 16 --max-shift 8` diagnostics; the **8 same-game The Witness pairs** run 16/±8 diagnostics plus the **`--tolerance 0 --max-shift 0` strict gate** (full original frame; denominator 2,073,600; pass at ≤20,736 pixels; no cropping/masking/shifting/rounding; the gate applies to all 27 items). Inputs: official `official-steam-shots-1248/` (82 images) × Aurora `full-ui-capture-621e6106-1953/` (50 images = 41 regular + 9 The Witness). Data: `qa-4c845f02/overlay-measure-round13.md` (`overlay-measure-round13/regular/`, `/witness/`, `/witness-strict/`). All 39 measurements (23 regular + 8 diagnostic + 8 strict) ran on 8 parallel workers in **81.4 s**. **On-demand this round**: W25 changed QAM status row / keyboard theme / detail body material / badges → all 23 pairs + 8 Witness pairs re-measured. **Note: this measured `621e6106` (W25), not the latest W26 (`59098e2d`).**

- **Regular 23 pairs**: **0 passed**; diff **10.26%–85.19%** (median 29.89%, mean 37.31%, R12 37.42); vs R12 **2 improved / 0 worse / 21 flat** (Δ≤0.05pp); **comparable 22 pairs** mean 37.77→**37.65**, median 28.60→28.59; **QAM Quick Settings 36.81→34.35 (+2.46pp; offset [0,2]→[0,4], W25 QAM status-row change)**, Friends 34.93→34.80 (+0.13); Keyboard 25.22→25.27 (−0.05); all others ≤0.01pp (Home 30.42, Left menu 25.44, Library 65.25, sort 10.26, Gear 26.56, Manage 25.28, Power 26.77, System 21.71, Display 22.00, Controller 15.61, Customization 19.40, Accessibility 17.17 etc.). Sort menu 10.26% still best.
- **Same-game The Witness group (8 pairs; w08 Power is a mixed state, not a same-state formal judgment)**: **identical to R12** (W25 did not change detail hero layout): diagnostic 12.27/12.28/12.28/18.75/20.67/16.81/17.78/26.40; **strict 0/±0 8/8 failed** (min 897,929 px / 43.303% (w05 Properties); detail three states 1,647,103–1,672,073 px / 79.4–80.6%); W24's detail hero result is preserved. Same-game vs non-same-game: detail 12.27/12.28/12.28 vs 83.33/85.19/84.17; Gear 18.75 vs 26.56; Manage 16.81 vs 25.28; Properties 20.67 (Witness) vs 29.89 (uninstalled SCREEN PLATFORMER, non-same-state); Power 26.40 vs 26.77.

| Witness re-capture pair (R13; official ↔ Aurora) | R13 16/±8 diag | R12 | Δ(pp) | strict 0/±0 pixels | strict % | pass? | same-round non-same-game |
| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| w01 Detail · Play (`o-40` ↔ `detail_the-witness_focus-play.png`) | 12.27% | 12.26% | +0.01 | 1,647,103 | 79.432% | ❌ | 83.33% |
| w02 Detail · controller focus (`o-41` ↔ `detail_the-witness_focus-controller.png`) | 12.28% | 12.28% | 0.00 | 1,672,073 | 80.636% | ❌ | 85.19% |
| w03 Detail · gear focus (`o-42` ↔ `detail_the-witness_focus-gear.png`) | 12.28% | 12.28% | 0.00 | 1,672,001 | 80.633% | ❌ | 84.17% |
| w04 Gear menu (`o-44` ↔ `detail_the-witness_context-menu_focus-favorite.png`) | 18.75% | 18.75% | 0.00 | 1,893,993 | 91.338% | ❌ | 26.56% |
| w05 Properties · General (`o-46` ↔ `detail_the-witness_properties-general.png`) | 20.67% | 20.67% | 0.00 | 897,929 | 43.303% | ❌ | — (non-same-state 29.89%) |
| w06 Manage submenu (`o-55` ↔ `detail_the-witness_manage-menu_focus-hide.png`) | 16.81% | 16.81% | 0.00 | 1,746,131 | 84.208% | ❌ | 25.28% |
| w07 Manage · uninstall focus (`o-56` ↔ `detail_the-witness_manage-menu_focus-uninstall.png`) | 17.78% | 17.78% | 0.00 | 1,778,378 | 85.763% | ❌ | — |
| w08 Power menu (`o-63`; mixed state) | 26.40% | 26.40% | 0.00 | 1,842,412 | 88.851% | ❌ | 26.77% |

> The strict 0/±0 gate applies to all 27 items; this round only the 8 Witness re-capture pairs ran the strict gate and 8/8 failed (w08 Power is a mixed state, not a same-state formal judgment; the other 7 same-state pairs also all exceed the threshold), and the other 23 regular pairs are non-/mixed same-state → items without a same-state formal score are recorded as N/A; 16/±8 is diagnostic only and does not sign 1:1. Valid same-state R1 comparisons are only Gear menu / Detail play / Detail gear; Properties/Manage/Power R1 comparisons are mixed-state, not acceptance. **Formal 27 items remain 0/20/1/6; all R13 percentages here are diagnostic, not strict acceptance.**

**Round 14 overlay (2026-12-20, candidate `72ab629d` = W26+W27).** The 23 regular pairs (VVVVVV etc., **non-same-game**) use `--tolerance 16 --max-shift 8` diagnostics; the **8 same-game The Witness pairs** run 16/±8 diagnostics plus the **`--tolerance 0 --max-shift 0` strict gate** (full original frame; denominator 2,073,600; pass at ≤20,736 pixels; no cropping/masking/shifting/rounding; the gate applies to all 27 items). Inputs: official `official-steam-shots-1248/` (82 images) × Aurora `full-ui-capture-72ab629d-2024/` (50 images = 41 regular + 9 The Witness; `ab-smoke-72ab629d.md` smoke PASS). Data: `qa-4c845f02/overlay-measure-round14.md` (`overlay-measure-round14/regular/`, `/witness/`, `/witness-strict/`). All 39 measurements (23 regular + 8 diagnostic + 8 strict) ran on 8 parallel workers in **78.4 s**. **On-demand this round**: W26+W27 changed gear menu / manage / properties / uninstall confirm / settings etc. → all 23 pairs + 8 Witness pairs re-measured. **Note: this measured `72ab629d` (W26+W27), not the latest W28 (`c5512adf`).**

- **Regular 23 pairs**: **0 passed**; diff **10.26%–85.18%** (median 26.77%, mean 36.45%, R13 37.31); vs R13 **5 improved / 3 worse / 15 flat** (row-by-row on the report table: Properties rail +7.37, Manage submenu +6.99, Gear menu +5.83, Notifications +0.85, Display +0.21 improved; Controller −1.38, Friends −0.10, Quick Settings −0.03 worse; QA summary says 4/2/17, inconsistent with its table — table used here); **comparable 22 pairs (excluding non-same-state #08 Properties)** mean 37.65→**37.09**, median 28.59 (unchanged); **Properties rail 29.89→22.52 (+7.37pp, offset [4,4])**, **Manage submenu 25.28→18.29 (+6.99pp, offset [0,−2])**, **Gear menu 26.56→20.73 (+5.83pp, offset [2,4])** (W26/W27 menu layout change); Notifications 35.40→34.55 (+0.85), Display 22.00→21.79 (+0.21); worse: Controller 15.61→16.99 (−1.38), Friends 34.80→34.90 (−0.10), Quick Settings 34.35→34.37 (−0.03); others: Home 30.42, Detail VVVVVV 83.32/84.15 (controller-focus 85.18), uninstalled detail 67.06, Power 26.77, QAM 34–36.5, Settings 17–25. Current lowest: sort 10.27%, Controller 16.99%, Accessibility 17.17%, Manage 18.29%, Customization 19.40%, Gear menu 20.73%, System 21.71%, Display 21.79%, Properties 22.52%, Keyboard 25.27%, Left menu 25.43%, Power 26.77%.
- **Same-game The Witness group (8 pairs; w08 Power is a mixed state, not a same-state formal judgment)**: **W26/W27 menu/properties gains**: Gear menu 18.75→**11.99** (+6.76), Properties 20.67→**13.54** (+7.13), Manage 16.81→**9.89** (+6.92), uninstall focus 17.78→**10.29** (+7.49); detail three states 12.15–12.17 (−0.11~0.12pp more); w08 26.40 unchanged. **strict 0/±0 8/8 failed** (min **729,219 px / 35.167%** (w05 Properties), R13 897,929 → still ~35× above the 20,736 limit); diagnostic mean **13.57%** (R13 17.15%), range 9.89–26.40%. Same-game vs non-same-game: detail 12.15/12.17/12.17 vs 83.32/85.18/84.15; Gear 11.99 vs 20.73; Manage 9.89 vs 18.29; Properties 13.54 (Witness) vs 22.52 (uninstalled SCREEN PLATFORMER, non-same-state); Power 26.40 vs 26.77.
- **Independent adjudication (`w30-judge.md` 20:39, read-only for R14)**: diagnostic gains do not change same-state eligibility — all the above pairs are formally N/A and no integer-origin diagnostic is ≤20,736; **do not announce 12% as passing and do not mislabel asset differences as product P0**. ① VVVVVV detail three states 83–85% are cross-game asset differences (hero art y76–535: 852,425 strong diff in all three pairs), P0 fix sampling, P2 do not tune visuals; R14 Gear is 84.15 (84.17 was R13); `o-48` is actually Play focus + grey controller, not a controller-focus capture by filename (true white-focus `o-41` is still cross-game; origin m≥17 1,749,842 / 84.387%); ② uninstalled detail P1 re-pair verifiable fields (same app / same focus / real size), P2 adjust style per evidence — do not blame the button from cross-game scores; ③ Library P1 correct sampling (official `o-36` is second-card focus with "Recent"/date band; B is title row/first card; both already six columns, starts ~69/375/680/986/1292/1597, not a five-column leftover), L08 first All Games→Recent→same card/same scroll/same input; ④ Power P1 add comparison (official `o-63` library background/sleep focus 8 rows; B is actually Home/switch-to-desktop 7 rows despite the Witness filename; frame 532×742 vs 502×613), re-capture same base page/same available rows/same safe focus; do not add fake exit/restart permission or confirm power actions; ⑤ same-game Witness P1 logo/activity area, P2 minor materials, P0 qualification (three states differ by only 272 px at ≥17; common (0,902,1920,101) 102,392 strong diff: official friends/played + wishlist bar, B news/achievements; white logo box official (563,205,794,102) vs B (73,271,613,80); L09 first verify publisher-logo anchors/size metadata/asset source/local override — `detail_logo_slot` already supports per-centre anchors, W29 changed the real Hero top cover, do not write a second system or force per-game centring); next-round common P0: QA first locks new package/ELF SHA, same install state/same app asset version, language/system+app scale, focus/input prompts, background page and comparable live data; Witness is only same-game/main focus (keyboard vs controller, 41h vs 37h, friends activity and time differ); if data cannot be frozen as same-state, keep N/A.

| Witness re-capture pair (R14; official ↔ Aurora) | R14 16/±8 diag | R13 | Δ(pp) | strict 0/±0 pixels | strict % | pass? | same-round non-same-game |
| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| w01 Detail · Play (`o-40` ↔ `detail_the-witness_focus-play.png`) | 12.15% | 12.27% | +0.12 | 1,647,019 | 79.428% | ❌ | 83.32% |
| w02 Detail · controller focus (`o-41` ↔ `detail_the-witness_focus-controller.png`) | 12.17% | 12.28% | +0.11 | 1,671,992 | 80.632% | ❌ | 85.18% |
| w03 Detail · gear focus (`o-42` ↔ `detail_the-witness_focus-gear.png`) | 12.17% | 12.28% | +0.11 | 1,671,920 | 80.629% | ❌ | 84.15% |
| w04 Gear menu (`o-44` ↔ `detail_the-witness_context-menu_focus-favorite.png`) | 11.99% | 18.75% | +6.76 | 1,875,428 | 90.443% | ❌ | 20.73% |
| w05 Properties · General (`o-46` ↔ `detail_the-witness_properties-general.png`) | 13.54% | 20.67% | +7.13 | 729,219 | 35.167% | ❌ | — (non-same-state 22.52%) |
| w06 Manage submenu (`o-55` ↔ `detail_the-witness_manage-menu_focus-hide.png`) | 9.89% | 16.81% | +6.92 | 1,708,962 | 82.415% | ❌ | 18.29% |
| w07 Manage · uninstall focus (`o-56` ↔ `detail_the-witness_manage-menu_focus-uninstall.png`) | 10.29% | 17.78% | +7.49 | 1,740,801 | 83.951% | ❌ | — |
| w08 Power menu (`o-63`; mixed state) | 26.40% | 26.40% | 0.00 | 1,842,411 | 88.851% | ❌ | 26.77% |

> The strict 0/±0 gate applies to all 27 items; this round only the 8 Witness re-capture pairs ran the strict gate and 8/8 failed (w08 Power is a mixed state, not a same-state formal judgment; the other 7 same-state pairs also all exceed the threshold), and the other 23 regular pairs are non-/mixed same-state → items without a same-state formal score are recorded as N/A; 16/±8 is diagnostic only and does not sign 1:1. Valid same-state R1 comparisons are only Gear menu / Detail play / Detail gear; Properties/Manage/Power R1 comparisons are mixed-state, not acceptance. **Formal 27 items remain 0/20/1/6; all R14 percentages here are diagnostic, not strict acceptance.**

**Interface checklist (27 items).** The original 28 names listed both "QAM Quick Settings" and "QAM Settings"; they are the same QAM gear page (source `SteamRailTab::Settings` → `Section::System`, page title "Settings"; the spec calls it "Quick Settings"), so they are merged into one item and the other 26 names are unchanged. The "Latest diff% / round" column records each round's current overlay value: this round (R14) carries diagnostic values at tolerance 16 / ±8 px; values not measured in R14 keep prior with a note; "N/A" = not paired / no same-state official image this round; "pass" at ≤1%, and the diff% when >1%. The same-game The Witness group additionally lists strict 0/±0 results (see above).

| # | Interface | Status | Latest diff% / round | Evidence / notes |
| ---: | --- | --- | --- | --- |
| 1 | Top bar | Suspected | 97.98% (R2; R3–R14 not measured) | r1 b-14: search still sits in the right-hand status cluster; the spec puts the search field in the left/centre flexible area (old-pack A-05); R2 diagnostic 97.98% (Lane 08 recompute; no R1 baseline); not measured in R3 (R2 value kept); R4–R8 not measured (R2 value kept); not measured in R4–R14 (R2 value kept; w20-r9-judge: no independent R9–R14 regular pair, band statistics not mixed in) |
| 2 | Bottom bar prompt sets | Suspected | 89.90% (R2; R3–R14 not measured) | r1 saw both sets: Home cards "STEAM 菜单 · 选项 · 选择 · 快捷菜单" and lower tabs "LB/RB 切换标签 · A 选择 · B 返回顶部"; "快捷菜单" vs the spec's "快捷访问" awaits a ruling (old-pack A-05); R2 diagnostic 89.90% (Lane 08 recompute); not measured in R3 (R2 value kept); R4–R8 not measured (R2 value kept); not measured in R4–R14 (R2 value kept; w20-r9-judge: no independent R9–R14 regular pair, band statistics not mixed in) |
| 3 | Home | Suspected | 30.42% (R14 diagnostic) | r1 b-14/15/16 show the new Home ("最近游戏", new cards/news); A-04: Guide+X in Home's left menu → "退出大屏幕模式？", unlike the official spec where B/STEAM closes the menu (r2 direct Guide+X opened the left menu, not OSK); R2 diagnostic 90.26% (R1 92.57%, +2.31pp); R3 diagnostic 66.29% (R2 90.26%, +23.97pp); R8 48.27% (R7 48.27%, 0.00pp); R9 48.27% (R8 48.27%, 0.00pp); R10 48.27% (R9 48.27%, 0.00pp); R11 30.44% (R10 48.27%, +17.83pp; W20/W21 new Home layout, offset [4,0]); R12 30.43% (R11 30.44%, +0.01pp); R13 30.42% (R12 30.43%, +0.01pp); R14 30.42% (R13 30.42%, 0.00pp) |
| 4 | Left main menu | Pending | 25.43% (R14 diagnostic) | r1 c-05: 8 items in spec order, no avatar header and no bottom exit row; R2 measured 51.34% (R1 60.82%, +9.48pp); R3 diagnostic 31.21% (R2 51.34%, +20.13pp); R8 25.44% (R7 25.44%, 0.00pp); R9 25.43% (R8 25.44%, 0.00pp); R10 25.44% (R9 25.43%, 0.00pp); R11 25.44% (R10 25.44%, 0.00pp); R12 25.44% (R11 25.44%, 0.00pp); R13 25.44% (R12 25.44%, −0.01pp); R14 25.43% (R13 25.44%, +0.01pp) |
| 5 | Left-menu running-game second level | Pending | N/A (R2–R14 not paired) | Merged in W04-03/W05; r1/r2 never entered a running game, not photographed; R2–R9 not paired (N/A). **w21-readme-gap2 (17:34)**: official has an equivalent AppRunningControls (so not "no official counterpart"); Aurora implements it (real RunningGame rows/actions from the playing state), but 1b57c202/R9 never ran a game and has no on-device capture → still N/A; awaits QA capture of both sides at the same focus in an allowed running-game scenario; still not paired in R10; still not paired in R11; still not paired in R12; still not paired in R13; still not paired in R14 |
| 6 | QAM Quick Settings | Suspected | 34.37% (R14 diagnostic) | c-01 seen (rail on the left, no ×, title "设置"); title should be "快速设置"; A-02 clipped "刷新设备" and A-03 "单应用音量" row were seen only on 31133c11, not on 5c163ab5 (awaiting ruling); R2 diagnostic 45.43% (R1 63.30%, +17.87pp); R3 diagnostic 41.15% (R2 45.43%, +4.28pp); R8 44.51% (R7 43.74%, −0.78pp, slightly worse); R9 37.71% (R8 44.51%, +6.80pp); R10 36.75% (R9 37.71%, +0.96pp); R11 36.73% (R10 36.75%, +0.02pp); R12 36.81% (R11 36.73%, −0.08pp); R13 34.35% (R12 36.81%, +2.46pp; W25 QAM status-row change, offset [0,4]); R14 34.37% (R13 34.35%, −0.03pp) |
| 7 | QAM Notifications | Pending | 34.55% (R14 diagnostic) | r2-02 seen (0 unread, three switches, notification list); R2 diagnostic 42.34% (R1 64.47%, +22.12pp); R3 diagnostic 40.13% (R2 42.34%, +2.21pp); R8 41.82% (R7 42.74%, +0.92pp); R9 35.11% (R8 41.82%, +6.71pp); R10 35.12% (R9 35.11%, −0.01pp); R11 35.15% (R10 35.12%, −0.03pp); R12 35.40% (R11 35.15%, −0.25pp); R13 35.40% (R12 35.40%, 0.00pp); R14 34.55% (R13 35.40%, +0.85pp) |
| 8 | QAM Friends | Pending | 34.90% (R14 diagnostic) | r2-03 seen (friends list); R2 diagnostic 43.14% (R1 64.44%, +21.30pp); R3 diagnostic 40.74% (R2 43.14%, +2.40pp); R8 42.21% (R7 43.29%, +1.07pp); R9 35.78% (R8 42.21%, +6.43pp); R10 35.57% (R9 35.78%, +0.21pp); R11 35.45% (R10 35.57%, +0.11pp); R12 34.93% (R11 35.45%, +0.52pp); R13 34.80% (R12 34.93%, +0.13pp); R14 34.90% (R13 34.80%, −0.10pp) |
| 9 | QAM Performance | Pending | 36.45% (R14 diagnostic) | c-02 seen; the top LSFG-VK card is clipped by the top edge (recorded for review); R2 diagnostic 49.13% (R1 62.39%, +13.26pp); R3 diagnostic 46.44% (R2 49.13%, +2.68pp); R8 48.26% (R7 47.59%, −0.67pp, slightly worse); R9 41.66% (R8 48.26%, +6.60pp); R10 36.40% (R9 41.66%, +5.25pp); R11 36.39% (R10 36.40%, +0.01pp); R12 36.45% (R11 36.39%, −0.06pp); R13 36.45% (R12 36.45%, 0.00pp); R14 36.45% (R13 36.45%, 0.00pp) |
| 10 | QAM Help | Suspected | 36.43% (R14 diagnostic) | c-03 seen; title "客服" vs the spec's "帮助" (old-pack A-06); R2 diagnostic 43.09% (R1 63.85%, +20.76pp); R3 diagnostic 41.19% (R2 43.09%, +1.89pp); R8 43.15% (R7 43.73%, +0.58pp); R9 36.40% (R8 43.15%, +6.75pp); R10 36.40% (R9 36.40%, 0.00pp); R11 36.43% (R10 36.40%, −0.03pp); R12 36.43% (R11 36.43%, 0.00pp); R13 36.43% (R12 36.43%, 0.00pp); R14 36.43% (R13 36.43%, 0.00pp) |
| 11 | QAM Decky | Pending | N/A (R2; R3–R14 not measured) | c-04 seen (Decky Loader v3.3.1 etc.); R2 not paired (N/A — official has no counterpart; product trade-off); R3–R9 not measured / no counterpart (N/A kept). **w21-readme-gap1 (17:32)**: official stock rail has only 6 icons (Notifications/Friends/Quick Settings/Performance/Media/Help) and no Decky counterpart (o-71 media is not Decky) → official 1:1 is N/A; Aurora extension tested separately; R9 already has an Aurora Decky native-page capture (`qam_decky_focus-rail-plug.png`); W21 only adjusts native hierarchy (Loader version demoted, real counts wrapped) → re-capture on the new package (no plugin load / no service refresh); not measured in R10 / no counterpart (N/A kept); not measured in R11 / no counterpart (N/A kept); not measured in R12 / no counterpart (N/A kept); not measured in R13 / no counterpart (N/A kept); not measured in R14 / no counterpart (N/A kept) |
| 12 | Game library | Pending | 65.25% (R14 diagnostic) | Implemented; R2 measured 69.01% (R1 73.42%, +4.41pp); R3 diagnostic 65.12% (R2 69.01%, +3.89pp); R8 65.12% (R7 65.12%, 0.00pp); R9 65.25% (R8 65.12%, up 0.13pp, slightly worse); R10 65.25% (R9 65.25%, 0.00pp); R11 65.25% (R10 65.25%, 0.00pp); R12 65.25% (R11 65.25%, 0.00pp); R13 65.25% (R12 65.25%, 0.00pp); R14 65.25% (R13 65.25%, 0.00pp) |
| 13 | Game detail | Pending | 83.32% (R14 diagnostic, VVVVVV non-same-game); same-game The Witness 12.15% (strict fail, see below) | b-17 / r2-13 seen (Play, cloud, playtime, achievements, tabs); R2 measured 92.20% (Aurora first card VVVVVV; different game from R1's The Witness, not comparable; detail-gear 92.54% also not comparable); R3 measured 91.69% (R2 92.20%, +0.51pp; VVVVVV vs official The Witness, different game, not comparable); R3 new pairs: uninstalled detail 88.97%, detail controller-focus 91.88% (both different game, not comparable); detail-gear 91.75% (+0.79pp) also not comparable; R8 91.69% (R7 91.69%, 0.00pp; VVVVVV vs official The Witness, different game, not comparable); detail-gear 91.75% (R7 91.75%, 0.00pp), uninstalled detail 88.97% (0.00pp), detail controller-focus 91.88% (0.00pp) also not comparable; R9 regular non-same-game 90.42% (R8 91.69%, +1.27pp; controller-focus 92.18%, uninstalled 90.22%, gear-focus 91.91%); R9 same-game The Witness: play 73.49%, controller 74.99%, gear 74.97% (16/±8 diagnostic), strict 0/±0 90.946%/92.049%/92.008% all failed → same-game real values 73–75%; non-same-game 90–92% no longer a same-state baseline (see table above); w20-r9-judge: regular #23 official o-48 is actually play focus, cannot be subtracted against o-41 controller focus; same-game may still differ in input hints/play data/activity areas; R10 regular non-same-game 90.60% (R9 90.42%, −0.18pp slightly worse; controller-focus 92.32%, uninstalled 90.35%, gear-focus 92.06%); R10 same-game The Witness: play 73.60%, controller 75.06%, gear 75.06% (16/±8 diagnostic), strict 0/±0 90.932%/92.034%/92.013% all failed (w08 mixed state; valid R1 same-state comparisons only Gear / play / gear); R11 regular non-same-game 90.53% (R10 90.60%, +0.07pp; controller-focus 92.30%, uninstalled 90.36%, gear-focus 92.03%); R11 same-game The Witness: play 73.52%, controller 75.04%, gear 75.02% (16/±8 diagnostic), strict 0/±0 90.867%/92.013%/91.972% all failed (w08 mixed state; valid R1 same-state comparisons only Gear / play / gear); R12 regular non-same-game 83.33% (R11 90.53%, +7.20pp; controller-focus 85.19%, uninstalled 67.07%, gear-focus 84.17%); **R12 same-game The Witness: play 12.26%, controller 12.28%, gear 12.28% (R11 73.52/75.04/75.02, +61~63pp; offset [0,0])**, strict 0/±0 79.432%/80.636%/80.632% still failed (W24 detail hero rework, biggest single improvement since R1; w08 mixed state; valid R1 same-state comparisons only Gear / play / gear); R13 regular non-same-game 83.33% (R12 83.33%, 0.00pp; controller-focus 85.19%, uninstalled 67.07%, gear-focus 84.17%); R13 same-game The Witness: play 12.27%, controller 12.28%, gear 12.28% (same as R12; 16/±8 diagnostic), strict 0/±0 79.432%/80.636%/80.633% still failed (w08 mixed state; valid R1 same-state comparisons only Gear / play / gear); R14 regular non-same-game 83.32% (R13 83.33%, +0.02pp; controller-focus 85.18%, uninstalled 67.06%, gear-focus 84.15%); R14 same-game The Witness: play 12.15%, controller 12.17%, gear 12.17% (R13 12.27/12.28/12.28, +0.11~0.12pp), strict 0/±0 79.428%/80.632%/80.629% still failed (w08 mixed state; valid R1 same-state comparisons only Gear / play / gear) |
| 14 | Gear context menu | Pending | 20.73% (R14 diagnostic) | r2-15 seen (add to favourites / add to collection / manage / properties…); R2 diagnostic 39.51% (R1 65.79%, +26.28pp); R3 diagnostic 38.97% (R2 39.51%, +0.54pp); Manage submenu R3 48.27% (R2 48.82%, +0.55pp); R8 30.57% (R7 38.98%, +8.40pp; W16 five-row menu); Manage submenu R8 34.69% (R7 50.04%, +15.34pp); R9 28.99% (R8 30.57%, +1.59pp); same-game The Witness 19.13% (strict 0/±0 91.323% failed; valid same-state R1 comparison 65.79→19.13); Manage submenu R9 27.42% (R8 34.69%, +7.27pp; same-game 18.16%, R1 comparison mixed-state, not acceptance); R10 26.53% (R9 28.99%, +2.46pp); same-game The Witness 18.70% (strict 0/±0 91.344% failed; valid same-state R1 comparison 65.79→18.70); Manage submenu R10 25.34% (R9 27.42%, +2.08pp; same-game 17.12%, R1 comparison mixed-state, not acceptance); R11 26.48% (R10 26.53%, +0.05pp); same-game The Witness 18.80% (strict 0/±0 91.380% failed; valid same-state R1 comparison 65.79→18.80); Manage submenu R11 25.28% (R10 25.34%, +0.06pp; same-game 17.06%, R1 comparison mixed-state, not acceptance); R12 26.56% (R11 26.48%, −0.08pp); same-game The Witness 18.75% (strict 0/±0 91.338% failed); Manage submenu R12 25.28% (R11 25.28%, 0.00pp; same-game 16.81%, R1 comparison mixed-state, not acceptance); R13 26.56% (R12 26.56%, 0.00pp); same-game The Witness 18.75% (strict 0/±0 91.338% failed); Manage submenu R13 25.28% (R12 25.28%, 0.00pp; same-game 16.81%, R1 comparison mixed-state, not acceptance); R14 20.73% (R13 26.56%, +5.83pp; offset [2,4], W26/W27 menu layout change); same-game The Witness 11.99% (R13 18.75%, +6.76pp; strict 0/±0 90.443% failed); Manage submenu R14 18.29% (R13 25.28%, +6.99pp; same-game 9.89%, R1 comparison mixed-state, not acceptance) |
| 15 | Properties left rail | Pending | 22.52% (R14 diagnostic, uninstalled SCREEN PLATFORMER, non-same-state, not comparable) | Merged in W04-05/W05; R2 measured (General) 31.43% (R1 31.48%, +0.06pp, almost unchanged); R3 31.43% (R2 31.43%, +0.00pp, flat, still almost unchanged); R8 20.61% (R7 21.91%, +1.30pp); R9 20.60% (R8 20.61%, 0.00pp); same-game The Witness 20.68% (strict 0/±0 43.288% failed; w20-r9-judge: R1 comparison mixed-state, not acceptance); R10 20.60% (R9 20.60%, 0.00pp); same-game The Witness 20.60% (strict 0/±0 43.301% failed; R1 comparison mixed-state, not acceptance); **R11 #08 input changed: W20/W21 uninstall now opens a confirm dialog → no VVVVVV properties capture; uses uninstalled SCREEN PLATFORMER properties (29.89%, not comparable to R10 20.60%) → non-same-state, reference only**; same-game The Witness Properties 20.60% (strict 0/±0 43.301% failed); R12 29.89% (R11 29.89%, 0.00pp; input same as R11, uninstalled SCREEN PLATFORMER non-same-state reference only); same-game The Witness Properties 20.67% (strict 0/±0 43.303% failed; R1 comparison mixed-state, not acceptance); R13 29.89% (R12 29.89%, 0.00pp; input same as R11/R12, uninstalled SCREEN PLATFORMER non-same-state reference only); same-game The Witness Properties 20.67% (strict 0/±0 43.303% failed; R1 comparison mixed-state, not acceptance); R14 22.52% (R13 29.89%, +7.37pp; offset [4,4]; input still uninstalled SCREEN PLATFORMER, non-same-state reference only); same-game The Witness Properties 13.54% (R13 20.67%, +7.13pp; strict 0/±0 35.167% failed) |
| 16 | Power menu | Suspected | 26.77% (R14 diagnostic) | r2-10 shows six rows (Sleep / Shut Down / Restart / Switch to Desktop / Change Account / Restart Steam greyed out); in an Odin session (`AURORA_ODIN_SESSION=1`) the code hides "Exit Big Picture Mode", while the spec shows it in non-Gamescope sessions; awaiting ruling; nothing was confirmed; R2 diagnostic 53.60% (R1 63.43%, +9.83pp); R3 diagnostic 45.22% (R2 53.60%, +8.38pp); R8 29.36% (R7 48.90%, +19.55pp; W16 seven rows, adds Cancel); R9 26.78% (R8 29.36%, +2.58pp); same-game The Witness 26.40% (strict 0/±0 88.851% failed; w08 mixed state, not same-state); R10 26.77% (R9 26.78%, +0.01pp); same-game The Witness 26.40% (strict 0/±0 88.851% failed; w08 mixed state, not same-state); R11 26.77% (R10 26.77%, 0.00pp); same-game Witness Power 27.55% (r2 includes a cloud-sync error toast, not comparable; w08 mixed state); regular pair 26.77% is authoritative; R12 26.77% (R11 26.77%, 0.00pp); same-game Witness Power 26.40% (no cloud error toast in R12; strict 0/±0 88.851% failed; w08 mixed state); regular pair 26.77% is authoritative; R13 26.77% (R12 26.77%, 0.00pp); same-game Witness Power 26.40% (strict 0/±0 88.851% failed; w08 mixed state); regular pair 26.77% is authoritative; R14 26.77% (R13 26.77%, 0.00pp); same-game Witness Power 26.40% (strict 0/±0 88.851% failed; w08 mixed state); regular pair 26.77% is authoritative |
| 17 | Exit confirmation | Pending | N/A (R2–R14 not paired) | Implemented (W05 ConfirmLeave/ConfirmSystem tests); 31133c11 once showed the "退出大屏幕模式？" confirmation; not photographed in r1/r2; R2–R9 not paired (N/A). **w21-readme-gap1 (17:32)**: official does have `o-64` red "Exit" row + `o-65` "Exit" confirm (exits Steam sign-in / re-auth needed; not exit big-picture/desktop); Aurora 1b57c202 power menu has 7 rows and no separate "Exit" row; however current `steam_ui/modals.rs` "Switch Account" → `View::ConfirmSignOut` already provides a guarded sign-out confirm entry → **not "official has none" and not N/A (no official counterpart)**; the official separate Exit-row same-state capture is still missing, and must not duplicate the same action as Switch Account → still N/A; QA may only open Switch Account up to the confirm and cancel (no account change/sign-out); still not paired in R10; still not paired in R11; still not paired in R12; still not paired in R13; still not paired in R14 |
| 18 | Uninstall confirmation | Pending | N/A (R2–R14 not paired; Aurora dialog captured) | Implemented in W05 (shared 660px shell, cancel first); not photographed; R2–R9 not paired (N/A; official o-57, Aurora has no matching confirm modal). **w21-review/w21b (17:30/17:42)**: old on-device run went Uninstall→Properties; W20 fixes the entry, and the candidate awaits new-package QA safe open/cancel check only; official o-57 defaults to Uninstall while Aurora defaults to Cancel — a safety difference, not to be changed for pixels. **R11 new evidence (18:17 smoke): uninstall confirmation dialog appears for the first time** (Manage→Uninstall→Enter → "要卸载 VVVVVV 吗？" focus Cancel; buttons Cancel/Uninstall; `detail_vvvvvv_uninstall-confirm_focus-cancel.png`; Esc closes, not uninstalled) → Aurora capture now exists; formal pairing with official o-57 / strict gate still pending; W24 uninstall confirmation dialog restyled (714,778→349,609 B); R12 still not formally paired with official o-57; R13 still awaits formal pairing with official o-57; R14 still not formally paired with official o-57 |
| 19 | Handoff modal | Pending | N/A (R2–R14 not paired) | Implemented in W05 (native consent, two buttons; **note: 660 is the whole card width, not 660 per button**); not photographed; R2–R9 not paired (N/A). **w21-readme-gap2 (17:34)**: Aurora's single "open official Steam client?" confirmation exists (`steam_handoffs`/`steam_handoff_notice` → `modals.rs::draw_handoff_modal`; Consent gates focus/single request); official Steam's native "Starting launch" page is not a same-state reference; no real handoff request capture yet, off-screen validation is not an on-device score → still N/A; still not paired in R10; still not paired in R11; still not paired in R12; still not paired in R13; still not paired in R14 |
| 20 | PIN modal | Pending | N/A (R2–R14 not paired) | Implemented (`pin_modal.rs`, PIN gate for desktop switch/family); R2–R9 not paired (N/A). **w21-readme-gap2 (17:34)**: 1b57c202 Odin has an Aurora capture (Settings→Security→"Set Family PIN", key 1 focus, no input/save; `pin-modal_set-family-pin_focus-key1.png`), but no official same-state (Family View settings) → formal N/A; official lock-screen PIN differs from Aurora family PIN — do not set PIN/test bypass; old copy "to unlock"/"saved" to be corrected by the W21 patch (auth/storage unchanged); still not paired in R10; still not paired in R11; still not paired in R12; still not paired in R13; still not paired in R14 |
| 21 | Settings · General | Pending | N/A (R2–R14 not paired) | r2-04 seen (9 rail entries on the first screen, interface size 130% dropdown etc.); R2–R9 not paired (N/A). **w21-readme-gap1 (17:32)**: official `o-76` first screen is titled "System" and the System→Accessibility first screen has no separate "General"; `o-82` tail shows "Security" plus one clipped row below (the old index "only 11 items / no Security" is incomplete); spec 365–375 lists `#Settings_Page_General`; current Aurora `steam_ui/settings_pages.rs:43–46,79` has tail `Live(host::GENERAL)` (after CAPTURED_PREFIX) → **tail reachability + official same-state both await QA; formal capture N/A for now, not permanently N/A, no duplicate page**; still not paired in R10; still not paired in R11; still not paired in R12; still not paired in R13; still not paired in R14 |
| 22 | Settings · System | Pending | 21.71% (R14 diagnostic) | r2-05 seen (battery, Wi-Fi, version `5c163ab571cb`); R2 diagnostic 27.61% (R1 42.01%, +14.40pp); R3 diagnostic 25.41% (R2 27.61%, +2.20pp); R8 24.31% (R7 24.24%, −0.07pp); R9 24.31% (R8 24.31%, 0.00pp); R10 22.78% (R9 24.31%, +1.53pp); R11 22.75% (R10 22.78%, +0.03pp); R12 21.71% (R11 22.75%, +1.05pp); R13 21.71% (R12 21.71%, 0.00pp); R14 21.71% (R13 21.71%, 0.00pp) |
| 23 | Settings · Display | Pending | 21.79% (R14 diagnostic) | r2-06 seen (6 swatches, refresh target 120 Hz, vivid gamut preset, colour vividness); R2 diagnostic 30.61% (R1 45.02%, +14.41pp); R3 diagnostic 28.90% (R2 30.61%, +1.71pp); R8 28.81% (R7 29.95%, +1.14pp); R9 24.91% (R8 28.81%, +3.90pp); R10 22.09% (R9 24.91%, +2.82pp); R11 22.31% (R10 22.09%, −0.22pp); R12 22.00% (R11 22.31%, +0.31pp); R13 22.00% (R12 22.00%, 0.00pp); R14 21.79% (R13 22.00%, +0.21pp) |
| 24 | Settings · other categories | Not done | Controller 16.99%, Keyboard 25.27%, Customization 19.40%, Accessibility 17.17% (R14 diagnostic, partial) | Controller, Keyboard, Customization, Downloads, Storage, Library, Account, In Game, Compatibility and Game Recording exist; **official category status (w21b-review 17:42; corrected by w22-readme-gap3 17:56)**: Friends & Chat, Home and Interface are **partially available**; **Cloud = partially available (read-only local preference)**; **Family = partially available (read-only; W28 landed `c5512adf`: `settings/family_readout.rs`; shows only verified FamilyGroups receipts from this authorized session — group name, own identity, member count and adult/child roles, shared-game total and at most 16 real title/copy rows, all `Row::Info`, no refresh/invite/remove/auth, no network calls; revoked on disconnect/account switch/state change/120 s staleness; no same-state official Family page was ever captured → cannot sign 1:1)**; Remote Play, Music, Broadcast and Voice — **4 items not yet covered / not implemented** (`settings_pages.rs` all `Unavailable`; w29-readme-gap5 (20:23) recheck: all four remain unimplemented, no product patch — the nearest local soundtrack browser, community broadcast viewing/local recording and PipeWire capture device are not the corresponding Steam settings; w28-readme-family (19:54): W28 `settings/family_readout.rs` read-only Family page); no same-state official captures exist for the six target pages (spec 389–402 lists six labels; a first screen cannot prove official absence; o76–o82 fragments do not include these four pages) → strict 1:1 N/A, #24 still Not done; w23-readme-gap4 recheck (18:07, then scope): the remaining five categories were still unimplemented, no product patch; after W28 Family has landed read-only and the remaining four are unimplemented; R2 measured only 3 categories: Controller 21.97%, Keyboard 28.69%, Customization 21.01% (all >1%, still failing); R3 measured 4 categories: Controller 21.03% (+0.94pp), Keyboard 27.69% (+1.00pp), Customization 20.79% (+0.22pp), Accessibility 20.12% (new pair, best settings page); all >1%, still failing; R8 4 categories: Controller 22.25% (R7 22.29%, +0.04pp), Keyboard 27.50% (R7 27.42%, −0.08pp), Customization 21.73% (R7 22.15%, +0.42pp), Accessibility 18.62% (R7 19.48%, +0.86pp, new settings low); all >1%, still failing; R9 4 categories: Controller 19.56% (R8 22.25%, +2.69pp), Keyboard 27.49% (R8 27.50%, +0.01pp), Customization 21.73% (R8 21.73%, 0.00pp), Accessibility 18.64% (R8 18.62%, −0.02pp); all >1%, still failing; R10 4 categories: Controller 17.09% (R9 19.56%, +2.47pp), Keyboard 25.34% (R9 27.49%, +2.15pp), Customization 19.38% (R9 21.73%, +2.35pp), Accessibility 17.22% (R9 18.64%, +1.42pp); all >1%, still failing; R11 4 categories: Controller 15.70% (R10 17.09%, +1.38pp), Keyboard 25.35% (R10 25.34%, −0.01pp), Customization 19.38% (R10 19.38%, 0.00pp), Accessibility 17.26% (R10 17.22%, −0.04pp); all >1%, still failing; R12 4 categories: Controller 15.61% (R11 15.70%, +0.09pp), Keyboard 25.22% (R11 25.35%, +0.13pp), Customization 19.40% (R11 19.38%, −0.02pp), Accessibility 17.17% (R11 17.26%, +0.09pp); all >1%, still failing; R13 4 categories: Controller 15.61% (R12 15.61%, 0.00pp), Keyboard 25.27% (R12 25.22%, −0.05pp), Customization 19.40% (R12 19.40%, 0.00pp), Accessibility 17.17% (R12 17.17%, 0.00pp); all >1%, still failing; R14 4 categories: Controller 16.99% (R13 15.61%, −1.38pp, W26/W27 settings change regression), Keyboard 25.27% (R13 25.27%, 0.00pp), Customization 19.40% (R13 19.40%, 0.00pp), Accessibility 17.17% (R13 17.17%, 0.00pp); all >1%, still failing |
| 25 | Controller layout page | Pending | N/A (R2–R14 not paired) | Merged in W04-05/W05; R2–R9 not paired (N/A). **w21-readme-gap2 (17:34)**: 1b57c202 has an Aurora capture (VVVVVV Detail→controller icon→"Controller Layout (vvvvvv)" overview, focus "Current Layout: Automatic (default)", `controller-layout_vvvvvv_focus-current-layout.png`); official has a ControllerConfigurator but lacks a same-title/same-focus official reference (`o-49` is "Starting launch…", not layout; `o-79` is Controller settings) → formal N/A; needs a real official reference; still not paired in R10; still not paired in R11; still not paired in R12; still not paired in R13; still not paired in R14 |
| 26 | OSK virtual keyboard | Pending | N/A (R2–R14 not paired) | Merged in W03-05/W05; not photographed in r1/r2; R2–R9 not paired (N/A). **w21-readme-gap2 (17:34)**: 1b57c202 has Aurora captures (Library→Y→OSK empty/pinyin; typed `nihao` etc.; `osk_library-search_*`); official virtual keyboard exists but `o-84`/`o-85` (identical SHA) only show search-box focus and lack a same-state capture (`o-80` is keyboard settings) → formal N/A; the next candidate must input via on-screen key caps (not uinput direct insertion) to obtain a same-state capture; still not paired in R10; still not paired in R11; still not paired in R12; still not paired in R13; still not paired in R14 |
| 27 | Library sort menu (☰) | Pending | 10.27% (R14 diagnostic, current best) | Implemented in `steam_ui/library.rs` (Sort by, six `LibrarySortMode` values); R2 measured 44.64% (R1 73.20% was a non-matching state; the new popup now appears, so the gain includes going from absent to present; still >1%); R3 measured 10.21% (R2 44.64%, +34.44pp; offset [1,−1], current best, still ~10pp from ≤1%); R8 10.21% (R7 10.21%, 0.00pp; still best, still ~10pp from ≤1%); R9 10.31% (R8 10.21%, −0.10pp; still best, still ~10pp from ≤1%); R10 10.30% (R9 10.31%, 0.00pp; still best, still ~10pp from ≤1%); R11 10.26% (R10 10.30%, +0.04pp; still best, still ~10pp from ≤1%); R12 10.27% (R11 10.26%, 0.00pp; still best, still ~10pp from ≤1%); R13 10.26% (R12 10.27%, 0.00pp; still best, still ~10pp from ≤1%); R14 10.27% (R13 10.26%, 0.00pp; still best, still ~10pp from ≤1%) |

**Suspected observations (awaiting ruling; includes cross-interface/startup items, not counted in the 27)**

- **A-02** QAM Settings "刷新设备" first row half-clipped: seen only on 31133c11 (`b-06-qam.png`), not on the old pack; not seen on 5c163ab5 `c-01` (Bluetooth first row complete). Ruling needed: fixed by W05?
- **A-03** extra "单应用音量 · pw-play 100%" row: seen only on 31133c11; not seen on 5c163ab5 `c-01`. Ruling needed: old-pack misread or a new row?
- **A-04** Guide+X in Home's left menu → "退出大屏幕模式？" (not OSK), same on the A baseline; the official spec closes the left menu with B/STEAM. In r2 direct Guide+X on Home opened the left menu, not OSK; awaiting ruling.
- **OBS-001** after returning to A, DSI-1 `Atomic commit failed: EBUSY` + `Page-flip failed`: once on 31133c11 at the switch-back moment (04:24:26); not reproduced on 5c163ab5 r1/r2, verify-A normal, no recurrence. Suspected transient; keep watching.
- **CM TlsFailure**: 5c163ab5 r1 first start had 4×5001 ms TlsFailure → connection error page → retry signed in; the same candidate in r2 did not reproduce it (TlsWebSocket Complete 733 ms). Suspected transient; keep watching.

**Rules**

- A replication is approved only by checking **official reference images** one-by-one against every interface; an official reference image must be a **1920x1080 zh-CN screenshot captured on the handheld while switched to the official Steam client (`gamescope-session-plus@steam`)** (same device, same language, direct overlay); **online material is interim reference only**; old-pack photos, spec excerpts, unit tests and CI are leads only.
- Use **real Odin 3 screenshots**, one for every interface (all 27 items photographed individually; no photo, no Done).
- **Product trade-off**: where the official UI has no counterpart (Decky, custom themes, etc.), follow the principle **"design in the same style as official Steam"** and document it (do not keep Aurora's legacy design).
- **Pass criterion = the official reference image and the Odin 3 real screenshot for the same interface are overlaid and the screen difference is ≤1%**; >1% counts as failed/suspected, with the diff% and main difference areas recorded.
- **Every interface keeps iterating**: one round is never the end. Each round Dot overlays the official reference image and the Odin 3 real screenshot for every interface and reports the diff%; any interface not at ≤1% enters the next iteration (proposal / front-end design / code → new screenshot → new overlay) until it passes.
- **Dot is responsible for checking, proposing solutions, front-end design and writing code**; QA only takes Odin 3 on-device screenshots and files evidence per interface.
- **Update this table every round**: update it by round and increment the round number (currently Round 14), append a row and refresh each interface's "Latest diff% / round"; an interface that was not re-photographed keeps its previous verdict and is not promoted from an old photo. R14 values are diagnostic values at tolerance 16 / ±8 px (values not measured in R14 keep prior with a note); the same-game The Witness group also has strict 0/±0 results (see above); the Status column is unchanged (formally still 0 Done); also refresh the top "Development preview" timestamp (UTC aligned with Beijing time).
- **Retest on demand (from 2026-12-20 16:50)**: features measured in R2 and **not changed** in later rounds need not be re-measured (unless there is a code change); unchanged items keep their old values with a note (e.g. Top bar / Bottom bar keep R2 values 97.98/89.90, not measured in R3–R14; this also applies to work measured before this handover). Only items with code changes (W16 chrome top/bottom bar, Home, QAM, settings, detail, etc.) are re-measured; the idle list only covers the 8 never-paired items (A) or "changed but not re-measured" items.

Evidence: W05 merge content, the [feature ledger](docs/odin3-features.zh-CN.md), and QA files `ab-31133c11-audit.md`, `ab-smoke-5c163ab5.md`, `ab-smoke-5c163ab5-r2.md`, `oldpack-audit-summary.md` under `target/odin-dev/r5-logs/takeover-20261220/qa-4c845f02/` (local evidence, not committed). Official Steam client captures: `qa-4c845f02/official-steam-shots-1248/` (82 images); README gap reviews: `w21-readme-gap1.md`, `w21-readme-gap2.md` (17:32/17:34); Round 14 measurement: `qa-4c845f02/overlay-measure-round14.md` (`overlay-measure-round14/regular/`, `/witness/`, `/witness-strict/`; see also `ab-smoke-72ab629d.md`, `full-ui-capture-72ab629d-2024/`); Round 13: `qa-4c845f02/overlay-measure-round13.md` (`overlay-measure-round13/regular/`, `/witness/`, `/witness-strict/`; see also `full-ui-capture-621e6106-1953/`); Round 12: `qa-4c845f02/overlay-measure-round12.md` (`overlay-measure-round12/regular/`, `/witness/`, `/witness-strict/`; see also `ab-smoke-937fdf87.md`, `full-ui-capture-937fdf87-1921/`); Round 11: `qa-4c845f02/overlay-measure-round11.md` (`overlay-measure-round11/regular/`, `/witness/`, `/witness-strict/`; see also `ab-smoke-17154481.md`, `full-ui-capture-17154481-1817/`); Round 10: `qa-4c845f02/overlay-measure-round10.md` (`overlay-measure-round10/regular/`, `/witness/`, `/witness-strict/`; see also `ab-smoke-b0b93304.md`, `full-ui-capture-b0b93304-1745/`); Round 9: `qa-4c845f02/overlay-measure-round9.md` (`overlay-measure-round9/regular/`, `/witness/`, `/witness-strict/`; see also `ab-smoke-7a68189d.md`, `full-ui-capture-7a68189d-1708/`); Round 8: `qa-4c845f02/overlay-measure-round8.md` (`overlay-measure-round8/`); Rounds 4–7: `qa-4c845f02/overlay-measure-round4.md` … `overlay-measure-round7.md` (each in `overlay-measure-round4/` … `overlay-measure-round7/`); Round 3: `qa-4c845f02/overlay-measure-round3.md` (`overlay-measure-round3/`); Round 2: `qa-4c845f02/overlay-measure-round2.md` (`overlay-measure-round2/`); Round 1: `qa-4c845f02/overlay-measure-round1.md`; overlay tool and first dry-run: `overlay-diff-round1.md`.

## Module status

The [development branch](https://github.com/54pkp/Aurora-ARM64/tree/codex/linux-arm64) targets Odin 3. The detailed test notes linked below are in Simplified Chinese.

| Module | Current evidence | Next check |
| --- | --- | --- |
| [Builds and sessions](docs/odin3-wayland.zh-CN.md) | Cold boot entered Chinese Aurora on the 120 Hz internal panel using stock Sway. A previous session change caused a black screen and display timeouts. | Recheck session switching, rollback and logout |
| [Direct scanout](docs/odin3-compositors.zh-CN.md#odin-3-首轮内屏实测) | In a Sway Vulkan hardware rotation test, the panel scanned out 149/149 frames directly before the menu opened, 0/105 while open and 213/213 after closing. | Repeat on KWin and compare game frame times and power on the physical display |
| [Auto HDR and frame generation](docs/odin3-hdr.zh-CN.md) | Both Sway Vulkan and KWin advertised PQ input on virtual outputs. The plugin menu returned focus with LSFG and SGSR enabled together. | Verify panel color, generated frames and direct scanout in the same run |
| [Accounts and language](docs/odin3-keyboard-research.zh-CN.md) | QR sign-in worked on an earlier build. In library search, offline Pinyin returned 你好 for `nihao`, paged in both directions and cancelled an unfinished syllable without losing committed text. | Test saved sign-in after a delayed network connection and text entry in games |
| [Library and storage](docs/odin3-library.zh-CN.md) | Round 2 verified full free-space display (`B03`: `145.7 GB` SD / `47.2 GB` internal), internal Btrfs library selection (`I02`), and soundtrack `steamapps/music` separation (`L12`: SD `108 games · 1 soundtrack`, Installed `121`, `Devotion - Original Soundtracks` detail shows `Browse files` with real music path). | Verify live cross-drive game move and download queue cancel/resume |
| [Launching games](docs/odin3-launch-check.zh-CN.md) | Round 2 verified `VVVVVV` (SD, FEX native Wayland `E02`/`E03`) and `TUNIC` (internal, Proton 11.0 CachyOS ARM64 + FEX, zero official Steam) reaching interactive title screens and returning cleanly with zero residual processes; Per-Game Compatibility UI lists Proton 10/11/ARM64 + live Wine Cellar `GE-Proton11-7-aarch64`. | Fix `TUNIC` post-exit window-verification toast and verify real-game direct scanout |
| [Official Steam handoff](crates/client/src/launch/steam_watch.rs) | Round 2 verified the handoff modal discloses Steam window and cloud sync with default Cancel and single-use scope (`D02`). Reconnect stale-exit invalidation (`D07`) is integrated. | Verify `D07` exit guard and (after explicit confirmation) `D05` `Toukiden 2` |
| [Windows game components](crates/steamclient/src/lib.rs) | Aurora’s 32-bit and 64-bit Windows components each passed 33 offline tests on a previous revision. The ARM64 release omits both DLLs. An [offline verifier](tools/odin3-guest-pair.py) now checks paired files against build records. | Check host compatibility and per-game selection before testing under Proton |
| [Controllers and input](docs/odin3-pad-progress.zh-CN.md) | Round 2 verified Chinese localization for standard bundled controller templates (`F02`) and read-only InputPlumber gyro diagnostics (`F04`: `Virtual target (Xbox 360) has no motion sensor · Active target: deck-uhid, xb360`), alongside gamepad input in `VVVVVV` and `TUNIC`. | Test hotplug, remapping, touch, vibration and focus return |
| [System controls and suspend](docs/odin3-resume.zh-CN.md) | Round 2 verified `Mode · Odin 3 Game Mode` (`H09`), System Power menu (`P04`), QAM audio/volume controls, and QAM Performance & Display status (`0.8 W`, CPU/GPU thermals, `120 Hz · SDR`, `Sway GLES2`). `P05` zero-DPMS suspend/wake recovery is merged. | Verify suspend/wake recovery on device without DSI panel faults |
| [Cloud saves](docs/odin3-cloud-chat.zh-CN.md) | A remounted SD card with matching filenames cannot clear another card’s pending save just by matching the cloud copy. Viewing pending saves never starts an upload. | Test conflicts and cancellation with isolated saves on both drives |
| [Store and community](docs/odin3-core-coverage.zh-CN.md) | Round 2 verified localized free-price labels (`C05`: `免费`, paid DLC price, and `已在库中`) alongside multi-part Pinyin store search. Friends, news and broadcast listings loaded on the handheld. | Check reconnect recovery, notifications and full chat flows |
| [Decky Loader](docs/odin3-decky-host.zh-CN.md) | Round 2 verified deny repeat-prompt suppression and single-Back exit (`K06`), plus default-deny, `Always allow` reuse on `LSFG-VK + SGSR`, and per-entry revocation in Saved Permissions (`K07`). `Odin3 NPU Power 0.1.1` remains read-only. | Verify plugin install/upgrade lifecycle and unknown third-party isolation |
| [Plugin compatibility](docs/odin3-decky-compat.zh-CN.md) | Round 2 verified Wine Cellar 0.1.7 (`K09`): default-on verified local bridge prompts with default Deny and, after explicit grant, lists 4 live FEX backend tools (`GE-Proton11-7-aarch64`, `GE-Proton9-10`, `GE-Proton10-34`, `Armada Proton 11.0`) while keeping write actions disabled. NPU Power remains read-only and LSFG renders live `120.13 Hz`. | Verify remaining Armada plugins and third-party unknown plugin isolation |

Update the [scenario checklist](docs/odin3-game-mode.zh-CN.md) and [feature ledger](docs/odin3-features.zh-CN.md) with the relevant evidence. Run `python tools/odin3-progress.py` to refresh both languages, or add `--check` for a read-only check.

## Linux ARM64 fork

Download the `Aurora-Linux-aarch64` artifact from a [successful Linux ARM64 run](https://github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml) on `codex/linux-arm64`. Extract its ZIP into an empty folder. In that folder, run these commands from an ARM64 Linux desktop to check the archive and preview the interface with sample data.

```sh
sha256sum -c Aurora-Linux-aarch64.tar.gz.sha256 &&
tar -xzf Aurora-Linux-aarch64.tar.gz &&
cd Aurora-Linux-aarch64 &&
./aurora --separate --demo --no-local --no-auto-login --lang=en --steam-deck=window
```

Together, `--demo --no-local --no-auto-login` use temporary preferences, skip saved accounts and the local library scan, and disable remote artwork and Store requests. Some covers may be blank. Other system services can still connect to the network. To preview Simplified Chinese, use `--lang=zh-CN`.

### Odin 3 standalone session

- Quit the demo. To choose an account, run `./launch-aurora --no-auto-login`. The regular `./launch-aurora` uses your saved login preferences. The launcher falls back to Simplified Chinese if no language was selected. See the [Wayland deployment guide](docs/odin3-wayland.zh-CN.md) for session, compositor and controller requirements. The base CI build and the handheld test bundle ship different dependencies. Building either leaves the default session unchanged.
- Aurora uses system SDL3 and enables the InputPlumber controller guard only in a standalone physical session. X11 requires `libxkbcommon-x11.so.0`. The in-game web helper uses WebKitGTK 4.1 or 4.0. Decky runs separately in an isolated GTK 4 and WebKitGTK 6.0 host. See the [runtime notes](docs/odin3-decky-host.zh-CN.md) and [Pinyin licenses](apps/desktop/src/bigpicture/pinyin/NOTICE.txt).
- The ARM64 package neither bundles nor automatically looks up `steamhost`. Aurora handles login and the library directly. When a game requires official components, Aurora explains why and asks before opening Steam. See the [launch policy](docs/odin3-launch-research.zh-CN.md).

## Upstream overview

The following sections describe upstream Aurora on desktop Linux and Windows. The download links and benchmarks apply to those desktop builds. For Odin 3, use the [ARM64 build instructions](#linux-arm64-fork) and [module status](#module-status) above.

<p align="center">
  <a href="https://auroraclient.eu/"><b>Website</b></a> ·
  <a href="#screenshots"><b>Screenshots</b></a> ·
  <a href="#faq"><b>FAQ</b></a> ·
  <a href="#benchmarks"><b>Benchmarks</b></a> ·
  <a href="#download"><b>Download</b></a> ·
  <a href="#status"><b>Status</b></a> ·
  <a href="CHANGELOG.md"><b>Changelog</b></a>
</p>

<p align="center">
  <a href="https://github.com/mollie2999/Aurora/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/mollie2999/Aurora?style=flat-square&color=F07A4A"></a>
  <img alt="Linux and Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20Windows-F07A4A?style=flat-square">
  <img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-2FB36B?style=flat-square">
</p>

<p align="center">
  <img src="docs/media/startup-race.gif" alt="Real-time startup race on Linux: Official Steam vs Aurora" width="100%">
</p>

**A fast, lightweight native Steam client for Linux and Windows, written in Rust.**

No embedded Chromium, no fleet of `steamwebhelper` processes. Aurora draws your
Store, Library, Downloads, Friends & Chat, Workshop, Steam Families, Inventory,
Steam Cloud, Shift+Tab overlay, and Big Picture / Steam Deck UI natively on the
GPU with [egui](https://github.com/emilk/egui) in **one process**—idling at
**~150 MB of RAM** instead of **1.6 GB** and opening its first window in
**0.18 s**.

- **Built for Linux & Windows:** native Wayland and X11 on Linux, per-game
  Proton selection, Vulkan Shift+Tab overlay, windowless Steam host, system tray
  and desktop notifications, plus native packages for Arch, Debian/Ubuntu,
  Fedora, AppImage (SteamOS/Bazzite), and Windows.
- **Big Picture & Steam Deck UI:** controller-first fullscreen interface with
  Quick Access menu (`aurora --bigpicture` or `aurora --steam-deck`).
- **Custom themes & Rhai plugins:** declarative theme support (with Native
  Adwaita and Aurora Desktop themes bundled out of the box) and sandboxed Rhai plugins.
- **Try without signing in:** run `aurora --demo` to explore the interface with
  sample data before ever entering your Steam account.

Originally built on [SteamInRust](https://github.com/madonchik123/SteamInRust)
by madonchik123, Aurora expands it into a cross-platform Linux and Windows
client. Free, open source (MIT), and unofficial.

## Screenshots

<table>
  <tr>
    <td width="50%">
      <img src="docs/media/library.png" alt="Aurora Desktop Library with What's new, Continue Playing, and sidebar filters">
      <p align="center"><sub><b>Desktop Library</b> — fast native UI, collections, filters, and What's new</sub></p>
    </td>
    <td width="50%">
      <img src="docs/media/big-picture.png" alt="Aurora Big Picture and Steam Deck Game Mode interface">
      <p align="center"><sub><b>Big Picture &amp; Deck Mode</b> — fullscreen controller &amp; keyboard navigation</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/media/store.png" alt="Native Store page for Hades inside Aurora">
      <p align="center"><sub><b>Native Store</b> — trailers, Discovery Queue, Points Shop, tags, and reviews</sub></p>
    </td>
    <td width="50%">
      <img src="docs/media/downloads.png" alt="Aurora Downloads manager showing network and disk speed">
      <p align="center"><sub><b>Downloads</b> — resumable depot downloader with separate network &amp; disk speeds</sub></p>
    </td>
  </tr>
</table>

<sub>Captured on Aurora <code>1.0.0-rc4</code> using <code>aurora --demo</code> (sample account data, no sign-in required).</sub>

## FAQ

### Is Aurora safe to use with my Steam account?
According to the upstream project, Aurora signs in directly to Valve using the same Steam authentication
protocol as the official desktop client and the Steam Mobile app (password,
Steam Guard, or QR code). Your credentials stay on your own PC in private
user storage and are never sent anywhere except Steam. The entire codebase is
MIT-licensed with **zero telemetry**—outside of Steam, Aurora only contacts
GitHub for updates, an exchange-rate service when checking gift regions, and
optionally IsThereAnyDeal if you supply your own API key. You can also test
the interface with `aurora --demo` without signing in.

### Will Aurora get me banned in VAC, Easy Anti-Cheat, or BattlEye games?
Aurora does not modify games or inject into anti-cheat. By default on Linux,
Aurora launches games through the windowless Steam host using Valve's own
installed Steam engine. The first time you try an anti-cheat title on the
headless host, Aurora shows an explicit warning about potential launch
failures, kicks, or bans. Valve's official Steam client remains available
whenever you prefer to run anti-cheat titles through the standard Steam UI.

### Why do I still need Steam installed on Linux?
Aurora reuses your existing Steam installation on disk for **Proton**, shader
caches, and Valve's Steamworks/DRM engine via the windowless Steam host. You do
not need to launch or leave Valve's Chromium desktop interface running in the
background (which saves ~1.5 GB of RAM and ~27 processes).

### How is Aurora different from SteamInRust?
Aurora started from [SteamInRust](https://github.com/madonchik123/SteamInRust)
by madonchik123 and grew into a Linux-and-Windows Steam client. On top of the
Rust/egui foundation, Aurora adds full Linux support (Wayland and X11),
per-game Proton launching, the windowless Steam host for native and SteamStub
DRM games, a Linux Vulkan Shift+Tab overlay, Big Picture & Steam Deck Game Mode,
Steam Families, Steam Input controller settings, live Steam Broadcast viewing,
a declarative theme engine, 4 UI languages, security hardening, and native
Linux/Windows packaging.

### Does Aurora bypass Steam DRM or let you play unowned games?
No. Ownership and DRM handling are strictly fail-closed: SteamStub DRM and
native games authenticate through Valve's own engine on your signed-in Steam
account.

<a name="every-game-launches"></a>

## How the desktop client launches games

Aurora starts installed Steam games through the windowless Steam host by
default when Aurora is online and the host is available. The host uses your
installed Steam engine for Steamworks and ownership checks.

On Linux, games with both builds installed use the native build by default.
**Manage › Compatibility** switches a game to Proton or to a specific Proton
version. On Windows, games run natively.

The first time you try an anti-cheat game on the headless host, Aurora asks
you to acknowledge the risk of launch failures, kicks or bans. The official
Steam client is still available for games that need it. Compatible games can
also start when the host is unavailable.

## Benchmarks

**Aurora 1.0.0-rc4** against the official Steam client (build `1792618285`,
vanilla with mods unhooked), on the same PC and Steam account: AMD Ryzen 7
5700X, 16 GB RAM, NVIDIA GeForce RTX 5070, CachyOS with GNOME on Wayland.
Measured on **25 November 2026**. Every figure is the median of 3 runs after a
warm-up run:

| Metric | Steam | Aurora 1.0.0-rc4 | Difference |
| --- | ---: | ---: | ---: |
| Start → first window | 3.41 s | **0.18 s** | **19× faster** |
| Start → main window, signed in | 5.55 s | **2.18 s** | **2.5× faster** |
| Memory when idle (PSS, all processes) | 1,637 MB | **150 MB** | **10.9× less RAM** |
| CPU when idle | 14.1 % of a core (12.2–16.9 %) | **0.3 %** | **43× less CPU** |
| Running processes | 28 | **1** | **Single process** |
| Program size (excluding games/caches) | 2,217 MB | **63 MB** | **35× smaller** |

Both clients signed in automatically on launch. Idle memory is measured 45 s
after the main window opens; idle CPU is measured over the following 30 s.
Steam's program size excludes games, user data, caches, compatibility tools,
and mods. Aurora's size includes `aurora`, `steamhost`, the Linux Vulkan
overlay layer, and both Windows `steamclient` DLLs. Aurora still needs Steam
installed on disk on Linux for Proton and the Steam host.

Full methodology, script, and every individual run:
[docs/benchmarks-linux.md](docs/benchmarks-linux.md).

## Download

Get the latest build from
[GitHub Releases](https://github.com/mollie2999/Aurora/releases/latest):

| File | Platform & install |
| --- | --- |
| `Aurora-<version>-x86_64.AppImage` | **Linux x86_64 (AppImage)** — portable for SteamOS, Bazzite, and immutable distros; supports [Gear Lever](https://mijorus.it/projects/gearlever/) & `.zsync` updates |
| `aurora-bin-<version>-1-x86_64.pkg.tar.zst` | **Arch Linux / CachyOS / EndeavourOS** — `sudo pacman -U ./aurora-bin-….pkg.tar.zst` (`PKGBUILD` also attached) |
| `aurora_<version>_amd64.deb` | **Debian, Ubuntu 22.04+, Linux Mint, Pop!_OS** — `sudo apt install ./aurora_…_amd64.deb` |
| `aurora-<version>-1.x86_64.rpm` | **Fedora, openSUSE, RHEL-based** — `sudo dnf install ./aurora-….rpm` |
| `Aurora-Linux-x86_64.tar.gz` | **Generic Linux x86_64** — unpack and run `./aurora` |
| `Aurora-<version>-x86_64.flatpak` | **Experimental Flatpak** — `flatpak install --user ./Aurora-….flatpak` (Flathub submission planned once ready) |
| `Aurora-Setup-<version>.exe` | **Windows 10 / 11 (64-bit)** — user-level installer with automatic updates |
| `Aurora-<version>-portable.zip` | **Windows 10 / 11 (64-bit)** — portable archive, no installer |

> **Note on Flatpak:** The experimental Flatpak keeps its own settings and
> library data. It bundles the `steamhost` helper, which needs access to Valve's
> Steam engine for the headless launch path. Use a native package or AppImage
> for the smoothest host Steam, Proton, and in-game overlay integration.

Store trailers on Linux need `ffmpeg`, and `libpulse` for sound.

## Status

Aurora's feature coverage compared with Valve's Steam desktop client on
Windows and Linux.

**0** unavailable · **0.25** limited support · **0.5** usable with major gaps ·
**0.75** most common workflows covered · **1** covers the workflows Aurora
targets for that feature. The table notes intentional exclusions, browser
handoffs, and Steam dependencies. Compatibility can vary by game, platform,
and package.

| Steam desktop feature | Aurora / 1 | Coverage and limits |
| --- | ---: | --- |
| Sign-in and accounts | 1 | Password, Steam Guard, QR sign-in, and saved accounts. Sensitive account changes open Steam's website. |
| Steam Families | 0.75 | Shared library, family creation, invites, and member management. Parental controls and purchase requests open Steam's website. |
| Offline mode and reconnecting | 0.75 | Cached library, offline launches for supported games, and automatic reconnect. Steam's handling of reported offline playtime is unconfirmed. |
| Library and collections | 0.75 | Search, filters, non-Steam shortcuts, synced static collections, and optional hiding of the What's new shelf. Steam's dynamic collections are read-only. |
| Downloads, installs, and storage | 1 | Queued and resumable downloads, drag reordering, scheduled updates, file verification, library moves, and backup and restore. Local network game transfers are outside Aurora's scope. |
| Store and purchases | 1 | Search, trailers, wishlist, Discovery Queue, Points Shop, and review writing. Payment is handled on Steam's website. |
| Friends and chat | 0.75 | Friends list, presence, invites, direct messages, and group text chats. Voice channels are visible in group chat, with no support for voice calls. |
| Community | 0.75 | Activity feed, profile editing, game hubs, guides, and discussion browsing. Some community actions still open Steam's website. |
| Workshop | 0.75 | Browse, subscribe, and download mods. Publishing support covers single-file uploads through the in-game API. |
| Inventory, trading, and Market | 0.5 | View inventory, check prices, list items, and send basic trade offers. The trade inbox and Market browsing open Steam's website. |
| Steam Cloud | 1 | Per-game sync, conflict resolution with local backups, and viewing and deleting remote saves. |
| Game launch and Proton | 1 | Native Linux launches and per-game Proton selection. The windowless Steam host is the default when available. Anti-cheat games show a first-launch warning. |
| In-game Steam features | 0.75 | Achievements, stats, lobbies, and other Steamworks features on supported routes. Aurora's own implementation lacks Steam Datagram Relay for modern multiplayer. |
| Steam Input | 0.5 | Controller testing, calibration, per-game overrides, community layouts, and binding editing. In-game support depends on the game and launch route. |
| Shift+Tab overlay | 1 | In-game rendering on supported Windows games and via a Vulkan layer on Linux, with a window fallback on some launch paths. Includes notes, screenshots, and an FPS counter. An in-game browser is outside Aurora's scope. |
| Desktop integration | 0.75 | Desktop notifications and tray menus on Windows and supported Linux desktops. Registering Aurora as the `steam://` link handler is Windows-only. |
| Settings, languages, and updates | 0.75 | English, French, Spanish, and Russian UI. Windows installer updates automatically; Linux AppImage supports Gear Lever / `.zsync` updates. |
| Steam Broadcast | 0.25 | Aurora can watch live broadcasts on Linux. Hosting broadcasts is unavailable. |
| Big Picture | 0.75 | Fullscreen Library, Store, Downloads, Friends, text chat, and settings with controller and keyboard navigation. |
| Remote Play | 0 | No game streaming or Remote Play Together. |
| Game Recording | 0 | No gameplay clip recording. |

Open Big Picture with the monitor button, the app menu, the controller's
Guide button while Aurora is focused, or `aurora --bigpicture`. Use
`--bigpicture=window` to open it in a window.

To try Aurora's Deck interface on a desktop, use `aurora --steam-deck`
(full screen) or `aurora --steam-deck=window`. Press `F2` or click
**Quick Access** while Big Picture has focus. Press `Esc` to go back, `F1` for
the main menu, and `F11` to toggle fullscreen. The preview uses your normal
Aurora library and settings; it does not emulate Deck hardware, claim a SteamOS
session, or activate system-level controls.

See [Steamworks compatibility](docs/steam-compatibility.md) for in-game API
details and the [changelog](CHANGELOG.md) for release history.

## Build from source

Needs [Rust](https://rustup.rs). On Linux, install the libudev development package (`libudev-dev` on Debian and Ubuntu).

```sh
git clone https://github.com/mollie2999/Aurora.git
cd Aurora
cargo build --release -p aurora -p steamhost
target/release/aurora            # sign in with your account
target/release/aurora --demo     # sample data, no sign-in
```

The Windows `steamclient` DLLs that Proton games load are built by CI
(`.github/workflows/build.yml`); copy them next to `aurora` from a release.

## Credits

Built on [SteamInRust](https://github.com/madonchik123/SteamInRust) by
madonchik123. Fonts: [Geist](https://github.com/vercel/geist-font) and
[Inter](https://rsms.me/inter/) (OFL). Icons: [Phosphor](https://phosphoricons.com) (MIT).
Protocol definitions: [SteamDatabase/Protobufs](https://github.com/SteamDatabase/Protobufs).
Price history: [IsThereAnyDeal](https://isthereanydeal.com).

## License

[MIT](LICENSE). Unofficial. Not affiliated with Valve. Steam is a trademark of
Valve Corporation.
