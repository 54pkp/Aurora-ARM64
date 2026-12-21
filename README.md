<p align="center">
  <img src="docs/media/aurora-banner.png" alt="Aurora for Odin 3" width="100%">
</p>

<p align="center">
  <a href="README.zh-CN.md" title="Read this page in Simplified Chinese"><img src="docs/media/readme-zh-CN.svg" width="136" height="34" alt="简体中文"></a>
</p>

# Aurora · Odin 3 / Linux ARM64

A standalone game mode for **AYN Odin 3 running Armada Linux**: sign in, pick a game, launch it, use the in-game menu and resume. The interface is Rust + egui; games use native Wayland, with Xwayland, FEX, Wine or Proton when needed.

**Development preview · 21 Dec 2026, 10:04 UTC** · [Latest progress](#latest-progress) · [Overall progress](#overall-progress) · [1:1 acceptance](#steam-official-game-mode-11-acceptance) · [Module status](#module-status) · [Try the build](#linux-arm64-fork) · [ARM64 builds](https://github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml) · [Upstream](#upstream-overview)

## Latest progress

**2026-12-21 · 18:04 UTC+8**

W177 bridge P0 is on `main` and its effects are visible on the handheld. W186 P1 v2 landed at 17:54; its first CI failed on missing i18n strings, the fix (`5bff2921`) is pushed and CI is running. P2 is a merged candidate. Gap-scene mocks are at **535/537**; on-device QA W1–W7 has 256 captures and **no Aurora-UI gap at ≤2%**. The 27-item 1:1 count is unchanged.

| Track | Status (18:04 UTC+8) | Next |
| --- | --- | --- |
| **Gap-scene mocks** (537; W170 frozen broad non-art, 2%) | **535/537**. gap16-17 **10,888/599,278 = 1.8169%** and gap16-22 **12,362/636,744 = 1.9414%** pass (independently rechecked); gap16-20 **25,278/876,042 = 2.8855%** and gap16-21 **22,689/818,642 = 2.7715%** open. | Close the last 2 (Home news / Steam store). Offline mocks only. |
| **Bridge P0** (W177) | [`bf373a54`](https://github.com/54pkp/Aurora-ARM64/commit/bf373a5445a4332a04d6c9d4943e2de6220be501) on main; [CI 50765212475](https://github.com/54pkp/Aurora-ARM64/actions/runs/50765212475) success; QA candidate deployed. **W6/W7 on device confirmed the P0 effects**: installed 119 / non-Steam 17 / favourites 190 match official, default sort Recent, 10-item sort menu, LaunchPopup, local playtime record; W7b in-game keys show no overlay/QAM and pass 2%. | Fix or decide the W6/W7 issues: the offline connection-error dialog swallows the first input; "Great on Deck" 59 vs 2819; library pixel scores fell with the default sort change; detail activity scroll stops after one step. |
| **Bridge P1 v2** (6 packs + 3 fixes) | [`274fec34`](https://github.com/54pkp/Aurora-ARM64/commit/274fec3435666c3d50d257e70b318498f35b5ebe) on main (27 files, +1496/−219; includes read-only static collections, stable collection keys and the late-shot fix). First [CI 50774735224](https://github.com/54pkp/Aurora-ARM64/actions/runs/50774735224) **failed at 18:00** on `every_language_covers_all_strings` (6 missing French strings); the i18n fix [`5bff2921`](https://github.com/54pkp/Aurora-ARM64/commit/5bff29216a30febe7b141a7fecdbe5ca2ef4492b) landed at 18:01 and [CI 50775851569](https://github.com/54pkp/Aurora-ARM64/actions/runs/50775851569) is running. Independent audit: acceptable, do not roll back; one medium gap (late failure receipts not recorded locally). | Wait for CI; deploy; QA W8 same-state comparison. |
| **Bridge P2** (4 packs) | Merged candidate `w186-p2-merged.patch` (117,841 B, `07a8b16f…`, 13 files, cargo check exit 0); independent review: partial wiring, not full P2 acceptance. A v2 patch appeared at 17:59, report pending. Not on main. | Merge decision; device checks. |
| **On-device QA** (W1–W7) | **256 valid / 31 NA / 3 invalid / 247 not captured**. W7 on `bf373a54` added 12 new captures; W7b in-game keys 7/7 pass 2% (g17-07, g17-08, g17-11–15; 0.0–1.81%; all VVVVVV title/in-game frames, no Aurora UI). **0 Aurora-UI gaps ≤2%**; 0/7 same-state items ≤0.3%. W7: playtime now 1.3 h (delayed effect), detail activity scroll unreachable. | W8: sort A/B, "Great on Deck" 59, remaining settings; 247 not captured. |
| **Steam 1:1 acceptance** | 27 items: **0 done / 20 pending / 1 not done / 6 suspected**. Round 16 measured no new overlay pairs. | Official reference × Odin 3 overlay. |

**Detail:** [2026-12-21 progress report](docs/odin3-2026-12-21-progress.zh-CN.md) (gap16 table, W6/W7 QA, P1/P2 reviews, evidence names) · **Earlier daily notes:** [English](docs/odin3-progress-history.md) · [简体中文](docs/odin3-progress-history.zh-CN.md)

## Overall progress

The two counters below are generated from the [scenario checklist](docs/odin3-game-mode.zh-CN.md) and the [feature ledger](docs/odin3-features.zh-CN.md) by `tools/odin3-progress.py`; they measure verification coverage, not a release. Run `python tools/odin3-progress.py` to refresh both languages, or add `--check` for a read-only check.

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

**Formal status: 27 items — Done 0 · Pending 20 · Not done 1 · Suspected 6.** Only an official reference image (1920×1080 zh-CN, captured on Odin 3 running the official Steam client) overlaid with a real Odin 3 screenshot of the same interface counts; pass = ≤1% screen difference.

**Round 16 (2026-12-21) measured no new overlay pairs.** The last measurement is Round 15 (2026-12-20, candidate `c5512adf`): 23 regular pairs, 0 passed; same-game The Witness strict 0/±0 8/8 failed. The 27-item status is unchanged since Round 1.

Full round table, per-interface checklist, rules and evidence: **[English ledger](docs/odin3-steam-1to1-acceptance.md) · [中文台账](docs/odin3-steam-1to1-acceptance.zh-CN.md)**.

## Module status

The [development branch](https://github.com/54pkp/Aurora-ARM64/tree/codex/linux-arm64) targets Odin 3. Detailed test notes (Simplified Chinese) are linked from each module.

| Module | Status |
| --- | --- |
| [Builds and sessions](docs/odin3-wayland.zh-CN.md) | Cold boot into Chinese Aurora at 120 Hz works; session switching had black-screen history. |
| [Direct scanout](docs/odin3-compositors.zh-CN.md#odin-3-首轮内屏实测) | Sway Vulkan: 149/149 frames direct before the menu, 0/105 open, 213/213 after close. |
| [Auto HDR and frame generation](docs/odin3-hdr.zh-CN.md) | PQ input advertised on virtual outputs; LSFG + SGSR menu returned focus. |
| [Accounts and language](docs/odin3-keyboard-research.zh-CN.md) | QR sign-in; offline Pinyin search with paging works. |
| [Library and storage](docs/odin3-library.zh-CN.md) | Storage page, Btrfs library selection and soundtrack separation verified on device. |
| [Launching games](docs/odin3-launch-check.zh-CN.md) | VVVVVV and TUNIC reached titles and exited cleanly; Proton list live. |
| [Official Steam handoff](crates/client/src/launch/steam_watch.rs) | Handoff modal verified (D02); stale-exit guard D07 integrated. |
| [Windows game components](crates/steamclient/src/lib.rs) | 32/64-bit components passed 33 offline tests; not in the ARM64 release; an [offline verifier](tools/odin3-guest-pair.py) checks pairs. |
| [Controllers and input](docs/odin3-pad-progress.zh-CN.md) | Chinese templates and read-only gyro diagnostics verified; in-game input works. |
| [System controls and suspend](docs/odin3-resume.zh-CN.md) | Power menu, QAM audio/performance and P05 suspend/wake merged. |
| [Cloud saves](docs/odin3-cloud-chat.zh-CN.md) | Pending saves are re-checked; viewing pending never starts an upload. |
| [Store and community](docs/odin3-core-coverage.zh-CN.md) | Localized price labels, Pinyin search; friends, news and broadcast load. |
| [Decky Loader](docs/odin3-decky-host.zh-CN.md) | Prompt suppression, allow-once and revocation verified; NPU Power stays read-only. |
| [Plugin compatibility](docs/odin3-decky-compat.zh-CN.md) | Wine Cellar read-only bridge and 4 FEX tools verified; write disabled. |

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

Aurora is originally the [upstream project](https://github.com/mollie2999/Aurora): a fast, lightweight native Steam client for Linux and Windows, written in Rust and MIT-licensed. The [upstream README](https://github.com/mollie2999/Aurora#readme) covers desktop screenshots, benchmarks, downloads and build instructions; this fork targets Odin 3 / Linux ARM64.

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

## Credits and license

Built on [SteamInRust](https://github.com/madonchik123/SteamInRust). Fonts: [Geist](https://github.com/vercel/geist-font), [Inter](https://rsms.me/inter/) (OFL). Icons: [Phosphor](https://phosphoricons.com) (MIT). Protocol definitions: [SteamDatabase/Protobufs](https://github.com/SteamDatabase/Protobufs). Price history: [IsThereAnyDeal](https://isthereanydeal.com). [MIT](LICENSE). Unofficial; not affiliated with Valve. Steam is a trademark of Valve Corporation.
