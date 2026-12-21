# Odin 3 / Aurora：2026-12-21 至 12-22 进展

<a id="wave-8-milestone"></a>

## 2026-12-22 · 最终收官里程碑（Wave 6 → Wave 8 + 全绿 CI `50901546636`）

- **全绿 CI 里程碑基线**：最终提交 **`ce6f0e1b`** 触发的 [ARM64 CI 50901546636](https://github.com/54pkp/Aurora-ARM64/actions/runs/50901546636) **100% 全绿通过**（`linux-arm64` + `steamclient-guest-cache` 全绿，制品已上传）。本轮累计合入 Wave 1A–Wave 8 共 **58 路 `GPT-6.2 Astra / max`** 编码 + 6 路工具/审计/文档整理，外加集中式 4 语 `i18n`（`zh-CN`/`es`/`fr`/`ru`）与全量单测收口。
- **奥丁 3 实机已验证通过项**：
  - **`S07.10` 连续休眠唤醒**：实机连续 2 次休眠唤醒 PASS（`success 3→4→5, fail=0`），解除此前第二次睡眠唤醒锁死问题。
  - **`W08.05` 120Hz 单平面直扫实锤**：`odin3-scanout-test.py` 实机连续 2/2 次零报错（`capture_error: null`），观测到连续 29/29 帧 `xcb_present mode=flip` ↔ `drm_wait_vblank plane=47 fb 268↔264`；同时如实注明：因 Sway/Xwayland 窗口 MSC 与内核 CRTC `seq` 独立计数且存在约 `0.8ms` UST 偏移，无拟合对齐器返回 `unconfirmed`。
  - **设置 / 属性 / 库 / QAM 全量实机盲测 PASS**：设置与游戏属性纯手柄左右跨栏及重开状态恢复 PASS；全部阶段二设置分类（家庭、云同步、网络、蓝牙、显示、电源、音频、下载、录制、账号、`device_emulation`、`face_layout`、`BC-29`）实机 PASS；原声带封面与搜索栏零叠字 PASS；QAM 性能无断字、快速设置、Decky 括号以及「重排控制器」直达 P1 焦点实机 PASS。
- **待真手 / 架构 / 硬件边界（不夸大为已终验）**：
  - `G10.01` / `G10.04`：实机已挂接只读 `/dev/input/event10` 并验真（无 `EVIOCGRAB`），仅余实体菜单键与 `Guide+X` 物理真按确认。
  - `P05a.02`：Wine Cellar 依赖独立 `127.0.0.1:8887` 服务，属架构边界。
  - `W21.05`：内屏 `DSI-1` 硬件无 `HDR_OUTPUT_METADATA`，回落 SDR，属硬件边界。
  - `P09b.03`：`/run/vela-npu/power/` 严格只读红线，绝不执行写入。
  - Wave 8 新增物理音量/亮度微 HUD 与 Wi-Fi 密码模态为单测与静态/编译门禁通过，待后续物理按键与手动连接复核。
- **三条实机红线全程 0 违背**：`ZERO_PANEL_DPU_ERRORS` 增量 0；用户 Steam VDF 289 份文件零改动；`/run/vela-npu/power/` 零写入。

<a id="wave-1-6"></a>

## 2026-12-22 · Wave 1A–6 合入与实机验收

这是主线 `2b4ea523` 的交接快照（Wave 6 复测中）。实机判定来自本轮提供的 Odin 3 QA 记录，不是本页整理者重跑；这也不是现在的 CI、发布或部署状态。

**工程基线。** 44 路 GPT-6.2 Astra / max 工作已合入，含 `settings/dropdowns.rs` 和 `steam_ui/library.rs` 的单测修复。本地四项门禁均绿；[ARM64 CI 50881543266](https://github.com/54pkp/Aurora-ARM64/actions/runs/50881543266) 在快照时仍运行。合入、单测与打包均不代替实机验收。

### 阶段一：此前失败的 8 项

| 实机结论 | 编号 | 观察 |
| --- | --- | --- |
| 通过 | W15.03 / W15.04 | 跨页返回后 60/60 帧直出；保持静置时另测 60/60 帧直出。 |
| 通过 | W17.09 | Vulkan overlay 跑完 200 帧，退出码 0。 |
| 通过 | W11.02 / G06.03 | 首页启动的游戏退出后自动回前台；切回游戏恢复 1920×1080 全屏。 |
| 通过 | A05.02 | 连续两次注销再登录，面板均正常亮起。 |
| 已挂接，待真按 | G10.01 / G10.04 | `aurora --odin-menu-guard` 显示 `armed AuroraMenu-*`，只读打开 `/dev/input/event10`，无 `EVIOCGRAB`。SSH `SendButtonChord` 不经过 InputPlumber 的 Source→Profile 路径，不能替代实体菜单键及 Guide+X 测试。 |

以上是 **6/8 实机通过，2/8 待物理按键终验**。另列的 **P05a.02** 是架构边界：Wine Cellar 依赖独立的 `127.0.0.1:8887` 服务；它不是上述八项的一部分。

### 阶段一：原 28 项未测的证据边界

- **实机通过：**W06.07、S07.08；W08.04 用全屏 `vkcube` 观察到 60/60、`plane=47`。G11.03–G11.06 与 G13.02–G13.06 各有 **4/4 隔离回环**记录，证明各自测试路径，不代表联网服务逐条端到端通过。Decky 27 项能力与 NPU 只读契约矩阵通过，不含破坏性 root 写入。
- **已合入、单测通过，尚无实机终验：**S07.10 第二次连续睡眠唤醒锁死在 `2b4ea523` 已修；W08.05 的 `odin3-planes --flip-trace` 和 `odin3-xwayland-present` 已交叉编译并部署待测。两项均不可记为掌机通过。
- **硬件/红线：**W21.05：内屏 `DSI-1` 不提供 `HDR_OUTPUT_METADATA`，回落 SDR，不构成 HDR 实屏通过。P09b.03：不写 `/run/vela-npu/power/`；Decky 涉及破坏性 root 操作只做非破坏性契约验证。

### 阶段二、三：实屏 + 纯手柄盲测

| 结论 | 场景与界限 |
| --- | --- |
| 实机盲测通过：浏览/游戏 | 首页、左侧主菜单；库的全部游戏（首卡白框和封面）、已安装、F3 筛选、F4 排序；详情与活动滚动、齿轮菜单。 |
| 实机盲测通过：属性/输入 | 属性五页：常规 BC-16、兼容、更新、测试版、控制器虚拟目标；控制器总览、OSK 与离线拼音。页面可用不等于每种跨栏焦点已复核。 |
| 实机盲测通过：系统入口 | 好友与聊天、媒体截图和录屏、下载队列；QAM 快捷设置、性能、Decky v3.3.1（8/8+1，NPU 只读蓝框）；电源弹窗初始焦点为睡眠。 |
| 实机盲测通过：八个设置域 | `clock_anchor.json`、LAVD、ManualGpuClock、`/run/vpower/*`、BC-09、蓝牙、PipeWire、安全 PIN。 |
| 已修，待实机复测：slot-02 | 设置/属性纯手柄左右跨栏；展开复核 FamilyGroups、CloudRuntimeSummary、兼容页 device_emulation、BC-29。 |
| 已修，待实机复测：slot-03 / slot-04 | 库原声带封面与排版；QAM 性能的 `none`、配置同步、`30 分钟`、`账号` 和 Decky 括号。 |

**混合验收已生效。** 比较同状态的组件层级、几何与材质配色，核对焦点路由和返回栈，最后用实体屏、纯手柄盲测。排除商店、社区、市场和创意工坊；AuroraDefault 必须零回归。原始 RGB ≤1%–2% 可以帮助定位偏差，不再是硬门槛。历史像素统计不换算为当前通过数。[完整验收台账](odin3-steam-1to1-acceptance.zh-CN.md)

**三条实机红线：**`ZERO_PANEL_DPU_ERRORS` 增量 0；289 份 Steam VDF 零改动；`/run/vela-npu/power/` 零写入。

## 历史：2026-12-21 23:41 及此前

截至 **2026-12-21 23:41（北京时间）**。本页记录 12 月 21 日的离线 gap 场景 mock、桥接 P0/P1/P2、CI/部署与掌机 QA。

**23:41 基线快照。** W201 已合入主线 `80b26fab`，ARM64 CI [50835442514](https://github.com/54pkp/Aurora-ARM64/actions/runs/50835442514) 当时为 `in_progress`。实机已部署的 QA 候选是 `.aurora-qa-7677afc8-2338`，对应 `7677afc8`（CI [50829372194](https://github.com/54pkp/Aurora-ARM64/actions/runs/50829372194)：`success`）。W201 E 组 6 份补丁待预审。

**本页不改 1:1 验收计数。** 当天没有新增记入 27 项正式验收的「官方参考图 × 奥丁 3 实拍」overlay 对，27 项正式仍为 已完成 0 / 待测 20 / 未完成 1 / 疑似 6；自动生成的[小功能台账](odin3-features.zh-CN.md)（611/842）与[场景清单](odin3-game-mode.zh-CN.md)（56/118）也未变。数字以本地证据目录 `target/odin-dev/r5-logs/takeover-20261220/`（下称 **T**，gitignored，本地证据不入库）为准；本页只写 T 内文件名，不链接 T 内文件。

> README 已精简为「最新进展」报告：完整 1:1 台账在 [odin3-steam-1to1-acceptance.zh-CN.md](odin3-steam-1to1-acceptance.zh-CN.md)，此前逐日记录在 [odin3-progress-history.zh-CN.md](odin3-progress-history.zh-CN.md)。

## 18:30–22:55：五波合入与实机复测

| 主线 | 批次与变动 |
| --- | --- |
| W194B `3212186f` | A 波 6 批：属性侧栏与滚动、QAM、设置等。 |
| W195B `3b556b46` | B/C 波 6 批：控制器、设置、收藏与库底栏。 |
| W196 `c70579cc` | 11 批，含 R5 菜单、书架、排序/筛选、主页等；W13a 实测的是此版本。 |
| W198 `d6a1a7fd` | 5 批实机反馈修正：控制器快捷键、库 F9、主页设置行、下载排序、收藏滚动。已部署 QA 候选 `.aurora-qa-d6a1a7fd-2250`，不是 W200。 |
| W200 `7f15c854` | 4 批迭代：属性更新/版本表、家庭/录制行、QAM、系统时区行；另加设置侧栏回归测试及翻译键。无本轮实机过线结论。 |

**CI 快照（22:55）。** [50786525983](https://github.com/54pkp/Aurora-ARM64/actions/runs/50786525983)、[50789416557](https://github.com/54pkp/Aurora-ARM64/actions/runs/50789416557)、[50794136186](https://github.com/54pkp/Aurora-ARM64/actions/runs/50794136186)、[50799736998](https://github.com/54pkp/Aurora-ARM64/actions/runs/50799736998) 均成功；[50826428208](https://github.com/54pkp/Aurora-ARM64/actions/runs/50826428208) 当时为 `in_progress`。

| 掌机窗口 | 有效观察 |
| --- | --- |
| W10 · `3212186f` | 评分 77 个目标（属性侧栏 21、QAM 等 30、设置 16、系统等 10），0 过 2%。远程畅玩 4 项由 NA 转为已拍。 |
| W11 · `3b556b46` | 178 个目标中只评分下载页的 7 行，0 过 2%，其余 171 项未拍；与旧分基本持平。 |
| W12 · `c70579cc` | 三个窗口共映射 26 个目标，0 过 2%。设置侧栏第 19/20 步疑似错页，不能据此认定「库」页已通过。 |
| W13a · `c70579cc` | 19 张 PNG。公开区 2,055,432 px、tol16 原位比较：F4 排序 7 个同焦点行差异 4.3241%–4.6089%，0/7 ≤2%。F3 入口差异 57.1400%，右侧栏与官方居中面板状态不同，仅作诊断，不能计入同态正式分。 |

**累计口径。** 537 项 = 269 已拍 + 27 NA + 3 无效 + 238 未拍；历史 7/269 ≤2% 仍全是游戏画面，W10–W13a 新增 0，Aurora UI 仍为 0。重拍帧数不累加为新增覆盖。离线 mock（535/537 ≤2% + 2 NA）和 27 项 1:1 正式验收是另外两本账。

**分工与下一步。** A 常驻采集；B、C、E、F、G、H、I 轮值，配置并发上限 42 路，不是实测同时运行数。调度不靠事件订阅自动唤醒，改由 2 分钟定时轮询（`w201-poll.ps1`）。下一轮在新候选上重拍同一状态，优先核对库 F9、设置主页与下载行序；F3 未匹配前不报正式分。

证据（T 内）：`w194-qa-w10-port-a-wave.md`、`w195-qa-w11-port-bc-wave.md`、`w196-qa-w12-port-w195b-w196.md`、`w199-qa-w13a-gap16.md`、`w198-iteration-priority.md`、`qa-bc-bridge-ledger.md`。

## 18:22 历史快照（下文保留当时状态）

| 方向 | 截至 18:22 的状态 | 关键证据（T 内） |
| --- | --- | --- |
| 537 gap 场景 mock（W170 冻结 broad non-art，2% 线） | **535/537 ≤2% + 2 NA**（gap16-20、gap16-21 = Steam Web 商店页，按用户 18:18 指示收口） | `w191-gap16-web-NA-closeout.md`、`w191-pool-ranking.md`、`w181-artblock-gap16-17.md`、`w183-artblock-gap16-22.md`、`w188-artblock-gap16-*.md`、`w188-mock-*.md`–`w191-mock-*.md` |
| 桥接 P0（W177 四补丁） | 已合 main `bf373a54`；CI success；已部署；W6–W8 实机都在它上跑 | `w181-bridge-merge-review.md`、`w184-qa-w6.md`、`w185-qa-w7.md`、`w186-qa-w8.md`；CI run 50765212475 |
| 桥接 P1（六包 + 三修复） | 已合 main `274fec34` + i18n 修复 `5bff2921`；**CI 50775851569 success（18:14）**；独立审计可接受；未部署 | `w186-p1-merged-v2.patch`、`w186-p1-merge-v2-review.md`、`w188-p1-v2-audit.md` |
| 桥接 P2（四补丁） | **v2 已合 main `4568dce1`（18:09）**；CI 50777195232 **success（18:22）**；未部署 | `w188-p2-merged-v2.patch`、`w188-p2-merge-v2-review.md`、`w186-p2-review.md` |
| 掌机 QA W1–W8 | **265 captured / 31 NA / 3 invalid / 238 未拍**；W8 +9 captured、0 新过 2%；2% 过线均为 VVVVVV 标题/in-game 帧；**0 个 Aurora UI gap 过 2%** | `w163-qa-w1-pilot.md` … `w185-qa-w7.md`、`w186-qa-w8.md`、`qa-bc-bridge-ledger.md` |

## 1. 537 gap 场景 mock：535/537 ≤2% + 2 NA（收口）

### 收口决定（用户 18:18 指示）

- `g16-20-news-item-enter-1` / `g16-21-news-item-enter-2` 是「新情报速递 条目 Enter → Steam 商店页」（Steam Web 商店页；`w166-feature-gap-audit.md` 已列官方 Web 商店的像素同态为结构性 NA）。**用户 18:18 指示「这个网页不要磨了，收口」→ 按 NA 收口。**
- **537 池收口口径：535/537 ≤2% + 2 张 NA（Steam Web 商店页）**。停手值（W188 B3 / B4，broad non-art 口径）：
  - gap16-20：**25,278 / 876,042 = 2.8855%**（2% 上限 17,520，超 7,758 px）
  - gap16-21：**22,689 / 818,642 = 2.7715%**（2% 上限 16,372，超 6,317 px）
- W191B 的 gap16-20（B1）、gap16-21（B2）两路已 **cancel**（18:18）。取消后两路仍落盘了更低的 25,233 = 2.8803% / 22,438 = 2.7409%（`w191-artblock-gap16-20.md`、`w191-artblock-gap16-21.md`）；**未纳入收口台账，NA 停手值仍按 closeout 的 2.8855% / 2.7715%**。
- **不受影响**：同批已过线的 gap16-17（Home 主界面）**1.8169%**、gap16-22（商店页第三屏）**1.6979%** 仍计已过；其余 533 项成绩不变；W191B 其余路（g18-12、g5-03）继续。

### 口径（今天沿用的冻结规则）

- **对象**：537 项离线 gap 场景 mock（1920×1080）对同帧官方参考图逐像素比较；**W170 冻结 broad non-art 口径**：不计纯美术/素材内部与隐私区域（头像、电池、时钟），只计剩余 UI 板块；保留区域、几何、分母与 **2% 通过线**全部冻结，容差为 RGB 任一通道绝对差 >16，原位不位移。
- **gap16 四个分母**：gap16-17 = 599,278；gap16-20 = 876,042；gap16-21 = 818,642；gap16-22 = 636,744（2% 上限分别为 11,985 / 17,520 / 16,372 / 12,734 像素）。其余 533 项未在今日重算新分母，沿用 W170/W171 结果。
- **边界**：537 = 535 张官方全帧 + 1 张派生裁片（`g-lib-cover-date-crop`）+ 1 张 Aurora 对照（`a-aurora-library-a0`）；这是一份混合复刻清单，不是 537 张官方 Steam 实机逐张验收。分数是同一参考帧上的离线 in-sample 校准（Windows 出图），不是留出验证、实时 Aurora 或掌机实体结果；W182/W184 的独立复核只复现冻结分数，不是盲测。收口只结束这 2 张 Web 页的离线迭代，不改任何已签结论。

### 总数变化

- W170（13:44）：**532/537** = 529 项继承 + gap8 39–41 新过；余 5 项。W171（13:50）：a-aurora-library-a0 broad 16,206/814,281 = 1.9902% PASS → **533/537**。
- W181（16:55）：gap16-17 PASS → 534；W183（16:55）：gap16-22 PASS → **535/537**。
- W186 / W188 / W190 / W191A 继续压低单项误差；W188 B3/B4 把 gap16-20/21 压到 2.8855% / 2.7715% 后，**18:18 按 NA 收口 → 535/537 ≤2% + 2 NA**。

### gap16 收口表（px / 分母；2% 线）

| 帧 | W180 基线（今日午后） | 终值（截至 18:22） | 2% 上限 | 状态 / 复核 |
| --- | ---: | ---: | ---: | --- |
| gap16-17 | 14,893/599,278 = 2.4852% | **10,888/599,278 = 1.8169%**（W181 A2） | 11,985 | **PASS**；W182 独立复核 PASS（余量 1,097 px；全帧诊断 144,936/2,073,600） |
| gap16-22 | 16,772/636,744 = 2.6340% | **12,362/636,744 = 1.9414%**（W183 A3）→ W184 11,538 = 1.8120% → W185 10,811 = **1.6979%** | 12,734 | **PASS**；W184 独立复核 PASS（余量 372 px；全帧诊断 87,554/2,073,600）；W185 仅自复算 |
| gap16-20 | 40,677/876,042 = 4.6433% | **25,278/876,042 = 2.8855%**（W188 B3，停手值） | 17,520 | **NA**（Steam Web 商店页，18:18 收口；未过 2%，超 7,758 px） |
| gap16-21 | 29,727/818,642 = 3.6313% | **22,689/818,642 = 2.7715%**（W188 B4，停手值） | 16,372 | **NA**（Steam Web 商店页，18:18 收口；未过 2%，超 6,317 px） |

补充：

- **gap16-22**：W185 A5 单路离线迭代链为 11,241（1.7654%）→ 11,107 → 10,973 → 10,863（1.7060%）→ 10,811（1.6979%；1.7% 上限 10,824，余 13 px）。W184 A5 为 11,538 = 1.8120%。W185 结果未经独立复核。
- **gap16-20（收口前）**：W183 A5 29,011 = 3.3116% → W184 A3 28,803 = 3.2879% → W185 A1 28,506 = 3.2540% → W185 A3 28,384 = 3.2400% → W186 A3 26,880 = 3.0683% → W186 B5 26,072 = 2.9761% → W188 B3 25,409 = 2.9004% → **25,278 = 2.8855%（停手）**。
- **gap16-21（收口前）**：W184 A4 25,592 = 3.1262% → W185 A2 24,324 = 2.9713% → W186 A2 23,516 = 2.8726% → W186 B6 23,039 = 2.8143% → **W188 B4 22,689 = 2.7715%（停手）**。
- **收口前归因（W186，只读，以 W185 候选为底）**：`w186-gap16-20-attrib.md` 显示 gap16-20 的 28,384 个差异中价格/折扣控件 10,059（35.44%）、右/左促销面板 4,397 + 3,408 为主；`w186-gap16-21-attrib.md` 显示 gap16-21 的 24,324 个差异中四个标题/按钮区合计 9,104（37.43%）为主，导航与页脚 6,311。两帧均属 Home 新闻 → Steam Web 商店页方向（B/C 主导），这也是收口为 NA 的依据之一。

### 全池最差优先成果（W188–W191A；主口径，原位 tol16）

`w191-pool-ranking.md`（18:16，冻结到 W190）显示 18/18 帧同口径降低，537 池主项仅剩 2 张 >2%（即上述两张，现 NA）；W191A 又继续压低 s04/s05/s06 等。代表值：

| frame | 口径 / 分母 | W187 基线 | 终稿 | 报告 |
| --- | --- | ---: | ---: | --- |
| g-scroll-home-news-s06 | public-avatar / 2,066,228 | 41,033 = 1.9859% | **27,069 = 1.3101%** | `w191-mock-g-scroll-home-news-s06.md` |
| g-scroll-home-news-s04 | public-avatar / 2,066,228 | 41,032 = 1.9858% | **30,355 = 1.4691%** | `w191-mock-g-scroll-home-news-s04.md` |
| g-scroll-home-news-s05 | public-avatar / 2,066,228 | 41,033 = 1.9859% | **36,353 = 1.7594%** | `w191-mock-g-scroll-home-news-s05.md` |
| g-scroll-home-news-s02 | public-avatar / 2,066,228 | 41,064 = 1.9874% | **34,041 = 1.6475%** | `w190-mock-g-scroll-home-news-s02.md` |
| g15-09-installed-scroll-s01 | public-3slots / 2,055,432 | 40,835 = 1.9867% | **32,354 = 1.5741%** | `w190-mock-g15-09.md` |
| g-path-home-after-esc | public-3slots / 2,055,432 | 40,996 = 1.9945% | **32,699 = 1.5909%** | `w188-mock-g-path-home-after-esc.md` |
| g14-14-allgames-scroll-s07 | public-3slots / 2,055,432 | 40,977 = 1.9936% | **33,838 = 1.6463%** | `w188-mock-g14-14.md` |
| g7-02-settings-home-focus-0 | public-3slots / 2,055,432 | 40,995 = 1.9945% | **36,162 = 1.7593%** | `w188-mock-g7-02.md` |
| g7-04-settings-home-focus-2 | public-3slots / 2,055,432 | 40,655 = 1.9779% | **36,009 = 1.7519%** | `w191-mock-g7-04.md` |
| g7-06-settings-home-focus-4 | public-3slots / 2,055,432 | 40,700 = 1.9801% | **35,743 = 1.7390%** | `w191-mock-g7-06.md` |
| g8-33-scroll-library-collections-s02 | public-3slots / 2,055,432 | 40,810 = 1.9855% | **38,342 = 1.8654%** | `w191-mock-g8-33.md` |
| g18-12-calibration-right-stick | public-3slots / 2,055,432 | 40,659 = 1.9781% | **36,763 = 1.7886%** | `w191-mock-g18-12.md` |
| g16-01-library-installed-tab | public-3slots / 2,055,432 | 40,699 = 1.9801% | **39,238 = 1.9090%** | `w191-mock-g16-01.md` |
| g7-27-collections-view-2 | public-3slots / 2,055,432 | 40,833 = 1.9866% | **38,664 = 1.8811%** | `w190-mock-g7-27.md` |
| a-aurora-library-a0 | broad-non-art / 814,281 | 16,206 = 1.9902% | **14,712 = 1.8067%** | `w188-mock-a-aurora.md` |

- 其余同批改善：g8-34 1.9202%、g8-35 1.9868%、g7-03 1.7511%、g7-05 1.7555%、g7-07 1.7930%、g14-09 1.7318%、g14-10 1.7198%、g14-15 1.6453%、g8-24 1.7446%（详见 `w191-pool-ranking.md` 的「已改清单」与 W191A 各报告）。
- 这些是 Windows 离线同帧校准（in-sample），不是留出验证或掌机结果；W191A 各值未并入 18:16 的 `w191-pool-ranking.md`（其冻结到 W190）。

## 2. 桥接 P0（W177）：已合 main、CI success、已部署并在 W6–W8 实机生效

- **内容**：W177 四补丁——PICS 中文本地化、库计数/排序/默认最近、BP 启动链接 LaunchPopup、时长/presence/云冲突。W181 A1 重新合并：17 文件 +651/−217，`w181-bridge-merged.patch` 92,251 B，SHA-256 `debaa10c…9c0813`；Windows `cargo check` 退出 0。
- **合入**：commit [`bf373a54`](https://github.com/54pkp/Aurora-ARM64/commit/bf373a5445a4332a04d6c9d4943e2de6220be501)（2026-12-21 16:59:19 +08）已进 `codex/linux-arm64` 并 push。
- **CI / 部署**：[run 50765212475](https://github.com/54pkp/Aurora-ARM64/actions/runs/50765212475)（Linux ARM64）**success**，完成 17:15:32（北京时间）。artifact 解到 `/var/home/armada/Applications/.aurora-qa-bf373a54-1720/Aurora-Linux-aarch64/`；`aurora` SHA-256 `d0190f7f1985258ad4e49be60402ff45425ae9b113ea56a84723fb3f9b58c39c`。A 回退仍为 `69c01a0d`。**W6–W8 均在此候选上跑；P1 v2/P2 v2 新候选尚未部署。**
- **W6 实机（`w184-qa-w6.md`，17:25–17:44）**：两窗 73 PNG（W6a 55 + W6b 18），重拍 51 gap + 5 item。可见生效：已安装 119 / 非STEAM 17 / 最爱 190 对齐官方；默认排序=最近；F1 排序菜单 10 项；LaunchPopup「正在准备启动」；本地 `playtime.json` 记录 50 s；X 筛选器命中。W6a 43 gap 0 过；W6b 8 gap 中 g17-07、g17-08 过 2%（0.8536%），g17-06 99.13% 未过。
- **W7 实机（`w185-qa-w7.md`，17:47–18:01）**：两窗 37 PNG（W7a 21 + W7b 16），+12 新 captured（W7a 6：g14-25 90.34%、g2-25 86.55%、g4-21 21.47%、g4-22 55.75%、g4-23 58.51%、g-lib-cover-date-focus2 79.20%；W7b 新 6：g17-08、g17-11..15）并重拍 g17-07 = 0.0%。
  - **W7b in-game 键位 7 gap 全过 2%**：g17-11/14/15/07/08 = 0.0%，g17-12/13 = 1.81%；Shift+Tab/F2/down/Esc 后仍为 VVVVVV 标题画面，无 overlay/QAM/菜单。g17-09/10/16/17 未拍（无 meta/homepage 键）。
  - **W7a 新发现**：详情活动逐次下滚不可达（down#1 后 d2..d8 同帧停住）→ g2-17..24 / g14-17..24 未拍；语言下拉 down 未移动焦点（g4-22/23 同帧）。
  - **时长修正**：W7b 杀进程后详情由 1.2h 变 **1.3h**（`playtime.json` 两笔 50s+42s，offline:true, reported:false）→ W6 的「未含新 50s」更正为「**延迟到下一次启动/会话结束才反映**」，不是丢失。
- **W8 实机（`w186-qa-w8.md`，18:04–18:17）**：两窗 22+22 PNG、0 失败（W8a = w188、W8b = w189）；**+9 新 captured，0 过 2%**。最大发现：**设置·控制器页是完整内容页**——已连接的控制器 / Xbox360Controller / 刷新控制器 / 高级设置 / 校准与测试 / 陀螺仪校准（警告当前虚拟目标 xb360 无原生陀螺仪）/ 大屏快捷键 / 按键提示 / 测试输入；focus f0..f8 九步；Enter f0 →「手柄输入测试」，Enter f2 →「校准与测试」子页，Enter f3 → 高级设置。新 captured 分数：g5-06 8.29%、g13-12 30.05%、g2-38 15.43%、g2-39 20.97%、g18-01 15.72%、g18-04 20.96%、g18-09 32.87%、g18-10 28.60%、g18-13 24.39%。未拍：g16-16、g5-07..14（兼容性页仅 1 行 info）、g18 余 16（结构不同）。
- **W6/W7 问题（`w185-qa-w7-bridge-bugs.md`）**：① 离线/CM 不可达时启动先弹「连接错误」对话框并吞首个输入（旧候选 c54eab32 无；疑 W177 回归）；② 「最适合掌机 59」（旧 2819）疑 library 口径过严；③ 默认排序改 Recent 使库页像素分普降（43 gap 22 升 21 降，均值 −2.21）；④ 详情活动滚动停住（W7a）。时长问题已按上条更正。
- **部署备注**：新候选目录缺 `libexec/sway*` 9 文件，QA 已从 c54eab32 候选目录补齐；发布 tarball 应补齐。W6–W8 的 S0/S1：VDF 9/9 未变，A 回窗 verify-A 0；除预期写入 `playtime.json` / `cloud-pending.json` 等外一致。
- **边界**：CI 通过、部署和可见生效都不等于 PICS 本地化、真实时长/presence、启动弹窗或 1:1 已验收；W6–W8 覆盖重拍/补拍的 gap 与 item。

## 3. 桥接 P1（六补丁 + 三修复）：已合 main，i18n 修复后 CI success

- **六包来源（W181）**：display 分辨率三行、settings 云/主页/库/商店/家庭、resolution_override、F3/F4/F9 + QAM 媒体、语言/电源/齿轮、合集/非 Steam。
- **W183 合并候选与审计**：`w183-p1-merged.patch`（118,579 B，`0437b839…`，26 文件 +1126/−97，cargo check 退出 0）仅候选；`w183-p1-review.md` 不建议发布：**高** B6 静态合集写回不是成员级合并；**中** 合集齿轮按 ID / 卡片按名称、迟到截图回执可能错过自动打开；集成上六件有 6 个共同文件。→ 未合 main，转 W185B 修复。
- **W185B 三修复与独立复核（`w186-p1-fix-review.md`）**：
  - B1 `w185-p1-fix-collections.patch`（120,270 B，`bf353107…`）：Steam 自建静态合集改为只读（停写），堵住跨设备成员覆盖；6 个测试通过；代价是这些集合不能从 Aurora 写回。
  - B2 `w185-p1-fix-collection-keys.patch`（137,164 B，`e22a909b…`，27 文件）：稳定键=（来源、账号、合集 ID），同名不再混；2 个测试通过；ARM64 交叉检查因旧缓存未过（11 个缺 API）。
  - B3 `w185-p1-fix-late-shot.patch`（126,134 B，`e7a7a748…`）：按账号/游戏/启动时刻匹配，15 秒窗口只弹一次；5 个测试通过。
  - 审计意见：三项可作候选但**不能整包覆盖叠加**；B2 仍把云静态标成可编辑，与 B1 冲突；B3 把回执记录与弹窗令牌绑定，可能漏记部分本地回执。
- **W186 P1 v2 合并候选**：`w186-p1-merged-v2.patch`，149,823 B，SHA-256 `f5298fed…80ff84`，27 文件 +1496/−219（`w186-p1-merge-v2-review.md`）。按 W183 为共同祖先对 F1/F2/F3 逐文件三方合并：静态合集只读，写/删门禁在规划与传输两处；只认当前账号已确认快照；B3 将账本接纳与弹窗消费分离，15 秒内另一条匹配成功回执仍登记。Windows `cargo check` 退出 0（1m22s）、`--tests` 退出 0（37.08s）；9 个隔离测试通过（6 截图 + 3 集合）。未跑完整 Cargo 测试/GUI/真实账号/远端并发/ARM64 运行。
- **合入与 CI**：commit [`274fec34`](https://github.com/54pkp/Aurora-ARM64/commit/274fec3435666c3d50d257e70b318498f35b5ebe)（17:54:49 +08；27 文件 +1496/−219）。首轮 [CI 50774735224](https://github.com/54pkp/Aurora-ARM64/actions/runs/50774735224) 于 18:00 **失败**：`i18n` 的 `every_language_covers_all_strings` 缺 6 条法语字符串（`Native display resolution`、`Maximum game resolution`、`Display preference could not be saved: {err}`、`Requires Gamescope at launch`、`Apply to internal display`、`Steam user collections are read-only to protect changes made on other devices.`）。修复 [`5bff2921`](https://github.com/54pkp/Aurora-ARM64/commit/5bff29216a30febe7b141a7fecdbe5ca2ef4492b)（18:01:29 +08）补齐 es / fr / ru 各 6 条、zh-CN 1 条（4 文件 +19）；[CI 50775851569](https://github.com/54pkp/Aurora-ARM64/actions/runs/50775851569) **success**（完成 18:14:19）。截至 18:22 未部署、未上机。
- **独立只读审计（`w188-p1-v2-audit.md`，18:00）：可接受，不建议回滚。** 原高风险的静态合集写回已在首个 RPC 前关闭；同名/不同来源/账号/ID 不再共用成员表；晚成功回执的入账与一次性弹窗已分开。余 1 个中等问题：同一启动退出后才返回的**失败**回执不入本地账本（界面「最近一笔」可能仍是旧成功）；低：离线/账号不匹配时静态卡可能暂时不可见。W177 P0 交叉检查未发现需回滚的覆盖。审计为只读，未重跑测试/实机。

## 4. 桥接 P2（四包）：v2 已合 main `4568dce1`，CI success

| 包 | 补丁 / 报告 | 内容（据报告） | 验证与边界 |
| --- | --- | --- | --- |
| 控制器设置页 | `w183-p2-controller.patch`（17,070 B，`89a68a21…`）/ `w183-p2-controller.md` | 设置→控制器→控制器设置；SteamOS/Xbox 视图切换（仅浏览）；7 种内置布局模板预览；任天堂面板布局切换；陀螺仪/振动/死区/默认虚拟手柄等快速设置沿用现有后端 | 4 个具名测试 passed；Windows/Linux 类型检查；无真机/按键/振动/InputPlumber 验证；非官方像素复刻 |
| R5 逐游戏绑定 | `w183-p2-r5.patch`（45,087 B，`ccee88bf…`）/ `w183-p2-r5.md` | 逐游戏 背键→R5；主指令/按压/子指令/多重绑定时序双轨（50 ms 步进）；仅写本地 `game_controller_config.json`，旧格式兼容/恢复；SDL R5(PADDLE3) 运行时 | 独立测试 22 passed / 0 failed；Windows/Linux metadata 通过；未上机、未验物理键/焦点/截图；不是官方 Steam Input 编辑器 |
| 输入指南 + 校准 | `w183-p2-guide-calib.patch`（38,898 B，`39333fed…`）/ `w183-p2-guide-calib.md` | 设置→控制器新增 Steam 输入指南（5 页，中英）与 4 步校准（左右摇杆死区、只读实时输入测试、陀螺仪零偏、触感）；翻页/返回走设置真实路径 | 真实桌面 Cargo 入口 6/6 passed（另 5/5 回归）；未上机、未震动、未写真实设备零偏；指南是本地编排，不是官方五图复刻 |
| 杂项：隐藏管理/产品码/云同步/隐私/录制 | `w183-p2-misc.patch`（15,557 B，`1c54f36d…`）/ `w183-p2-misc.md` | 已隐藏游戏管理；库内产品码入口；手柄布局云同步仅只读（无上传/恢复 RPC）；账号级隐私入口；私密仅 Aurora 本地语义；录制本机片段与账号隐私区分 | 隔离 Windows 测试 6/6 passed；Windows/ARM 测试元数据通过；未运行 ARM 完整构建、未登录 Steam/激活产品/写账号云数据、无真机 UI |

- **v2 合并候选（W188 B1）**：`w188-p2-merged-v2.patch`，118,017 B，SHA-256 `1ba05ae9…dd60e5`，13 文件（12 改 + 新增 `settings/controller_wizard.rs`），1902 行加入 / 49 行删除（`w188-p2-merge-v2-review.md`）。基于 `274fec34` 的 W186 P2 合并结果；仅 `settings.rs` 的 `SETTINGS_HOME` 1 个 hunk 需处理（保留 P1 的 home-store-recs 与云页双参数，追加 P2 的 hidden_manager_row；产品码按 `library-activate` 去重）。Windows：wizard 4 passed、action_layers 18 passed（含 4 个 W183 R5 专项）；`cargo check` 退出 0（2m34s，首次因 dlltool 失败后用项目 Zig/dlltool 兼容层重试）、`--tests` 退出 0（40.51s）。未跑整套、无 ARM64/实机。
- **合入**：commit [`4568dce1`](https://github.com/54pkp/Aurora-ARM64/commit/4568dce19e7183062030787d321ef0b30921e73f)（2026-12-21 18:09:09 +08；13 文件 +1902/−49）。[CI 50777195232](https://github.com/54pkp/Aurora-ARM64/actions/runs/50777195232) 18:09 起，**success**（完成 18:22:11）。截至 18:22 未部署。
- **独立审查（`w186-p2-review.md`）**：可作为「部分功能已接线」的集成候选，**不可宣布 P2 全验收**：手柄配置个人云同步、Steam 逐游戏隐私、官方录制策略/云录像未实现；R5 实际硬件/延迟、控制器/向导实机未验。
- main 顺序：`bf373a54`（P0）→ `274fec34`（P1 v2）→ `5bff2921`（i18n 修复）→ `97d40997`/`1c0bd33f`（docs）→ `4568dce1`（P2 v2）。

## 5. 掌机 QA W1–W8

- 台账：`qa-bc-bridge-ledger.md`（18:22 更新）。
- **累计（W8 后）**：**265 captured / 31 NA / 3 invalid / 238 未拍**（合计 537）。W7 后 256/31/3/247 → W8 +9 captured（g5-06、g13-12、g2-38、g2-39、g18-01、g18-04、g18-09、g18-10、g18-13）。
- **2% 过线：7 张 gap**——g17-07、g17-08、g17-11、g17-12、g17-13、g17-14、g17-15（0.0–1.81%，均 bf373a54 的 VVVVVV 标题 / in-game 帧，不含 Aurora UI）→ **Aurora UI 的 gap 仍 0 个过 2%**。
  - ⚠ `w185-qa-w7.md`、`w186-qa-w8.md` 与 QA 台账写「8/265（含 g17-06 99.13%）」；`w185/w187-scores.json` 中 g17-06 的 `pass_2pct` 为 False（99.13% 未过），过线的是上列 7 张（W6 报告同样把 g17-06 误列为过线，实际 W6b 为 g17-07、g17-08）。
- **8 个同态全帧项（0.3% 线）**：有效 7（o67 19.30%、o76 21.77%、o52 31.30%、o53 29.51%、o25 32.62%、o40 22.89%、o47 12.96%；W6 重拍 o25 32.15%、o40 16.70%、o52 21.88%、o76 21.77%），o81 结构 NA（W7b 97.86%）；**0 过 0.3%**。
- **分窗要点**：
  - W1（`w163-qa-w1-pilot.md`）：试点 53 张 / 295 s；4/8 同态有效；65 gap 39 有效。
  - W2a（`w164-qa-w2a.md`）：51 PNG；取得 g17-07 0 px；VVVVVV 详情/齿轮/属性/启动链 19 有效；纠正 W1 两处误标。
  - W2b（`w165-qa-w2b.md`）：68 PNG；首次拍到红伞伞全游戏 4231860；gap 47 有效。
  - W3 首试（`w174-qa-w3-attempt1.md`）0 有效；W3b（`w175-qa-w3b.md`）：79 PNG；57 有效；库已安装 121、原声 302、收藏夹 44、Home 新闻 1 卡、安全性 5 张；最低 g19-03 19.37%。
  - W4（`w181-qa-w4.md`）：74 PNG；25 有效；gap13 属性 21 张，最低带 g13-09 7.21%、g13-08 7.65%、g13-07 9.26%、g13-10 10.00%；gap20 3/3；g5-15 22.66%；g5-06..14 未拍。
  - W5（`w182-qa-w5.md`）：两窗 78 PNG；59 有效 / 12 NA / 0 invalid；设置尾页 13 个可聚焦 rail 页全部走通；最低 g-scroll-settings-cloud-s01 12.27%、compat-s03 15.43%、g7-11 16.67%；远程畅玩（不可聚焦）/商店（无 rail）判 NA 12。
  - W6（`w184-qa-w6.md`）：候选 `bf373a54`；51 gap + 5 item 重拍；2 张 gap 过 2%（g17-07、g17-08 均 0.8536%）；P0 可见生效；问题见 §2。
  - W7（`w185-qa-w7.md`）：W7a 21 PNG / 6 captured；W7b 16 PNG / 8 captured（7 gap 全过 2% + item o81）；+12 新 captured；详情活动下滚不可达；时长 1.2→1.3h（延迟生效）。
  - W8（`w186-qa-w8.md`）：W8a 22 PNG / 4 captured、W8b 22 PNG / 6 captured（去重 +9）；0 过 2%；设置·控制器页是完整内容页（f0..f8、输入测试、校准子页）；g16-16、g5-07..14、g18 余 16 未拍。
- **副作用（均已恢复/记账）**：W1 亮度 47→52%（W2a 恢复 47%）；W3b 误触 `lock_on_login` 并新建 `family_pin.json`（备份后删除恢复，VDF 9/9 未变）；W5 录制上限 8→4 GB（备份后改回 8）；W6–W8 VDF 9/9 未变，仅预期 playtime/cloud-pending 写入。

## 6. 未决项 / 下一步

- **gap 已收口**：gap16-20 / gap16-21 按 Steam Web 商店页 NA；537 池 = 535/537 ≤2% + 2 NA。W191B gap16 两路已 cancel；不再迭代这两张 Web 页。
- P1 v2：CI success（18:14）、独立审计可接受；P2 v2：CI 50777195232 success（18:22）。**两者均未部署**；待 lead 指示部署新候选（bf373a54 → P1 v2 + P2 v2）并做 QA 同态对比。P1 余 1 个中等问题（迟到失败回执不入本地账本）待后续处理。
- W6/W7 问题待修/拍板：离线连接错误弹窗吞输入（疑 P0 回归）、「最适合掌机 59」、默认排序改 Recent 的像素影响、详情活动滚动不可达；时长问题已更正为延迟生效。W8 新观察：设置·控制器页为 Aurora 自有完整内容页（非官方布局）。
- 27 项 1:1 正式仍 0/20/1/6；无新 overlay 对；未签实体 1:1。
- QA 仍有 238 未拍 / 31 NA / 3 invalid；8 同态项 0 过 0.3%；Aurora UI 的 gap 0 过 2%。剩余 238 多为结构性 NA 候选（控制器 gap9/10/11/18、gap3、gap4 控制器、gap2 控制器/时区、gap5 控制器、gap7/8 设置行、gap13 属性行、gap14 详情滚动、gap17 meta 键等），稳定可达的 gap 基本拍完。

## 7. 证据索引（T 内文件，均未入库）

- **Gap**：`w191-gap16-web-NA-closeout.md`、`w191-pool-ranking.md`、`w170-artblock-final.md`、`w181-artblock-gap16-17.md`、`w182-verify-gap16-17.md`、`w183-artblock-gap16-22.md`、`w184-verify-gap16-22.md`、`w185-artblock-gap16-22.md`、`w188-artblock-gap16-20.md`、`w188-artblock-gap16-21.md`、`w191-artblock-gap16-20.md`、`w191-artblock-gap16-21.md`、`w186-gap16-20-attrib.md`、`w186-gap16-21-attrib.md`、`w188-mock-*.md`、`w189-mock-*.md`、`w190-mock-*.md`、`w191-mock-*.md`。
- **桥接**：`w177-bridge-*.md`、`w181-bridge-*.md`、`w183-p1-merge-review.md`、`w183-p1-review.md`、`w185-p1-fix-*.md`、`w186-p1-fix-review.md`、`w186-p1-merge-v2-review.md`、`w186-p1-merged-v2.patch`、`w188-p1-v2-audit.md`、`w183-p2-*.md`、`w186-p2-review.md`、`w186-p2-merge-review.md`、`w186-p2-merged.patch`、`w188-p2-merged-v2.patch`、`w188-p2-merge-v2-review.md`。
- **QA**：`w163-qa-w1-pilot.md`、`w164-qa-w2a.md`、`w165-qa-w2b.md`、`w174-qa-w3-attempt1.md`、`w175-qa-w3b.md`、`w181-qa-w4.md`、`w182-qa-w5.md`、`w184-qa-w6.md`、`w185-qa-w7.md`、`w185-qa-w7-bridge-bugs.md`、`w186-qa-w8.md`、`qa-bc-bridge-ledger.md`。
- **相关文档**：[README](../README.md) · [README.zh-CN](../README.zh-CN.md) · [1:1 台账](odin3-steam-1to1-acceptance.zh-CN.md) · [进展记录](odin3-progress-history.zh-CN.md) · [2026-12-19 交接](archive/odin3-2026-12-19-handoff.zh-CN.md) · [游戏模式清单](odin3-game-mode.zh-CN.md) · [小功能明细](odin3-features.zh-CN.md)。
