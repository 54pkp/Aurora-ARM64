<p align="center">
  <img src="docs/media/aurora-banner.png" alt="Aurora 掌机版" width="100%">
</p>

<p align="center">
  <a href="README.md" title="切换到英文版"><img src="docs/media/readme-en.svg" width="136" height="34" alt="English"></a>
</p>

# Aurora · Odin 3 / Linux ARM64

面向 **AYN Odin 3 和 Armada Linux** 的独立游戏模式。目标是从开机、登录、选游戏到游玩、呼出快捷菜单和休眠恢复，日常只用 Aurora。主界面使用 Rust 和 egui，游戏优先走原生 Wayland，按需使用 Xwayland、FEX、Wine 或 Proton。

**开发预览 · 2026-12-16 18:15（北京时间）** · [整体进度](#整体进度) · [各模块进展](#各模块进展) · [试运行](#linux-arm64-分支) · [ARM64 构建](https://github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml) · [上游项目](#上游项目)

**《VVVVVV》、《TUNIC》以及经授权官方 Steam 交接的《讨鬼传 2》均已在奥丁 3 无 Gamescope 原生 Sway Vulkan 120 Hz 内屏全屏运行。** 首轮 17 项实体屏失败已全部清零（17/17 通过）。在完整端到端回归验收完成前仍建议保留原有启动入口。

## 整体进度

**上游功能移植**方面，[19 项上游功能](docs/odin3-core-coverage.zh-CN.md)在 ARM64 源码中已有入口或实现，涵盖登录、库管理、游戏启动和云存档等。各项完整流程仍需验收。上游明确未支持远程畅玩和游戏录制。

**掌机游戏模式**的[首轮实体屏复测](docs/odin3-game-mode.zh-CN.md#2026-12-15-实体屏复测)使用[构建 `2a5005a`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49537374552)，临时禁用 Gamescope WSI 图层并指定简体中文。

[构建 `7bc2aea`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49561785978) 的 ARM64 测试有 1469 项通过，3 项忽略。新版在 120 Hz 内屏启动时，自动登录早于网络就绪而失败。手动重试一次后，Aurora 识别到 SD 卡 109 条安装记录、机身 13 条。卡上有一张原声带，游戏库的「已安装」显示 121 款游戏。

**本轮实机结果**　首轮已冻结 86 个独立场景（58 通过、17 失败、8 受阻、3 观察）。第二轮在 Odin 3 真实 120 Hz 内屏上（独立 Sway / Sway Vulkan，零 Gamescope、零 DSI 报错）对 17 项失败场景逐一复测，**现已 17/17（100%）全部通过并清零**：`A04`、`B03`、`C05`、`D02`、`D04`、`D05`、`D07`、`E02`、`E03`、`F02`、`H09`、`I02`、`K06`、`K07`、`K09`、`L12`、`P04`。清理残留 `STEAM_MULTIPLE_XWAYLANDS` / `GAMESCOPE_*` 环境变量并为真实（非 1×1 占位）`steam_app_*` 窗口增加自动置顶全屏后，`D05`《讨鬼传 2》经授权交接官方 Steam 无需人工干预自动全屏进入 1920×1080 画面，优雅退出后自动还原 Aurora 焦点并弹出 `D07` 云同步退出确认，退出后零残留（`G04`）。同机 120 Hz 实屏基准中，**Sway Vulkan（`--drm --vulkan --lab-on`）** 达成 **待机 100%（51/51）** 与 **《VVVVVV》98.04%（50/51）硬件直接扫描输出**（`rotation_mask=8`、`1920×1080` XR24 UBWC、`sway` 0.2% CPU / 77.7 MB RSS），QAM 性能页实屏直出读数（`W23`）、《TUNIC》原生 Wine Wayland（`PROTON_ENABLE_WAYLAND=1`，`xdg_shell` 零 Xwayland、`sway` 0.3% CPU、干净退出零残留，`W04`/`G01b`）、PipeWire 音量与静音（`0.48 [MUTED] → 0.48`）及 3 路输出与 DSI 背光（`3072 → 3277 → 3072`）实时同步（`S01`）全部通过，并修复了高通 `qcom-battmgr` 满电误报 `72.4 W`（实显 `100% · 已充满 · 26.0 °C`）。同机 **KWin Wayland 6.8.4（`--odin-kwin --drm`）** 保持 GPU 合成（`0/5`、`rotation_mask=1`、`AR30`、227.4 MB RSS）。下表的 118 项按完整流程独立计数，不与局部复测混算。

**开发构建**　[构建 `d78c297`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49721748834) 已 100% 绿灯通过 `Linux ARM64` 工作流（零编译警告），新增 `wave24` 云存档覆盖前备份（`G15`/`G16`）、QAM 补帧状态（`W16`）、Wine Cellar 活跃工具保护（`P05`），以及 `wave25` 零 DPMS 休眠唤醒恢复（`S07`）与手柄热插拔/Guide 组合键加固（`G07`–`G10`）。这些新代码路径在实机验证前均不计入通过。本批最新合入 `wave20–wave23`（`S03`/`S08`/`S09` 设置/电源取消守卫/外设热插拔、`D03`/`D04`/`P08`/`P10` Decky 5 元组持久授权绑定、单插件故障隔离与 NPU 只读锁、`W05`/`W16` `tools/odin3_compositor_bench.py` 与 `framegen_status.rs` LSFG-VK 只读守卫、`C07`/`C08` 离线拼音 OSK 与敏感字段锁定、`L03`/`L05` 本地收藏夹与非 Steam 快捷方式、`G02a`/`G05` 普通故障禁升级 Steam 诊断，以及 `D05` Gamescope 环境变量清理与自动置顶修复）。掌机上继续保留首轮基线 `7bc2aea`、官方游戏模式及原启动入口作为回退路径。

**当前限制**　第二轮 17 项失败清零后的完整回归、KWin 与 Sway Vulkan 同场景帧时间与功耗 A/B 对照（`W05`）、`P05` 实机休眠唤醒（`S07`）、《TUNIC》Steamworks 兼容、Decky 插件真实写入流（`P01a–P10`）及云存档冲突实机处理（`G16`）仍待继续验证。[查看本轮实机记录](docs/odin3-game-mode.zh-CN.md#新版实机广测)。

<!-- odin3-progress:begin -->

**整体验收进度为 41/118（34.7%）。** 另有 56 项开发中，2 项待测，19 项存在已知缺口。

| 模块 | 合计 | 实机已验证 | 开发中 | 未测 | 缺口 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 构建、会话与回退 | 7 | 4 | 1 | 1 | 1 |
| Wayland、直出与 HDR | 23 | 12 | 10 | 0 | 1 |
| 账号、离线与中文 | 11 | 5 | 6 | 0 | 0 |
| 首页、游戏库与安装 | 11 | 7 | 4 | 0 | 0 |
| 游戏启动、叠加层与云存档 | 17 | 5 | 10 | 1 | 1 |
| 手柄与游戏内键盘 | 5 | 0 | 5 | 0 | 0 |
| 系统、性能与休眠 | 9 | 4 | 5 | 0 | 0 |
| 商店、社交与社区 | 8 | 0 | 8 | 0 | 0 |
| Decky Loader 与界面宿主 | 6 | 3 | 3 | 0 | 0 |
| 插件功能与跨插件配合 | 21 | 1 | 4 | 0 | 16 |
| **合计** | 118 | 41 | 56 | 2 | 19 |

按[游戏模式验收清单](docs/odin3-game-mode.zh-CN.md)逐行等权统计。只有整行通过才计入分子，含明确标注的掌机隔离测试。另列的 7 条历史基线与构建记录不参与计算。该比例衡量验证覆盖率，无法推算剩余工时或可玩游戏比例。

<!-- odin3-progress:end -->

## 各模块进展

[开发分支](https://github.com/54pkp/Aurora-ARM64/tree/codex/linux-arm64)以 Odin 3 为目标设备。点击下表中的模块名查看详细记录。

| 模块 | 已实现或已观察到的行为 | 下一项验收 |
| --- | --- | --- |
| [构建与会话](docs/odin3-wayland.zh-CN.md) | 重启后通过标准 Sway 进入 120 Hz 中文界面。此前切换会话曾导致内屏黑屏和显示提交超时 | 复测会话切换、回退和注销 |
| [显示与原生直出](docs/odin3-compositors.zh-CN.md#odin-3-首轮内屏实测) | 当前重点测试 Sway Vulkan。内屏硬件旋转实验中，普通横屏测试缓冲在菜单前 149/149 帧直出，打开时 0/105，关闭后恢复到 213/213 | 补齐 KWin 实体屏对照、真实游戏帧时间和功耗，再决定最终合成器 |
| [自动 HDR 与补帧](docs/odin3-hdr.zh-CN.md) | Sway Vulkan 与 KWin 的虚拟输出均声明 PQ 输入支持。两者在 LSFG 与 SGSR 同时启用时均可打开插件并归还测试窗口焦点 | 同帧核对内屏 HDR 色彩、实际补帧和直接扫描输出 |
| [账号与中文](docs/odin3-keyboard-research.zh-CN.md) | 早期构建已完成扫码登录。实机库内离线拼音输入 `nihao` 可选「你好」，能双向翻页，取消后续拼音会保留已提交文字 | 核对开机网络延迟下的自动登录和游戏输入 |
| [游戏库与存储](docs/odin3-library.zh-CN.md) | 第二轮实体屏已验证存储页完整可用空间（`B03`：SD 卡 `145.7 GB` / 机身 `47.2 GB`）、机身 Btrfs 子卷可选（`I02`）及原声带 `steamapps/music` 识别（`L12`：SD 卡 `108 款游戏 · 1 个原声音轨`，已安装 `121`，《还愿》原声带详情仅显示「浏览文件」及真实音乐路径） | 验证双盘游戏移动及下载队列取消/续传 |
| [游戏启动与兼容](docs/odin3-launch-check.zh-CN.md) | 第二轮实体屏已验证《VVVVVV》（SD 卡 FEX 原生 Wayland，`E02`/`E03`）与《TUNIC》（机身 Proton 11.0 CachyOS ARM64 + FEX，零官方 Steam）均进入可交互标题并干净退出、零残留进程；单游戏兼容页列出 Proton 10/11/ARM64 及 Wine Cellar `GE-Proton11-7-aarch64` | 修复《TUNIC》退出误报窗口校验 toast，并验证真实游戏直出 |
| [官方 Steam 启动](crates/client/src/launch/steam_watch.rs) | 第二轮已验证交接确认框明确说明可能打开官方窗口与云同步、默认焦点在取消、单次有效（`D02`）；重连后旧退出请求失效保护（`D07`）已并入 | 实机复核 `D07` 退出保护，获单次确认后再测 `D05`《讨鬼传 2》 |
| [Windows 游戏兼容组件](crates/steamclient/src/lib.rs) | Aurora 自研的 32 位和 64 位 Windows 组件在较早版本中各通过 33 项离线测试，常规 ARM64 包未包含这两份 DLL。新增[离线工具](tools/odin3-guest-pair.py)比对配对文件、架构与来源记录 | 核对宿主与逐游戏选择，再验证 Proton 下实际加载 |
| [手柄与输入](docs/odin3-pad-progress.zh-CN.md) | 第二轮实体屏已验证随附标准手柄模板中文标题（`F02`）及 InputPlumber 只读陀螺仪诊断（`F04`：`Virtual target (Xbox 360) has no motion sensor · Active target: deck-uhid, xb360`），并保留《VVVVVV》与《TUNIC》手柄输入 | 热插拔、重映射、触控、震动和焦点归还 |
| [系统与休眠](docs/odin3-resume.zh-CN.md) | 第二轮实体屏已验证 `模式 · Odin 3 游戏模式`（`H09`）、「系统电源」菜单（`P04`）、QAM 音频/音量快控及 QAM 性能与显示页（`0.8 W`、CPU/GPU 温度、`120 Hz · SDR`、`Sway GLES2`）；`P05` 零 DPMS 休眠恢复已合入 | 实机核对休眠唤醒与内屏 DSI 稳定性 |
| [云存档](docs/odin3-cloud-chat.zh-CN.md) | 更换 SD 卡后，即使新卡同名存档与云端一致，也会复核原待传版本。查看待传列表不会启动上传 | 用两个库的隔离样本检查冲突处理和取消 |
| [商店与社区](docs/odin3-core-coverage.zh-CN.md) | 第二轮实体屏已验证商店免费价格中文化（`C05`：显示「免费」、付费 DLC 金额与「已在库中」），以及多段拼音搜索与焦点恢复。好友、新闻和直播列表均可加载 | 核对断线重连、通知与完整聊天流程 |
| [Decky Loader](docs/odin3-decky-host.zh-CN.md) | 第二轮实体屏已验证拒绝后抑制重复弹窗与单次返回退出（`K06`），以及 `LSFG-VK + SGSR` 默认拒绝、`始终允许` 复用与「已保存的权限」逐项撤销后再次询问（`K07`）。`Odin3 NPU Power 0.1.1` 保持全程只读 | 验证插件安装/升级生命周期及未知第三方插件隔离 |
| [插件兼容性](docs/odin3-decky-compat.zh-CN.md) | 第二轮实体屏已验证 Wine Cellar 0.1.7（`K09`）：默认启用校验本机桥，默认拒绝，授权后实时列出 FEX 后端 4 个真实兼容层（`GE-Proton11-7-aarch64`、`GE-Proton9-10`、`GE-Proton10-34`、`Armada Proton 11.0`）并禁用写入；NPU Power 保持只读，LSFG 渲染 `120.13 Hz` | 验证其余 Armada 插件及未知第三方插件隔离 |

更新[验收清单](docs/odin3-game-mode.zh-CN.md)后运行 `python tools/odin3-progress.py`，可同步生成中英文进度表。加上 `--check` 只检查两份表格，不修改文件。

## Linux ARM64 分支

从 `codex/linux-arm64` 分支[成功的 Linux ARM64 构建](https://github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml)下载 `Aurora-Linux-aarch64`，将外层 ZIP 解到空目录。在 ARM64 Linux 桌面中进入该目录，运行下列命令校验归档并预览简中界面。

```sh
sha256sum -c Aurora-Linux-aarch64.tar.gz.sha256 &&
tar -xzf Aurora-Linux-aarch64.tar.gz &&
cd Aurora-Linux-aarch64 &&
./aurora --separate --demo --no-local --no-auto-login --lang=zh-CN --steam-deck=window
```

同时使用 `--demo --no-local --no-auto-login` 时，Aurora 使用临时设置，跳过已保存账号和本机游戏库扫描，并停用在线封面与商店请求。部分封面可能留空，其他系统服务仍可联网。预览英文可用 `--lang=en`。

### Odin 3 独立会话

- 退出演示后，运行 `./launch-aurora --no-auto-login` 选择账号。直接运行 `./launch-aurora` 会按已保存的登录设置正式启动。未指定或保存有效语言时才默认使用简体中文。独立会话、合成器与控制器守护的要求见[Wayland 部署说明](docs/odin3-wayland.zh-CN.md)。基础 CI 产物与测试使用的掌机整包分开提供依赖，构建不会改写默认会话。
- 控制器使用系统 SDL3，只有独立实体会话才启用 InputPlumber 手柄守护。X11 需要 `libxkbcommon-x11.so.0`。游戏内网页助手使用 WebKitGTK 4.1 或 4.0。Decky 插件界面另用隔离的 GTK 4 与 WebKitGTK 6.0，[运行依赖](docs/odin3-decky-host.zh-CN.md)和[拼音许可](apps/desktop/src/bigpicture/pinyin/NOTICE.txt)可独立核对。
- ARM64 构建不打包或自动查找 `steamhost`。Aurora 直接处理登录与游戏库。确有官方组件要求的游戏须说明原因，逐次确认后才能切换官方界面。详见[启动策略](docs/odin3-launch-research.zh-CN.md)。

## 上游项目

以下是上游 Aurora 桌面版的功能、下载和基准测试，适用于桌面 Linux 和 Windows。Odin 3 的安装步骤和测试结果请查阅上方的 [ARM64 分支](#linux-arm64-分支)和[各模块进展](#各模块进展)。

<p align="center">
  <a href="https://auroraclient.eu/"><b>上游官网</b></a> ·
  <a href="#截图"><b>截图</b></a> ·
  <a href="#常见问题"><b>常见问题</b></a> ·
  <a href="#基准测试"><b>基准测试</b></a> ·
  <a href="#下载"><b>下载</b></a> ·
  <a href="#功能状态"><b>功能状态</b></a> ·
  <a href="CHANGELOG.md"><b>更新日志</b></a>
</p>

<p align="center">
  <a href="https://github.com/mollie2999/Aurora/releases/latest"><img alt="上游最新版本" src="https://img.shields.io/github/v/release/mollie2999/Aurora?style=flat-square&color=F07A4A"></a>
  <img alt="Linux 和 Windows" src="https://img.shields.io/badge/Linux%20%C2%B7%20Windows-F07A4A?style=flat-square">
  <img alt="MIT 许可证" src="https://img.shields.io/badge/license-MIT-2FB36B?style=flat-square">
</p>

<p align="center">
  <img src="docs/media/startup-race.gif" alt="官方 Steam 客户端与 Aurora 在 Linux 桌面上的启动速度实时对比" width="100%">
</p>

**Aurora 是一款用 Rust 编写的原生 Steam 客户端，面向 Linux 和 Windows，主打快速启动和低资源占用。**

上游桌面版不内嵌 Chromium，也无需在后台运行多个 `steamwebhelper` 进程。Aurora 使用 [egui](https://github.com/emilk/egui)，在**单个进程**中通过 GPU 原生绘制商店、游戏库、下载、好友与聊天、创意工坊、Steam 家庭、库存、Steam 云、Shift+Tab 游戏内叠加界面，以及大屏幕模式和 Steam Deck 界面。

在上游的桌面电脑测试中，Aurora 启动后 **0.18 秒**就显示了第一个窗口。空闲时，Aurora 约占用 **150 MB** 内存，官方 Steam 客户端约占用 **1.6 GB**。这些结果仅供了解桌面版表现，Odin 3 的实测情况请参阅上方的分支记录。

- **Linux 版原生支持 Wayland 和 X11**，可为每款游戏单独选择 Proton 版本，并提供 Vulkan 游戏内叠加界面（Shift+Tab）、无窗口 Steam 主机、系统托盘和桌面通知。上游提供 Arch、Debian/Ubuntu、Fedora 和 Windows 安装包，以及适用于 SteamOS 和 Bazzite 的 AppImage。
- **大屏幕模式和 Steam Deck 界面**采用全屏布局，以手柄操作为主，带有快捷菜单。可用 `aurora --bigpicture` 或 `aurora --steam-deck` 启动。
- Aurora 支持**自定义主题和 Rhai 插件**。主题采用声明式设计，内置 Native Adwaita 和 Aurora Desktop 两套主题。Rhai 插件在沙箱中运行。
- 运行 `aurora --demo` 即可**免登录体验**，使用示例数据浏览界面，无需输入 Steam 账号信息。

Aurora 最初基于 madonchik123 开发的 [SteamInRust](https://github.com/madonchik123/SteamInRust)，后来发展为支持 Linux 和 Windows 的跨平台客户端。这是一个免费的非官方开源项目，采用 MIT 许可证。

## 截图

<table>
  <tr>
    <td width="50%">
      <img src="docs/media/library.png" alt="Aurora 桌面版游戏库中的最新动态、继续游戏和侧栏筛选器">
      <p align="center"><sub><b>桌面版游戏库</b> · 原生界面响应迅速，支持收藏夹、筛选和查看最新动态</sub></p>
    </td>
    <td width="50%">
      <img src="docs/media/big-picture.png" alt="Aurora 的大屏幕模式和 Steam Deck 游戏模式界面">
      <p align="center"><sub><b>大屏幕模式与 Steam Deck 游戏模式</b> · 可用手柄或键盘在全屏界面中导航</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/media/store.png" alt="Aurora 原生商店中的《Hades》页面">
      <p align="center"><sub><b>原生商店</b> · 预告片、探索队列、点数商店、标签和评测</sub></p>
    </td>
    <td width="50%">
      <img src="docs/media/downloads.png" alt="Aurora 下载管理器分别显示网络速度和磁盘速度">
      <p align="center"><sub><b>下载管理</b> · 游戏内容包（Depot）支持断点续传，分别显示网络和磁盘速度</sub></p>
    </td>
  </tr>
</table>

<sub>以上截图来自上游 Aurora <code>1.0.0-rc4</code>。使用 <code>aurora --demo</code> 启动后，界面会显示示例账号数据，无需登录。</sub>

## 常见问题

### 用 Steam 账号登录 Aurora 安全吗？

上游项目认为这种登录方式是安全的。按其说明，Aurora 采用与官方 Steam 桌面客户端和 Steam 手机应用相同的身份验证协议，可通过密码、Steam 令牌（Steam Guard）或二维码直接向 Valve 验证身份。登录凭据保存在本机用户的私有存储区中，只会发送给 Steam。

上游还表示，全部源代码采用 MIT 许可证，**不收集遥测数据**。除 Steam 外，上游列出的外部服务只有三项。Aurora 会在检查更新时访问 GitHub，查询赠礼地区时访问汇率服务。只有你提供自己的 API 密钥后，Aurora 才会按需访问 IsThereAnyDeal。你可以先运行 `aurora --demo`，无需登录即可体验各项功能。

### 用 Aurora 玩采用 VAC、Easy Anti-Cheat 或 BattlEye 的游戏有封禁风险吗？

据上游说明，Aurora 不会修改游戏，也不会向反作弊程序注入代码。Linux 桌面版默认通过无窗口 Steam 主机调用本机已安装的 Valve Steam 引擎来启动游戏。

上游明确提示，**游戏可能无法启动，玩家可能被踢出对局，账号也可能被封禁**。首次通过无窗口主机启动带有反作弊机制的游戏时，Aurora 会显示风险提示。你也可以选择通过官方 Steam 客户端的标准界面启动这类游戏。

### 为什么在 Linux 上仍需安装 Steam？

上游桌面版会复用本机 Steam 安装目录中的 **Proton** 和着色器缓存，还会通过无窗口 Steam 主机调用 Valve 的 Steamworks 和 DRM 引擎。无需打开 Valve 基于 Chromium 的桌面界面，也无需让它在后台运行。按上游的桌面测试结果，这样可节省约 1.5 GB 内存，减少约 27 个进程。

### Aurora 和 SteamInRust 有什么区别？

Aurora 基于 madonchik123 的 [SteamInRust](https://github.com/madonchik123/SteamInRust) 开发，沿用了 Rust 和 egui 的技术基础，并扩展为 Linux 和 Windows 双平台客户端。

Aurora 在 Linux 上支持 Wayland 和 X11，可为每款游戏单独选择 Proton 版本，也可通过 Shift+Tab 调出 Vulkan 游戏内叠加界面。上游新增的无窗口 Steam 主机可用于启动原生游戏和采用 SteamStub DRM 的游戏。

其他新增功能包括大屏幕模式、Steam Deck 游戏模式、Steam 家庭、Steam Input 手柄设置、观看 Steam 直播、声明式主题引擎和 4 种界面语言。上游还加强了安全防护，并为 Linux 和 Windows 提供原生安装包。

### Aurora 能绕过 Steam DRM 或运行未经授权的游戏吗？

不能。按上游说明，游戏所有权或 DRM 验证未通过时，Aurora 会拒绝启动游戏。对于原生游戏和采用 SteamStub DRM 的游戏，Valve 的引擎会核验当前登录的 Steam 账号是否拥有授权。

## 上游的游戏启动方式

当 Aurora 在线且无窗口 Steam 主机可用时，上游桌面版默认通过该主机启动已安装的 Steam 游戏。主机会调用本机已安装的 Steam 引擎，提供 Steamworks 功能并核验游戏所有权。

在 Linux 上，如果同一款游戏的 Linux 原生版和 Windows 版都已安装，Aurora 默认启动 Linux 原生版。你可以在该游戏的 **管理 › 兼容性** 中改用 Proton，也可以指定 Proton 版本。在 Windows 上，游戏以原生方式运行。

首次通过无窗口 Steam 主机启动带有反作弊机制的游戏时，Aurora 会请你确认已了解启动失败、被踢出对局或账号被封禁的风险。对于需要官方 Steam 客户端的游戏，你仍可选择使用官方客户端。无窗口主机不可用时，部分兼容的游戏也能启动。

## 基准测试

上游于 **2026 年 11 月 25 日**在同一台 PC 上使用同一个 Steam 账号，对比了 **Aurora 1.0.0-rc4** 和官方 Steam 客户端（构建号 `1792618285`，原版，已停用所有模组）。测试机配备 AMD Ryzen 7 5700X、16 GB 内存和 NVIDIA GeForce RTX 5070，运行 CachyOS，使用 GNOME 的 Wayland 会话。每项测试先预热一次，再取 3 次正式测量的中位数。

| 指标 | Steam | Aurora 1.0.0-rc4 | 差异 |
| --- | ---: | ---: | ---: |
| 从启动到首个窗口出现 | 3.41 s | **0.18 s** | **Steam 耗时是 Aurora 的 19 倍** |
| 从启动到已登录的主窗口出现 | 5.55 s | **2.18 s** | **Steam 耗时是 Aurora 的 2.5 倍** |
| 空闲内存占用（所有进程的 PSS 合计） | 1,637 MB | **150 MB** | **Steam 占用是 Aurora 的 10.9 倍** |
| 空闲 CPU 占用 | 单核的 14.1 %（12.2–16.9 %） | **0.3 %** | **Steam 占用是 Aurora 的 43 倍** |
| 运行中的进程数 | 28 | **1** | **Aurora 只运行一个进程** |
| 程序大小（不含游戏和缓存） | 2,217 MB | **63 MB** | **Steam 体积是 Aurora 的 35 倍** |

两个客户端均在启动时自动登录。主窗口打开 45 秒后测量空闲内存占用，再测量随后 30 秒内的空闲 CPU 占用。Steam 的程序大小不含游戏、用户数据、缓存、兼容性工具和模组。Aurora 的程序大小包括 `aurora`、`steamhost`、Linux 上的 Vulkan 叠加层和两个 Windows 版 `steamclient` DLL。在 Linux 上，Aurora 仍需要本机安装 Steam，才能使用 Proton 和 Steam 宿主程序。

完整的测试方法、脚本和每次测量的结果见 [docs/benchmarks-linux.md](docs/benchmarks-linux.md)。

## 下载

可从上游的 [GitHub Releases](https://github.com/mollie2999/Aurora/releases/latest) 下载最新版本。

| 文件 | 适用平台和安装方式 |
| --- | --- |
| `Aurora-<version>-x86_64.AppImage` | **Linux x86_64（AppImage）** — 适用于 SteamOS、Bazzite 和不可变发行版的便携版，支持通过 [Gear Lever](https://mijorus.it/projects/gearlever/) 和 `.zsync` 更新 |
| `aurora-bin-<version>-1-x86_64.pkg.tar.zst` | **Arch Linux / CachyOS / EndeavourOS** — `sudo pacman -U ./aurora-bin-….pkg.tar.zst`（另附 `PKGBUILD`） |
| `aurora_<version>_amd64.deb` | **Debian、Ubuntu 22.04+、Linux Mint、Pop!_OS** — `sudo apt install ./aurora_…_amd64.deb` |
| `aurora-<version>-1.x86_64.rpm` | **Fedora、openSUSE 和基于 RHEL 的发行版** — `sudo dnf install ./aurora-….rpm` |
| `Aurora-Linux-x86_64.tar.gz` | **通用 Linux x86_64 版** — 解压后运行 `./aurora` |
| `Aurora-<version>-x86_64.flatpak` | **实验性 Flatpak 版** — `flatpak install --user ./Aurora-….flatpak`（待版本成熟后计划提交至 Flathub） |
| `Aurora-Setup-<version>.exe` | **Windows 10 / 11（64 位）** — 为当前用户安装，支持自动更新 |
| `Aurora-<version>-portable.zip` | **Windows 10 / 11（64 位）** — 便携压缩包，无需安装 |

> **Flatpak 使用说明**
>
> 实验性 Flatpak 版单独保存设置和游戏库数据。随包提供的 `steamhost` 辅助程序在无界面启动游戏时需要访问 Valve 的 Steam 引擎。为更好地配合宿主系统上的 Steam、Proton 和游戏内叠加界面，建议使用原生软件包或 AppImage。

在 Linux 上播放商店预告片需要 `ffmpeg`，播放声音还需要 `libpulse`。

## 功能状态

下表以上游 Aurora 为准，对照 Valve 在 Windows 和 Linux 上的 Steam 桌面客户端，列出各项功能的支持程度。

**0** 不支持 · **0.25** 支持有限 · **0.5** 可用但仍有较大缺口 · **0.75** 覆盖大多数常见操作 · **1** 覆盖 Aurora 为该功能设定的全部目标操作。

表中注明了哪些功能不在开发范围内、哪些操作会转到浏览器，以及哪些功能依赖 Steam。实际兼容性因游戏、平台和软件包而异。

| Steam 桌面版功能 | Aurora 评分（满分 1） | 支持范围与限制 |
| --- | ---: | --- |
| 登录与账号 | 1 | 支持密码登录、Steam 令牌、扫码登录和保存账号。更改敏感账号信息时会打开 Steam 网站。 |
| Steam 家庭 | 0.75 | 支持共享游戏库、创建家庭、发送邀请和管理成员。家长控制和购买请求通过 Steam 网站处理。 |
| 离线模式与重新连接 | 0.75 | 可缓存游戏库、离线启动受支持的游戏，并在网络恢复后自动重连。Steam 如何处理上报的离线游玩时长尚未得到确认。 |
| 游戏库与收藏夹 | 0.75 | 支持搜索、筛选、非 Steam 快捷方式、同步静态收藏夹，也可隐藏“最新动态”栏。Steam 动态收藏夹仅供查看。 |
| 下载、安装与存储 | 1 | 支持下载队列、断点续传、拖动排序、定时更新、验证文件、迁移游戏库、备份与恢复。局域网游戏传输不在 Aurora 的开发范围内。 |
| 商店与购买 | 1 | 支持搜索、观看预告片、管理愿望单、浏览探索队列和点数商店，以及撰写评测。付款在 Steam 网站上完成。 |
| 好友与聊天 | 0.75 | 支持好友列表、在线状态、邀请、私信和群组文字聊天。群聊中可见语音频道，暂不支持语音通话。 |
| 社区 | 0.75 | 支持查看动态、编辑个人资料、浏览游戏社区中心、指南和讨论。部分社区操作仍会打开 Steam 网站。 |
| 创意工坊 | 0.75 | 支持浏览、订阅和下载模组。发布功能仅支持通过游戏内 API 上传单个文件。 |
| 库存、交易与社区市场 | 0.5 | 可查看库存、查询价格、上架物品和发送基本交易报价。查看收到的交易报价和浏览市场时会打开 Steam 网站。 |
| Steam 云 | 1 | 可按游戏同步存档、借助本地备份解决冲突，也可查看和删除云端存档。 |
| 游戏启动与 Proton | 1 | 支持启动 Linux 原生游戏，也可为每款游戏单独选择 Proton 版本。如果无窗口 Steam 宿主程序可用，Aurora 默认通过它启动游戏。首次启动带有反作弊机制的游戏时会显示警告。 |
| 游戏内 Steam 功能 | 0.75 | 在受支持的启动方式下可使用成就、统计数据、大厅等 Steamworks 功能。Aurora 自行实现的版本尚缺少现代多人游戏所需的 Steam 数据报中继（Steam Datagram Relay）。 |
| Steam 输入 | 0.5 | 支持测试和校准控制器、为单款游戏指定控制器设置、使用社区布局和编辑按键绑定。游戏内的实际支持情况取决于游戏和启动方式。 |
| Shift+Tab 叠加界面 | 1 | 在受支持的 Windows 游戏中直接渲染，Linux 上则通过 Vulkan 层渲染。部分启动方式会改用独立窗口。提供笔记、截图和帧率计数器。游戏内浏览器不在 Aurora 的开发范围内。 |
| 桌面集成 | 0.75 | 在 Windows 和受支持的 Linux 桌面环境中提供桌面通知和托盘菜单。仅 Windows 支持将 Aurora 注册为 `steam://` 链接的默认打开程序。 |
| 设置、语言与更新 | 0.75 | 上游界面提供英语、法语、西班牙语和俄语。Windows 安装版支持自动更新，Linux AppImage 版可通过 Gear Lever 或 `.zsync` 更新。 |
| Steam 直播 | 0.25 | 在 Linux 上可使用 Aurora 观看直播。无法发起直播。 |
| 大屏幕模式 | 0.75 | 可全屏使用游戏库、商店、下载、好友、文字聊天和设置，并支持控制器和键盘导航。 |
| 远程畅玩 | 0 | 不支持游戏串流和远程同乐。 |
| 游戏录制 | 0 | 不支持录制游戏片段。 |

点击显示器图标、使用应用菜单，或在 Aurora 窗口获得焦点时按下控制器的 Guide 键，即可打开大屏幕模式。也可以运行 `aurora --bigpicture`。若要以窗口模式打开，请使用 `--bigpicture=window`。

在桌面上体验 Aurora 的 Steam Deck 界面，可运行 `aurora --steam-deck`（全屏）或 `aurora --steam-deck=window`（窗口模式）。大屏幕模式获得焦点后，按 `F2` 或点击 **Quick Access**（快速访问）即可打开快捷面板。按 `Esc` 返回，按 `F1` 打开主菜单，按 `F11` 切换全屏。预览界面沿用日常使用的 Aurora 游戏库和设置，不会模拟 Steam Deck 硬件、将当前会话标记为 SteamOS 会话或启用系统级控制功能。

游戏内 API 的详细支持情况见 [Steamworks 兼容性说明](docs/steam-compatibility.md)，历次版本更新见[更新日志](CHANGELOG.md)。

## 从源码构建

需要安装 [Rust](https://rustup.rs)。Linux 用户还需安装 libudev 开发包，Debian 和 Ubuntu 上的包名为 `libudev-dev`。

```sh
git clone https://github.com/mollie2999/Aurora.git
cd Aurora
cargo build --release -p aurora -p steamhost
target/release/aurora            # 使用自己的账号登录
target/release/aurora --demo     # 使用示例数据，无需登录
```

通过 Proton 运行的游戏会加载 Windows 版 `steamclient` DLL。这些 DLL 由 CI（`.github/workflows/build.yml`）构建，请从发布包中将它们复制到 `aurora` 所在的目录。

## 致谢

本项目基于 madonchik123 开发的 [SteamInRust](https://github.com/madonchik123/SteamInRust) 构建。字体采用 [Geist](https://github.com/vercel/geist-font) 和 [Inter](https://rsms.me/inter/)（OFL 许可证），图标采用 [Phosphor](https://phosphoricons.com)（MIT 许可证）。协议定义来自 [SteamDatabase/Protobufs](https://github.com/SteamDatabase/Protobufs)，价格历史数据来自 [IsThereAnyDeal](https://isthereanydeal.com)。

## 许可证

本项目采用 [MIT 许可证](LICENSE)。这是一个非官方项目，与 Valve 无关联。Steam 是 Valve Corporation 的商标。
