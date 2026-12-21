<p align="center">
  <img src="docs/media/aurora-banner.png" alt="Aurora for Odin 3" width="100%">
</p>

<p align="center">
  <a href="README.zh-CN.md" title="Read this page in Simplified Chinese"><img src="docs/media/readme-zh-CN.svg" width="136" height="34" alt="简体中文"></a>
</p>

# Aurora · Odin 3 / Linux ARM64

A standalone game mode for **AYN Odin 3 running Armada Linux**: sign in, pick a game, launch it, use the in-game menu and resume. The interface is Rust + egui; games use native Wayland, with Xwayland, FEX, Wine or Proton when needed.

**Development preview · 22 Dec 2026 Wave 6 snapshot** · [Latest progress](#latest-progress) · [Overall progress](#overall-progress) · [1:1 acceptance](#steam-official-game-mode-11-acceptance) · [Module status](#module-status) · [Try the build](#linux-arm64-fork) · [ARM64 builds](https://github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml) · [Upstream](#upstream-overview)

## Latest progress

At `2b4ea523`, all 44 Wave 1A–6 lanes were merged and four local checks had passed. [ARM64 CI 50881543266](https://github.com/54pkp/Aurora-ARM64/actions/runs/50881543266) was still running at the cutoff. This is a 22 Dec QA handoff, not a release or a new hardware run.

**On Odin 3:** Six of the final eight failures passed retest: cross-page and idle direct scanout (60/60 each), 200 Vulkan frames with a clean exit, return to Home after exit, full-screen refocus, and two logout/relogin cycles. The menu guard is attached, but the physical Menu and Guide+X presses remain unverified. Two other fixes, repeated suspend/wake and per-frame presentation feedback, still need Wave 6 device results.

**Gamepad-only blind checks:** Home, main menu, library/search filters, game detail and properties, OSK, QAM, media and settings passed in the tested states. Cross-column focus, soundtrack art/layout and selected QAM details still need a handheld retest. The Odin 3 panel falls back to SDR; the NPU control remains read-only.

[Documentation index](docs/README.md) · [Full QA ledger and boundaries (简体中文)](docs/odin3-2026-12-21-progress.zh-CN.md#wave-1-6) · [Progress history](docs/odin3-progress-history.md) ([简体中文](docs/odin3-progress-history.zh-CN.md))

## Overall progress

The two counters below are generated from the [scenario checklist](docs/odin3-game-mode.zh-CN.md) and the [feature ledger](docs/odin3-features.zh-CN.md) by `tools/odin3-progress.py`; they measure verification coverage, not a release. Run `python tools/odin3-progress.py` to refresh both languages, or add `--check` for a read-only check.

These are cross-build ledger counts, including explicitly scoped loopback checks, not a Wave 6 handheld pass rate. The two G10 physical-button checks retain their last failed verdict until retested.

<!-- odin3-progress:begin -->

### Feature acceptance

**Feature checks passed: 628/842 (74.6%).** 2 failed, 197 blocked, 15 untested. 3 unsupported checks are excluded.

| Module | In scope | Passed | Failed | Blocked | Untested | Excluded |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Builds, sessions and rollback | 41 | 38 | 0 | 3 | 0 | 0 |
| Wayland, direct scanout and HDR | 108 | 98 | 0 | 8 | 2 | 0 |
| Accounts, offline mode and Chinese support | 84 | 77 | 0 | 7 | 0 | 0 |
| Home, library and installation | 97 | 82 | 0 | 15 | 0 | 0 |
| Game launch, overlay and cloud saves | 112 | 89 | 0 | 23 | 0 | 3 |
| Controllers and in-game keyboard | 40 | 29 | 2 | 9 | 0 | 0 |
| System controls, performance and suspend | 82 | 66 | 0 | 15 | 1 | 0 |
| Store, social features and community | 79 | 67 | 0 | 12 | 0 | 0 |
| Decky Loader and plugin UI host | 40 | 35 | 0 | 5 | 0 | 0 |
| Plugin features and interoperability | 159 | 47 | 0 | 100 | 12 | 0 |
| **Total** | 842 | 628 | 2 | 197 | 15 | 3 |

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

Compare like-for-like component hierarchy and geometry, materials and colour, controller focus routes and the back stack. Finish with a blind visual check on the actual Odin 3 screen using **only the gamepad**. Store, Community, Market and Workshop are out of scope; AuroraDefault must not regress. Raw RGB differences (including the old 1–2% thresholds) may explain a mismatch but no longer decide acceptance. Historical overlay totals do not convert into current passes.

[English ledger](docs/odin3-steam-1to1-acceptance.md) · [中文台账](docs/odin3-steam-1to1-acceptance.zh-CN.md)

## Module status

The [development branch](https://github.com/54pkp/Aurora-ARM64/tree/codex/linux-arm64) targets Odin 3. The links below are technical references and earlier module measurements; use the dated ledger above for the latest QA verdicts.

| Module | Status |
| --- | --- |
| [Builds and sessions](docs/odin3-wayland.zh-CN.md) | Cold boot into Chinese Aurora at 120 Hz works; session switching had black-screen history. |
| [Direct scanout](docs/archive/odin3-compositors.zh-CN.md#odin-3-首轮内屏实测) | Sway Vulkan: 149/149 frames direct before the menu, 0/105 open, 213/213 after close. |
| [Auto HDR and frame generation](docs/odin3-hdr.zh-CN.md) | PQ input advertised on virtual outputs; LSFG + SGSR menu returned focus. |
| [Accounts and language](docs/archive/odin3-keyboard-research.zh-CN.md) | QR sign-in; offline Pinyin search with paging works. |
| [Library and storage](docs/odin3-library.zh-CN.md) | Storage page, Btrfs library selection and soundtrack separation verified on device. |
| [Launching games](docs/odin3-launch-check.zh-CN.md) | VVVVVV and TUNIC reached titles and exited cleanly; Proton list live. |
| [Official Steam handoff](crates/client/src/launch/steam_watch.rs) | Handoff modal verified (D02); stale-exit guard D07 integrated. |
| [Windows game components](crates/steamclient/src/lib.rs) | 32/64-bit components passed 33 offline tests; not in the ARM64 release; an [offline verifier](tools/odin3-guest-pair.py) checks pairs. |
| [Controllers and input](docs/archive/odin3-pad-progress.zh-CN.md) | Chinese templates and read-only gyro diagnostics verified; in-game input works. |
| [System controls and suspend](docs/odin3-resume.zh-CN.md) | Power menu, QAM audio/performance and P05 suspend/wake merged. |
| [Cloud saves](docs/archive/odin3-cloud-chat.zh-CN.md) | Pending saves are re-checked; viewing pending never starts an upload. |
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
- The ARM64 package neither bundles nor automatically looks up `steamhost`. Aurora handles login and the library directly. When a game requires official components, Aurora explains why and asks before opening Steam. See the [launch policy](docs/archive/odin3-launch-research.zh-CN.md).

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
