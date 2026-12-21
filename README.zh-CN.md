<p align="center">
  <img src="docs/media/aurora-banner.png" alt="Aurora 掌机版" width="100%">
</p>

<p align="center">
  <a href="README.md" title="切换到英文版"><img src="docs/media/readme-en.svg" width="136" height="34" alt="English"></a>
</p>

# Aurora · Odin 3 / Linux ARM64

面向 **AYN Odin 3 和 Armada Linux** 的独立游戏模式：登录、选游戏、启动、呼出游戏内菜单和休眠恢复。主界面使用 Rust 和 egui；游戏优先走原生 Wayland，按需使用 Xwayland、FEX、Wine 或 Proton。

**开发预览 · 2026-12-21 18:04（北京时间）** · [最新进展](#最新进展) · [整体进度](#整体进度) · [1:1 验收](#steam-官方游戏模式-11-验收表) · [各模块进展](#各模块进展) · [试运行](#linux-arm64-分支) · [ARM64 构建](https://github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml) · [上游项目](#上游项目)

## 最新进展

**2026-12-21 · 18:04（北京时间）**

W177 桥接 P0 已合入 `main`，在掌机实机可见生效；W186 P1 v2 于 17:54 合入，首轮 CI 因缺 i18n 字符串失败，修复 `5bff2921` 已 push、CI 运行中；P2 已有合并候选。gap 场景 mock **535/537**；掌机 QA W1–W7 已累计 256 有效，仍**没有 Aurora UI 的 gap ≤2%**。27 项 1:1 计数不变。

| 方向 | 状态（18:04 北京时间） | 下一步 |
| --- | --- | --- |
| **gap 场景 mock**（537；W170 冻结 broad non-art，2%） | **535/537**。gap16-17 **10,888/599,278 = 1.8169%**、gap16-22 **12,362/636,744 = 1.9414%** 通过（已独立复核）；gap16-20 **25,278/876,042 = 2.8855%**、gap16-21 **22,689/818,642 = 2.7715%** 未过。 | 收掉最后 2 张（Home 新闻 / Steam 商店）。仅离线 mock。 |
| **桥接 P0**（W177） | [`bf373a54`](https://github.com/54pkp/Aurora-ARM64/commit/bf373a5445a4332a04d6c9d4943e2de6220be501) 已合 main；[CI 50765212475](https://github.com/54pkp/Aurora-ARM64/actions/runs/50765212475) success；QA 候选已部署。**W6/W7 实机确认 P0 生效**：已安装 119 / 非STEAM 17 / 最爱 190 对齐官方，默认排序最近，排序菜单 10 项，LaunchPopup，本地 playtime 记录；W7b in-game 键位无 overlay/QAM 且 7 张全过 2%。 | 处理或拍板 W6/W7 问题：离线启动弹「连接错误」并吞首个输入；「最适合掌机 59」vs 2819；默认排序改变使库页像素分下降；详情活动下滚一步后停住。 |
| **桥接 P1 v2**（六包 + 三修复） | [`274fec34`](https://github.com/54pkp/Aurora-ARM64/commit/274fec3435666c3d50d257e70b318498f35b5ebe) 已合 main（27 文件，+1496/−219；含自建静态合集只读、稳定合集键、迟到截图回执修复）。首轮 [CI 50774735224](https://github.com/54pkp/Aurora-ARM64/actions/runs/50774735224) 于 18:00 **失败**：`every_language_covers_all_strings`（缺 6 条法语字符串）；i18n 修复 [`5bff2921`](https://github.com/54pkp/Aurora-ARM64/commit/5bff29216a30febe7b141a7fecdbe5ca2ef4492b) 于 18:01 合入，[CI 50775851569](https://github.com/54pkp/Aurora-ARM64/actions/runs/50775851569) 运行中。独立审计：可接受、不建议回滚；余 1 个中等问题（迟到失败回执不入本地账本）。 | 等 CI；部署；QA W8 同态对比。 |
| **桥接 P2**（四包） | 合并候选 `w186-p2-merged.patch`（117,841 B，`07a8b16f…`，13 文件，cargo check 退出 0）；独立审查：部分功能已接线，不等于 P2 全验收。17:59 另有 v2 补丁待报告。未合 main。 | 合并决策；实机验证。 |
| **掌机 QA**（W1–W7） | **256 有效 / 31 NA / 3 invalid / 247 未拍**。W7 在 `bf373a54`：+12 新 captured；W7b in-game 键位 7 张全过 2%（g17-07、g17-08、g17-11–15；0.0–1.81%，均 VVVVVV 标题/in-game 帧、不含 Aurora UI）。**Aurora UI 的 gap 0 个 ≤2%**；7 个同态项 0 个 ≤0.3%。W7：时长 1.2→1.3h（延迟生效），详情活动下滚不可达。 | W8：排序 A/B、「最适合掌机 59」、剩余设置页；247 未拍。 |
| **Steam 1:1 验收** | 27 项：**已完成 0 / 待测 20 / 未完成 1 / 疑似 6**。第 16 轮未测新 overlay 对。 | 官方参考图 × 奥丁 3 实拍 overlay。 |

**详情：** [2026-12-21 进展报告](docs/odin3-2026-12-21-progress.zh-CN.md)（gap16 表、W6/W7 QA、P1/P2 评审、证据文件名） · **此前逐日记录：** [English](docs/odin3-progress-history.md) · [简体中文](docs/odin3-progress-history.zh-CN.md)

## 整体进度

下面两张计数表由 `tools/odin3-progress.py` 从[场景清单](docs/odin3-game-mode.zh-CN.md)与[小功能明细](docs/odin3-features.zh-CN.md)生成，衡量验证覆盖率，不代表发布。运行 `python tools/odin3-progress.py` 同步两种语言；加 `--check` 只校验。

<!-- odin3-progress:begin -->

### 小功能验收

**小功能验收通过 611/842（72.6%）。** 9 项失败，194 项受阻，28 项未测。另有 3 项明确不支持，单独列出。

| 模块 | 计入范围 | 通过 | 失败 | 受阻 | 未测 | 排除 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 构建、会话与回退 | 41 | 37 | 1 | 3 | 0 | 0 |
| Wayland、直出与 HDR | 108 | 92 | 4 | 7 | 5 | 0 |
| 账号、离线与中文 | 84 | 77 | 0 | 7 | 0 | 0 |
| 首页、游戏库与安装 | 97 | 82 | 0 | 15 | 0 | 0 |
| 游戏启动、叠加层与云存档 | 112 | 84 | 1 | 23 | 4 | 3 |
| 手柄与游戏内键盘 | 40 | 25 | 2 | 9 | 4 | 0 |
| 系统、性能与休眠 | 82 | 65 | 0 | 15 | 2 | 0 |
| 商店、社交与社区 | 79 | 67 | 0 | 12 | 0 | 0 |
| Decky Loader 与界面宿主 | 40 | 35 | 0 | 5 | 0 | 0 |
| 插件功能与跨插件配合 | 159 | 47 | 1 | 98 | 13 | 0 |
| **合计** | 842 | 611 | 9 | 194 | 28 | 3 |

[逐项证据](docs/odin3-features.zh-CN.md)按历次构建的最新已知结果回填。范围内每项等权，设置保存与游戏内生效分别计数。原场景结论独立保留。

### 完整场景验收

**整体验收进度为 56/118（47.5%）。** 另有 42 项开发中，1 项待测，19 项存在已知缺口。

| 模块 | 合计 | 实机已验证 | 开发中 | 未测 | 缺口 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 构建、会话与回退 | 7 | 4 | 2 | 0 | 1 |
| Wayland、直出与 HDR | 23 | 15 | 7 | 0 | 1 |
| 账号、离线与中文 | 11 | 8 | 3 | 0 | 0 |
| 首页、游戏库与安装 | 11 | 7 | 4 | 0 | 0 |
| 游戏启动、叠加层与云存档 | 17 | 8 | 7 | 1 | 1 |
| 手柄与游戏内键盘 | 5 | 0 | 5 | 0 | 0 |
| 系统、性能与休眠 | 9 | 5 | 4 | 0 | 0 |
| 商店、社交与社区 | 8 | 3 | 5 | 0 | 0 |
| Decky Loader 与界面宿主 | 6 | 5 | 1 | 0 | 0 |
| 插件功能与跨插件配合 | 21 | 1 | 4 | 0 | 16 |
| **合计** | 118 | 56 | 42 | 1 | 19 |

按[游戏模式验收清单](docs/odin3-game-mode.zh-CN.md)逐行等权统计。按原场景的验收范围和状态计数，含明确标注的掌机隔离测试。另列的 7 条历史基线与构建记录不参与计算。该比例衡量验证覆盖率，无法推算剩余工时或可玩游戏比例。

<!-- odin3-progress:end -->

## Steam 官方游戏模式 1:1 验收表

**正式状态：27 项 — 已完成 0 · 待测 20 · 未完成 1 · 疑似 6。** 只认「官方参考图（奥丁 3 运行官方 Steam 客户端现场截取的 1920×1080 zh-CN 图）× 奥丁 3 实拍」同界面叠图；差异 ≤1% 才算通过。

**第 16 轮（2026-12-21）未测新的 overlay 对。** 最近一次测量是第 15 轮（2026-12-20，候选 `c5512adf`）：常规 23 对 0 通过；同游戏 The Witness 严格 0/±0 8/8 未通过。27 项状态自第 1 轮以来未变。

完整轮次表、27 项逐项清单、规则与依据：**[English ledger](docs/odin3-steam-1to1-acceptance.md) · [中文台账](docs/odin3-steam-1to1-acceptance.zh-CN.md)**。

## 各模块进展

[开发分支](https://github.com/54pkp/Aurora-ARM64/tree/codex/linux-arm64)以 Odin 3 为目标设备。各模块的详细测试记录（简中）见链接。

| 模块 | 状态 |
| --- | --- |
| [构建与会话](docs/odin3-wayland.zh-CN.md) | 标准 Sway 冷启动进入 120 Hz 中文界面；切换会话曾有黑屏历史。 |
| [显示与原生直出](docs/odin3-compositors.zh-CN.md#odin-3-首轮内屏实测) | Sway Vulkan：菜单前 149/149 帧直出，打开时 0/105，关闭后 213/213。 |
| [自动 HDR 与补帧](docs/odin3-hdr.zh-CN.md) | 虚拟输出声明 PQ 输入；LSFG + SGSR 同时启用时可打开插件并归还焦点。 |
| [账号与中文](docs/odin3-keyboard-research.zh-CN.md) | 扫码登录；离线拼音搜索与翻页可用。 |
| [游戏库与存储](docs/odin3-library.zh-CN.md) | 实机验证存储页、Btrfs 库选择与原声带分离。 |
| [游戏启动与兼容](docs/odin3-launch-check.zh-CN.md) | VVVVVV 与 TUNIC 进入标题并干净退出；Proton 列表可用。 |
| [官方 Steam 启动](crates/client/src/launch/steam_watch.rs) | 交接确认框已验证（D02）；旧退出保护 D07 已并入。 |
| [Windows 游戏兼容组件](crates/steamclient/src/lib.rs) | 32/64 位组件通过 33 项离线测试；ARM64 包未含；新增[离线校验工具](tools/odin3-guest-pair.py)。 |
| [手柄与输入](docs/odin3-pad-progress.zh-CN.md) | 中文手柄模板与只读陀螺仪诊断已验证；游戏内输入可用。 |
| [系统与休眠](docs/odin3-resume.zh-CN.md) | 电源菜单、QAM 音频/性能、P05 休眠恢复已并入。 |
| [云存档](docs/odin3-cloud-chat.zh-CN.md) | 待传存档会复核；查看待传列表不触发上传。 |
| [商店与社区](docs/odin3-core-coverage.zh-CN.md) | 价格中文化、拼音搜索；好友、新闻、直播列表可加载。 |
| [Decky Loader](docs/odin3-decky-host.zh-CN.md) | 提示抑制、始终允许、逐项撤销已验证；NPU Power 保持只读。 |
| [插件兼容性](docs/odin3-decky-compat.zh-CN.md) | Wine Cellar 只读桥与 4 个 FEX 工具已验证；写入禁用。 |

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

Aurora 源自[上游项目](https://github.com/mollie2999/Aurora)：用 Rust 编写、面向 Linux 与 Windows 的轻量原生 Steam 客户端（MIT）。桌面版截图、基准测试、下载与构建说明见[上游 README](https://github.com/mollie2999/Aurora#readme)；本分支面向 Odin 3 / Linux ARM64。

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

## 致谢与许可

基于 madonchik123 的 [SteamInRust](https://github.com/madonchik123/SteamInRust)。字体：[Geist](https://github.com/vercel/geist-font)、[Inter](https://rsms.me/inter/)（OFL）。图标：[Phosphor](https://phosphoricons.com)（MIT）。协议定义：[SteamDatabase/Protobufs](https://github.com/SteamDatabase/Protobufs)。价格历史：[IsThereAnyDeal](https://isthereanydeal.com)。[MIT](LICENSE)。非官方，与 Valve 无关；Steam 是 Valve Corporation 的商标。
