<p align="center">
  <img src="docs/media/aurora-banner.png" alt="Aurora: your Steam library, none of the bloat" width="100%">
</p>

# Aurora · Odin 3 / Linux ARM64

面向 **AYN Odin 3 和 Armada Linux** 的独立游戏模式。目标是从开机、登录、选游戏到游玩、呼出快捷菜单和休眠恢复，日常只用 Aurora。主界面使用 Rust 和 egui，游戏优先走原生 Wayland，按需使用 Xwayland、FEX、Wine 或 Proton。

**开发预览 · 2026-12-15**　[开发分支](https://github.com/54pkp/Aurora-ARM64/tree/codex/linux-arm64) · [ARM64 构建](https://github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml) · [完整验收清单](docs/odin3-game-mode.zh-CN.md) · [试运行](#linux-arm64-fork) · [上游项目](#upstream-overview)

目前已在掌机上验证 ARM64 整包、原生 Wayland 界面、特定条件下的内屏直出和原装 Decky 插件界面。**尚未完成真实游戏从启动到退出的整轮验收**，建议保留原有的日常启动入口。当前构建不会自动打开官方 Steam 界面。

## 整体进度

<!-- odin3-progress:begin -->

**整体验收进度为 12/118（10.2%）。** 另有 49 项开发中，38 项待测，19 项存在已知缺口。

| 模块 | 合计 | 实机已验证 | 开发中 | 未测 | 缺口 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 构建、会话与回退 | 7 | 2 | 2 | 3 | 0 |
| Wayland、直出与 HDR | 23 | 8 | 13 | 1 | 1 |
| 账号、离线与中文 | 11 | 0 | 6 | 5 | 0 |
| 首页、游戏库与安装 | 11 | 0 | 6 | 5 | 0 |
| 游戏启动、叠加层与云存档 | 17 | 0 | 6 | 10 | 1 |
| 手柄与游戏内键盘 | 5 | 0 | 3 | 2 | 0 |
| 系统、性能与休眠 | 9 | 0 | 4 | 5 | 0 |
| 商店、社交与社区 | 8 | 0 | 1 | 7 | 0 |
| Decky Loader 与界面宿主 | 6 | 2 | 3 | 0 | 1 |
| 插件功能与跨插件配合 | 21 | 0 | 5 | 0 | 16 |
| **合计** | 118 | 12 | 49 | 38 | 19 |

按[游戏模式验收清单](docs/odin3-game-mode.zh-CN.md)逐行等权统计。只有整行通过才计入分子，含明确标注的掌机隔离测试。另列的 7 条历史基线与构建记录不参与计算。该比例衡量验证覆盖率，无法推算剩余工时或可玩游戏比例。

<!-- odin3-progress:end -->

## 各模块进展

| 模块 | 已实现或已观察到的行为 | 下一项验收 |
| --- | --- | --- |
| [构建与会话](docs/odin3-wayland.zh-CN.md) | [`fe4ca41` ARM64 构建](https://github.com/54pkp/Aurora-ARM64/actions/runs/49455294103)通过，Rust 测试通过 443 项，跳过 2 项。[只读包检查](tools/odin3-bundle-check/README.zh-CN.md)已校验基础包与掌机整包，已演练空间不足 | 冷启动、升级失败回退、注销与会话恢复 |
| [显示与原生直出](docs/odin3-compositors.zh-CN.md#odin-3-首轮内屏实测) | 当前重点测试 Sway Vulkan。内屏硬件旋转实验中，普通横屏测试缓冲在菜单前 149/149 帧直出，打开时 0/105，关闭后恢复到 213/213 | 补齐 KWin 实体屏对照、真实游戏帧时间和功耗，再决定最终合成器 |
| [自动 HDR 与补帧](docs/odin3-hdr.zh-CN.md) | Sway Vulkan 与 KWin 的虚拟输出均声明 PQ 输入支持。两者在 LSFG 与 SGSR 同时启用时均可打开插件并归还测试窗口焦点 | 同帧核对内屏 HDR 色彩、实际补帧和直接扫描输出 |
| [登录与中文](docs/odin3-keyboard-research.zh-CN.md) | 早期构建完成手机扫码登录。简中界面、离线整词拼音、候选翻页和不记录输入的默认设置已接入 | 独立会话重新登录、切换账号、离线恢复和游戏命名框 |
| [首页、库与安装](docs/odin3-library.zh-CN.md) | 支持中文、拼音及英文检索。安装时核对目标库和峰值空间，掉卡后保留受阻请求。非 Steam 快捷方式手选导入，不写回 Steam | SD 卡重挂载、双库下载续传、更新、移动和校验 |
| [游戏启动与兼容](docs/odin3-launch-check.zh-CN.md) | 已做启动命令检查、FEX 与 Proton 图形样例、[多窗口焦点修复](docs/odin3-window-focus.zh-CN.md)和[前缀清理](docs/odin3-prefix-helper.zh-CN.md)。私有 Sway 会话开始核对游戏窗口和进程归属 | 先测 SD 卡上的《VVVVVV》和机身的《TUNIC》，验证标题画面、手柄、快捷菜单、退出 |
| [手柄与输入](docs/odin3-pad-progress.zh-CN.md) | SDL3 控制器测试页、组合键、[文本框输入](docs/odin3-web-input.zh-CN.md)和受保护字段拦截已有测试 | 实体按键、触控、震动、重连和游戏间输入交接 |
| [系统与休眠](docs/odin3-resume.zh-CN.md) | 已接入 logind 休眠通知。模拟总线与手柄回放覆盖唤醒后首击、旧按键、手柄截取释放和键盘取消 | 睡眠前后核对焦点、手柄、音频和显示状态，测长时负载 |
| [商店、社区与在线服务](docs/odin3-cloud-chat.zh-CN.md) | 聊天草稿分账号和会话暂存，拼音确认与发送分开。云同步区分全局、单游戏及本次游玩选择 | 验证联网与重连、云冲突、好友、商店、社区和成就 |
| [Decky Loader](docs/odin3-decky-host.zh-CN.md) | 原装 `dist/index.js` 界面，通用管理页已接入排序、显隐、启停和重载，失焦时撤销待确认操作。掌机上合成插件的 30 次[授权和撤销测试](docs/odin3-decky-host.zh-CN.md#请求超时与页面关闭)通过 | 真实 Loader 管理与事件回读、安装升级和失败回滚 |
| [插件兼容性](docs/odin3-decky-compat.zh-CN.md) | 9/9 个原装前端用合成回复显示内容，包括 LSFG、Armada Control 和 Vela。NPU Power 保持只读 | 逐项核对真实设置读回、跨插件联动、Wine Cellar 的独立连接和 Vela 的分辨率数据 |

进度表由 [`tools/odin3-progress.py`](tools/odin3-progress.py) 从验收清单生成。更新用例后运行 `python tools/odin3-progress.py`，用 `--check` 检查首页与清单是否一致。

## Linux ARM64 fork

从[成功的构建](https://github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml)下载 `Aurora-Linux-aarch64`。解开 GitHub 产物外层压缩包，在 Linux ARM64 上校验并以演示数据预览简中界面。

```sh
sha256sum -c Aurora-Linux-aarch64.tar.gz.sha256
tar -xzf Aurora-Linux-aarch64.tar.gz
cd Aurora-Linux-aarch64
./aurora --separate --demo --no-local --no-auto-login --lang=zh-CN --steam-deck=window
```

### Odin 3 standalone session

- 在现有桌面中可用 `./launch-aurora` 启动简中界面。独立会话、合成器与控制器守护的要求见[Wayland 部署说明](docs/odin3-wayland.zh-CN.md)。基础 CI 产物与测试使用的掌机整包分开提供依赖，构建不会改写默认会话。
- 控制器使用系统 SDL3，只有独立实体会话才启用 InputPlumber 手柄守护。X11 需要 `libxkbcommon-x11.so.0`。游戏内网页助手使用 WebKitGTK 4.1 或 4.0。Decky 插件界面另用隔离的 GTK 4 与 WebKitGTK 6.0，[运行依赖](docs/odin3-decky-host.zh-CN.md)和[拼音许可](apps/desktop/src/bigpicture/pinyin/NOTICE.txt)可独立核对。
- ARM64 构建不打包或自动查找 `steamhost`。Aurora 直接处理登录与游戏库。确有官方组件要求的游戏须说明原因，逐次确认后才能切换官方界面。详见[启动策略](docs/odin3-launch-research.zh-CN.md)。

The Odin 3 ARM64 fork is a development preview. Use the ARM64 workflow above for builds. See the [handheld test plan](docs/odin3-game-mode.zh-CN.md) for device-specific results and open issues.

## Upstream overview

以下保留上游 Aurora 的桌面版说明、下载入口和基准。Odin 3 的可用功能、依赖与实测结果请以上方分支记录为准。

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
Yes. Aurora signs in directly to Valve using the same Steam authentication
protocol as the official desktop client and the Steam Mobile app (password,
Steam Guard, or QR code). Your credentials stay on your own PC in private
user storage and are never sent anywhere except Steam. The entire codebase is
MIT-licensed with **zero telemetry**—outside of Steam, Aurora only contacts
GitHub for updates, an exchange-rate service when checking gift regions, and
optionally IsThereAnyDeal if you supply your own API key. You can also test
everything safely first with `aurora --demo` without signing in.

### Will Aurora get me banned in VAC, Easy Anti-Cheat, or BattlEye games?
Aurora does not modify games or inject into anti-cheat. By default on Linux,
Aurora launches games through the windowless Steam host using Valve's own
installed Steam engine; the first time you try an anti-cheat title on the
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

## Every game launches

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
