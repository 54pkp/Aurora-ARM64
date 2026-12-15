<p align="center">
  <img src="docs/media/aurora-banner.png" alt="Aurora for Odin 3" width="100%">
</p>

<p align="center">
  <a href="README.zh-CN.md" title="Read this page in Simplified Chinese"><img src="docs/media/readme-zh-CN.svg" width="136" height="34" alt="简体中文"></a>
</p>

# Aurora · Odin 3 / Linux ARM64

A standalone game mode for **AYN Odin 3 running Armada Linux**. The goal is to use Aurora from sign-in through game launch, the in-game menu and resume. The interface uses Rust and egui. Games use native Wayland where possible, with Xwayland, FEX, Wine or Proton when needed.

**Development preview · 15 Dec 2026, 18:39 UTC** · [Progress](#overall-progress) · [Module status](#module-status) · [Try the build](#linux-arm64-fork) · [ARM64 builds](https://github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml) · [Upstream project](#upstream-overview)

**VVVVVV and TUNIC reached their menus on Odin 3.** The player confirmed gamepad input in both games. Toukiden 2 stalled before its title screen after an approved handoff to Steam. Keep your current launcher available.

<a name="整体进度"></a>

## Overall progress

**Desktop feature port.** [19 upstream features](docs/odin3-core-coverage.zh-CN.md) have an entry point or implementation on ARM64. These range from sign-in and library management to game launch and cloud saves. Full workflows still need testing. Upstream lists Remote Play and Game Recording as unsupported.

**Handheld game mode.** The [first physical test](docs/odin3-game-mode.zh-CN.md#2026-12-15-实体屏复测) used [build `2a5005a`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49537374552) with the Gamescope WSI layer disabled and Simplified Chinese selected.

[Build `7bc2aea`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49561785978) passed 1,469 ARM64 tests with 3 ignored. On the 120 Hz internal screen, saved sign-in failed before the network was ready. After a manual retry, Aurora found 109 installation records on the SD card and 13 on internal storage. One SD record is a soundtrack. The Installed view showed 121 games.

**On-device test results.** Of 86 individual scenarios, 58 passed, 17 failed, 8 were blocked and 3 were observations. The next run covers the 17 failures. Full regression follows once those pass. The 118 checks below cover complete workflows and use a separate count.

**Development build.** [Build `6d19219`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49608074956) passed the Linux ARM64 workflow after the controller-layout grouping test was corrected and free store prices were localized. The [K06/K07 permission batch](https://github.com/54pkp/Aurora-ARM64/commit/dd44af5) adds persistent Decky permissions with per-entry revocation; the following [host-check alignment](https://github.com/54pkp/Aurora-ARM64/commit/608a4c6) passes that step, but the full workflow still needs a corrected repeat-key UI test fixture, and independent review found P1 issues that are being fixed. A local batch for Btrfs subvolumes, soundtrack recognition, the system power menu and Sway focus recovery is being consolidated with P1 fixes before it is pushed. The first K09 local bridge for Wine Cellar is implemented behind `AURORA_DECKY_LOCAL_BRIDGE=1`; review found that whole-page read-only froze tab navigation, its new translation keys were not merged, and the real process tree did not match the ownership check. Those fixes are in progress. The Sway placeholder changes remain off by default.

**Current limitations.** VVVVVV reached its title screen through FEX but shared half the screen with Aurora. Restoring the launcher after exit also required manual intervention. TUNIC previously reported a Steam API initialization failure. Direct scanout during gameplay, achievements, online play and cloud saves remain unverified. No new physical test has run since the first round; the Odin 3 still has `7bc2aea` and the official game mode with its original launcher. [Read the on-device findings](docs/odin3-game-mode.zh-CN.md#新版实机广测).

<!-- odin3-progress:begin -->

**12/118 acceptance checks passed (10.2%).** 81 in development, 3 untested and 22 with known gaps.

| Module | Total | Verified | In development | Untested | Known gaps |
| --- | ---: | ---: | ---: | ---: | ---: |
| Builds, sessions and rollback | 7 | 2 | 3 | 1 | 1 |
| Wayland, direct scanout and HDR | 23 | 8 | 14 | 0 | 1 |
| Accounts, offline mode and Chinese support | 11 | 0 | 11 | 0 | 0 |
| Home, library and installation | 11 | 0 | 11 | 0 | 0 |
| Game launch, overlay and cloud saves | 17 | 0 | 13 | 1 | 3 |
| Controllers and in-game keyboard | 5 | 0 | 5 | 0 | 0 |
| System controls, performance and suspend | 9 | 0 | 8 | 1 | 0 |
| Store, social features and community | 8 | 0 | 8 | 0 | 0 |
| Decky Loader and plugin UI host | 6 | 2 | 3 | 0 | 1 |
| Plugin features and interoperability | 21 | 0 | 5 | 0 | 16 |
| **Total** | 118 | 12 | 81 | 3 | 22 |

Each row of the [acceptance checklist](docs/odin3-game-mode.zh-CN.md) has equal weight. A row counts only when all its checks pass, including isolated device tests where specified. The 7 historical baselines and build records are excluded. This percentage measures verification coverage. It cannot predict the remaining work or the share of games that will run.

<!-- odin3-progress:end -->

## Module status

The [development branch](https://github.com/54pkp/Aurora-ARM64/tree/codex/linux-arm64) targets Odin 3. The detailed test notes linked below are in Simplified Chinese.

| Module | Current evidence | Next check |
| --- | --- | --- |
| [Builds and sessions](docs/odin3-wayland.zh-CN.md) | Cold boot entered Chinese Aurora on the 120 Hz internal panel using stock Sway. A previous session change caused a black screen and display timeouts. | Recheck session switching, rollback and logout |
| [Direct scanout](docs/odin3-compositors.zh-CN.md#odin-3-首轮内屏实测) | In a Sway Vulkan hardware rotation test, the panel scanned out 149/149 frames directly before the menu opened, 0/105 while open and 213/213 after closing. | Repeat on KWin and compare game frame times and power on the physical display |
| [Auto HDR and frame generation](docs/odin3-hdr.zh-CN.md) | Both Sway Vulkan and KWin advertised PQ input on virtual outputs. The plugin menu returned focus with LSFG and SGSR enabled together. | Verify panel color, generated frames and direct scanout in the same run |
| [Accounts and language](docs/odin3-keyboard-research.zh-CN.md) | QR sign-in worked on an earlier build. In library search, offline Pinyin returned 你好 for `nihao`, paged in both directions and cancelled an unfinished syllable without losing committed text. | Test saved sign-in after a delayed network connection and text entry in games |
| [Library and storage](docs/odin3-library.zh-CN.md) | [Late mount detection](apps/desktop/src/app/odin_boot_media.rs) found the SD library after a sign-in retry. A review batch adds internal Btrfs subvolume recognition and separates soundtracks from games in the library, downloads and storage views. The storage page previously clipped both free-space values; that fix still needs a physical retest. | Verify the internal target, free-space display and soundtrack classification without weakening drive checks |
| [Launching games](docs/odin3-launch-check.zh-CN.md) | VVVVVV ran through FEX and TUNIC through Proton 11 ARM64. Both accepted controller input. On the latest VVVVVV run, the game left fullscreen within 40 ms. A review batch keeps the launcher parked across focus and output changes. | Verify automatic fullscreen, focus on return and Steamworks support |
| [Official Steam handoff](crates/client/src/launch/steam_watch.rs) | Aurora waited for Toukiden 2 after prerequisites finished. A tiny window took over the screen and the game stopped responding. Cancelling a fresh request kept Steam closed. | Investigate the hang and protect cloud sync when Steam exits |
| [Windows game components](crates/steamclient/src/lib.rs) | Aurora’s 32-bit and 64-bit Windows components each passed 33 offline tests on a previous revision. The ARM64 release omits both DLLs. An [offline verifier](tools/odin3-guest-pair.py) now checks paired files against build records. | Check host compatibility and per-game selection before testing under Proton |
| [Controllers and input](docs/odin3-pad-progress.zh-CN.md) | Aurora opened the temporary InputPlumber controller after reboot. The player confirmed directional input in TUNIC and A in VVVVVV. | Test hotplug, remapping, touch, vibration and focus return |
| [System controls and suspend](docs/odin3-resume.zh-CN.md) | Aurora listens to logind. The player can cancel sign-out, exit from Big Picture and application exit. A review batch adds lock, sleep (logind suspend), restart and power-off entries with per-action confirmation and reasons; lock depends on a real session lock handler. | Verify authorization, cancellation, lock availability and resume on the device |
| [Cloud saves](docs/odin3-cloud-chat.zh-CN.md) | A remounted SD card with matching filenames cannot clear another card’s pending save just by matching the cloud copy. Viewing pending saves never starts an upload. | Test conflicts and cancellation with isolated saves on both drives |
| [Store and community](docs/odin3-core-coverage.zh-CN.md) | Store search accepted a multi-part Pinyin query and restored focus on return. Free titles now use the localized free-price label. Friends, news and broadcast listings loaded on the handheld. | Verify the localized free price, then check reconnect and notifications |
| [Decky Loader](docs/odin3-decky-host.zh-CN.md) | Loader 3.3.1 reported eight visible plugins and one hidden plugin. A permission batch adds one-time and persistent choices, per-entry revocation and a cleanup path; independent review found P1 issues that are being fixed. Denying a polling request could previously trigger repeated prompts. | Verify refusal, persistent permissions, reuse, revocation and lifecycle for original plugin interfaces |
| [Plugin compatibility](docs/odin3-decky-compat.zh-CN.md) | The original NPU Power panel showed live temperature and power in read-only mode. Vela rendered after a denial. Wine Cellar’s x86-64 backend was listening under FEX. A default-off host bridge for its local WebSocket connections is being reviewed; real tool status is not yet verified. | Check real status in Wine Cellar and authorized calls in other plugins |

Run `python tools/odin3-progress.py` after editing the [checklist](docs/odin3-game-mode.zh-CN.md). Add `--check` to verify both README tables without modifying them.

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
