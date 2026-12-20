<p align="center">
  <img src="docs/media/aurora-banner.png" alt="Aurora 掌机版" width="100%">
</p>

<p align="center">
  <a href="README.md" title="切换到英文版"><img src="docs/media/readme-en.svg" width="136" height="34" alt="English"></a>
</p>

# Aurora · Odin 3 / Linux ARM64

面向 **AYN Odin 3 和 Armada Linux** 的独立游戏模式。目标是从开机、登录、选游戏到游玩、呼出快捷菜单和休眠恢复，日常只用 Aurora。主界面使用 Rust 和 egui，游戏优先走原生 Wayland，按需使用 Xwayland、FEX、Wine 或 Proton。

**开发预览 · 2026-12-20 05:15（北京时间）** · [整体进度](#整体进度) · [各模块进展](#各模块进展) · [试运行](#linux-arm64-分支) · [ARM64 构建](https://github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml) · [上游项目](#上游项目)

**《VVVVVV》、《TUNIC》以及经授权官方 Steam 交接的《讨鬼传 2》均已在奥丁 3 无 Gamescope 原生 Sway Vulkan 120 Hz 内屏全屏运行。** 首轮 17 项实体屏失败已全部清零（17/17 通过）。在完整端到端回归验收完成前仍建议保留原有启动入口。

## 整体进度

**上游功能移植**方面，[19 项上游功能](docs/odin3-core-coverage.zh-CN.md)在 ARM64 源码中已有入口或实现，涵盖登录、库管理、游戏启动和云存档等。各项完整流程仍需验收。上游明确未支持远程畅玩和游戏录制。

**掌机游戏模式**的[首轮实体屏复测](docs/odin3-game-mode.zh-CN.md#2026-12-15-实体屏复测)使用[构建 `2a5005a`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49537374552)，临时禁用 Gamescope WSI 图层并指定简体中文。

[构建 `7bc2aea`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49561785978) 的 ARM64 测试有 1469 项通过，3 项忽略。新版在 120 Hz 内屏启动时，自动登录早于网络就绪而失败。手动重试一次后，Aurora 识别到 SD 卡 109 条安装记录、机身 13 条。卡上有一张原声带，游戏库的「已安装」显示 121 款游戏。

**本轮实机结果**　首轮 86 个场景中，58 个通过、17 个失败、8 个受阻，另有 3 项观察。第二轮复测的 17 项均通过。[第三轮内屏回归](docs/odin3-game-mode.zh-CN.md#第三轮内屏回归)使用[构建 `300253b`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49795854604)。《VVVVVV》在 120 Hz 内屏以 1920 × 1080 显示，发出关闭窗口请求后约 0.4 秒内恢复游戏详情页焦点。测试结束后重启后曾因显示设备占用黑屏，重新启动官方游戏模式后用户确认已恢复。

**12 月 17 日实机补测**　[构建 `c009c82`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49835015576) 自动测试 2,115 项通过、3 项忽略。奥丁 3 首页和《VVVVVV》标题页均自动唤醒，游戏焦点及音频流保留。商店预告片可播放，Tech Collections 显示状态可还原，但收藏预览失败。三个下载样本返回 HTTP 403，五项性能设置已保存，游戏进程未见对应变量。焦点恢复和直出仍待处理。[实机证据与待复测清单](docs/odin3-game-mode.zh-CN.md)

**当前限制**　下载失败原因待查。下载中休眠、唤醒后实体手柄、云冲突、游戏内文字输入、《TUNIC》Steamworks 和真实游戏直出仍需验收。[剩余 70 项与所需条件](docs/odin3-game-mode.zh-CN.md#尚未整项通过的-70-项) · [待修复和定向复测清单](docs/odin3-game-mode.zh-CN.md#待测清单与执行顺序)

**12 月 19 日源码与构建**　ARM64 分支已合入 [`950d4fea`](https://github.com/54pkp/Aurora-ARM64/commit/950d4fea8b57bed4ef88a40398a4655c517bf6f1)，将性能设置冲突的回执限定在当前游戏会话。该提交已通过[正式 ARM64 验证](https://github.com/54pkp/Aurora-ARM64/actions/runs/50463539691)。此前的正式构建 [`1d5766e5`](https://github.com/54pkp/Aurora-ARM64/actions/runs/50460697896) 加入跨库移动护栏：检测到或无法核验可能含存档的 Proton 兼容目录时，不移动文件。它不能恢复此前移动影响的旧存档。

**12 月 19 日奥丁 3 实机**　临时测试 `7e7edc56`：Steam 皮肤切到键盘提示后，Home 打开左侧菜单，Esc 回到原来的《Hades》卡片；在「自定义 → 主题」（非键盘主题）中，第一次 Esc 回到原入口，第二次回首页。15:54（北京时间）未重启即恢复到测试前的 `69c01a0d`。另一份仅限 QA 的构建还观察到封面稍后加载，以及库仍有结果时修改筛选后保留原游戏焦点；没有验到筛选后首个可交互帧的确认键行为。这些临时测试没有更换设备默认版本。

**尚未覆盖的范围**　独立桌面窗口和「设置 → 界面」只在 ARM64 隔离离屏会话验证，不是实体屏结果。本轮未验真实 Wi-Fi；Steam 游戏模式的 1:1 视觉对照留到第三阶段。下方验收数字仍是已有清单快照，不是本轮 CI 的统计。

**12 月 19 日收尾**　[`a4fc1a34` 的正式 ARM64 验证](https://github.com/54pkp/Aurora-ARM64/actions/runs/50478438626)已逐名通过成就通知与独立成就列表快照的回归，仅新增测试，未更新掌机。实体机上，《VVVVVV》从标题正常退出后，原 Aurora 会话自动回前台；历史请求注意标记的失败变体未触发。目标窗抓帧和同名诱饵拒绝在 ARM64 私域通过，不等于实体座席。详见[交接与剩余条件](docs/odin3-2026-12-19-handoff.zh-CN.md)。

**Aurora v3.1 · 12 月 19 日 21:39（北京时间）**　[第一批](https://github.com/54pkp/Aurora-ARM64/actions/runs/50488072039)在 ARM64 上通过了 Guide 组合键、Decky 重连与窗口恢复测试。[第二、三批合并构建](https://github.com/54pkp/Aurora-ARM64/actions/runs/50489203561)也已通过 CI，包含 Sway 启动重试、讨论区导航和媒体分页修复，等待掌机验证。

**12 月 20 日增量 · 04:05（北京时间）**　[`315172ef`](https://github.com/54pkp/Aurora-ARM64/commit/315172ef21fd317361c22dd916fcc353b65ac95a) 把排行榜下载失败与合法空榜、空页分开：失败不再清空上次有效总数，也不会发出可用的条目句柄。[`20d85eb6`](https://github.com/54pkp/Aurora-ARM64/commit/20d85eb681f0e88de9212a8d5bcbbe0412339462) 修正 Steam 皮肤下详情页窄宽内联元数据的 clamp 边界和属性左轨在紧凑缩放下的命中高度，并移除 Steam QAM 的专用关闭叉号，AuroraDefault 保留原关闭入口。Windows 本地与 ARM64 具名回归、aarch64 check、i18n 及 33 项 Python 守卫通过。未部署掌机，真实 Steam、实体屏与实体按键验收仍未完成。

**12 月 20 日 G10/G11 组 · 04:10（北京时间）**　[`2391b390`](https://github.com/54pkp/Aurora-ARM64/commit/2391b3909fef25e3804591b8a31af0fd3f622330) 修复左菜单中 Guide+X 被吞、捕获释放后迟到退场重开键盘、替代层首帧前失败未走 RETIRE→RESYNC、双 Aurora 实例回焦，以及 Steamworks 浮动键盘按已验证游戏窗口与真实缩放定位并在 150% 缩放下避让字段和草稿栏。ARM64 具名用例 19/19、合并预演 aarch64 check、i18n 8/8 与 33 项 Python 守卫通过。测试在掌机只运行独立二进制，未换包，未签实体 Guide+X、手柄或 1:1；`4c845f02` 与 `5e44f113` 的补记见[交接](docs/odin3-2026-12-19-handoff.zh-CN.md)。

**12 月 20 日 W05 与 early5 · 05:15（北京时间）**　[`8115a7ab`](https://github.com/54pkp/Aurora-ARM64/commit/8115a7ab54b69133ec96375ea63c068d4a5e14e3) 补齐 Steam 模式的 Home、弹窗与电源、左菜单二级、设置、详情与控制器及 OSK。ARM64 具名用例 62/62 通过（QA v4，05:04:01，退出 0；v1 56/62 → v3 61/62 → v4 62/62；修复链为 7 处 `TexturesDelta` clear、4 个 locale 各补 22 个缺键、handoff 弹窗测试时钟），aarch64 check 退出 0、i18n 8/8、33 项 Python 守卫与静态 62/62 通过。[`5c163ab5`](https://github.com/54pkp/Aurora-ARM64/commit/5c163ab571cbaed93ecb55c4ee3955ecf36ec285) 合入 w01-01 的 IPC 重连增量、w01-03 的直出归档证据与 w02-04 的 A05.02 测试：ARM64 具名用例 14/14（QA，05:10:11，退出 0），aarch64 check 退出 0、i18n 8/8、33 项 Python 守卫通过（检查前修了 4 处 `.map(Vec::as_slice)`）。`31133c11` 的 A/B 实机烟测整体通过：切换、看门狗自动回退、A 状态未变。仍不签实机 1:1；G11 请求身份隔离未做；audit 新发现 A-02（QAM「刷新设备」首行半截裁切）与 A-03（多出「单应用音量」行）仍待处理，不计入通过项。详见[交接](docs/odin3-2026-12-19-handoff.zh-CN.md)。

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

**口径（2026-12-20 起）**　只认「**官方参考图 × 奥丁 3 真实截图逐界面重叠比对**」。**官方参考图** = 用掌机切换到**官方 Steam 客户端（`gamescope-session-plus@steam`）现场截取**的 1920×1080 zh-CN 图（同设备同语言，可直接叠图）；网上素材只作 interim 参考。**已完成** = 该界面某轮用官方参考图与奥丁 3 实拍重叠叠放，画面像素差异 ≤1%，且经 Dot 核对通过；**待测** = 尚未做 overlay（重叠）对比；**未完成** = 尚未实现，或 overlay 差异 >1%；**疑似** = 已见差异待裁决。旧包自拍、规格书摘录、单测与 CI 只作线索，不直接计入已完成。

**通过判据（overlay ≤1%）**　同一界面的**官方参考图**（掌机官方 Steam 客户端实拍）与**奥丁 3 实拍**两张图重叠叠放（同分辨率/同缩放对齐）后，**画面差异 ≤1%** 才算通过；**>1% 记为未通过/疑似**，并在表中记录差异% 与主要差异区。**第 8 轮**已做 23 对 overlay（候选 `1b57c202` = W16 × 官方 82 张）：**0 对通过**（diff 10.21%–91.88%，中位 34.69%、均值 43.12%）；第 4–8 轮均 0 对通过；正式仍 已完成 0 / 待测 20 / 未完成 1 / 疑似 6；表中「最近差异% / 轮次」列现列 R8 诊断值（容差 16 / ±8 px；R8 未测的沿用 R2/R3 并注明），状态列不改。

| 轮次数 | 日期 | 总项 | 已完成项 | 待测项 | 未完成项 | 疑似项 | 说明 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| 第 1 轮 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 尚无界面完成 overlay 对比（全部「最近差异%」未测）；疑似为 6 个界面项，另有 OBS-001、CM TlsFailure 2 条跨界面观察单列，不占 27 项 |
| 第 2 轮 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 20 对 overlay（候选 `5cb02734` × 官方 82 张）0 通过；diff 21.01–92.54%；19 对可比均值 59.06→46.01%（−13.05pp）；本轮测的是 `5cb02734`（W07–W09），非最新 `c0c412ce`（W10+W11）；正式计数不变，R2 为诊断值 |
| 第 3 轮 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 对 overlay（候选 `c0c412ce` × 官方 82 张）0 通过；diff 10.21–91.88%（中位 40.74%、均值 45.85%）；20 对可比 19 改善 1 持平，均值 48.32→42.68%（−5.64pp）；排序菜单 10.21% 最佳（44.64→10.21，+34.44pp）；Home 66.29（+23.97）、左菜单 31.21（+20.13）、电源 45.22（+8.38）、QAM 快速设置 41.15（+4.28）、库 65.12（+3.89）；属性左轨 31.43 持平；测的是 `c0c412ce`（W10+W11），非最新 W13；正式计数不变，R3 为诊断值 |
| 第 4 轮 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 对 overlay（候选 `205f63cf` = W11b+W12 × 官方 82 张）0 通过；diff 10.20–91.88%（中位 40.74%、均值 46.14%）；较 R3 几乎持平略退（16 对 ≤0.05pp、2 微好、5 变差：辅助功能 −2.72、显示 −1.53、自定义 −1.36、控制器 −1.26、齿轮 −0.07）；排序菜单 10.20% 最佳；W12 settings 二轮未改善；正式计数不变 |
| 第 5 轮 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 对 overlay（候选 `5f142287` = W13 × 官方 82 张）0 通过；diff 10.21–91.75%（中位 40.77%、均值 46.06%）；较 R4 几乎持平（21 对 ≤0.05pp；仅 QAM 性能 +1.40pp、详情手柄焦点 +0.37pp 微好，无变差）；Home 66.29 未动、QAM 快速设置 41.17；W13 二轮未改善；正式计数不变 |
| 第 6 轮 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 对 overlay（候选 `734039e8` = W14 + W15 库日期条 × 官方 82 张）0 通过；diff 10.21–91.88%（中位 43.35%、均值 45.21%）；较 R5 7 改善 8 变差 8 持平，均值改善 0.86pp；Home 66.29→48.27（+18.01）、属性左轨 31.43→21.86（+9.57）、左菜单 31.21→25.44（+5.78）；QAM 5 页 −2.5~2.6pp、电源 −3.68、管理 −1.85；正式计数不变 |
| 第 7 轮 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 对 overlay（候选 `ed106390` = W15 × 官方 82 张）0 通过；diff 10.21–91.88%（中位 43.35%、均值 45.21%）；与 R6 完全相同（W15 无视觉改动；逐对差 ≤0.06pp）；23 对全量并行复测 56.8 s（串行约 5 min）；正式计数不变 |
| 第 8 轮 | 2026-12-20 | 27 | 0 | 20 | 1 | 6 | 23 对 overlay（候选 `1b57c202` = W16 × 官方 82 张）0 通过；diff 10.21–91.88%（中位 34.69%、均值 43.12%）；较 R7 10 改善 4 变差 9 持平，均值改善 2.09pp、中位改善 8.66pp；电源 48.90→29.36（+19.55）、管理 50.04→34.69（+15.34）、齿轮 38.98→30.57（+8.40）、属性 21.91→20.61（+1.30）；QAM 快速设置 44.51、性能 48.26 略差；排序菜单 10.21% 最佳、辅助功能 18.62%；23 对并行 59.9 s；正式计数不变 |

**计数口径**　总项 27 = 已完成 0 + 待测 20 + 未完成 1 + 疑似 6（每个界面只归一类）。界面级疑似 6 项：顶栏、底栏双提示、Home、QAM 快速设置、QAM 客服、电源弹窗。跨界面/启动期疑似观察 OBS-001（EBUSY）与 CM TlsFailure 见下方「疑似观察」，不计入 27 项。第 2 轮 Lane 08 裁决：独立复算 24 对、13 组吻合；正式仍按上表（已完成 0 / 待测 20 / 未完成 1 / 疑似 6）；另记**诊断观察 0/9/1/17**（已完成/待测/未完成/疑似，非正式，不改变状态列）。

**第 2 轮 overlay 与裁决（2026-12-20）**　QA 用 `tools/odin3-1to1-overlay.py --tolerance 16 --max-shift 8` 测 **20 对**：候选 `5cb02734`（W07–W09）的 `full-ui-capture-5cb02734-1345/` 实拍 × 官方 `official-steam-shots-1248/` 实拍（82 张 1920×1080 zh-CN）；**0 对通过**，diff **21.01%–92.54%**（中位 43.89%、均值 48.32%）。与 R1 可比 19 对均值 **59.06% → 46.01%（−13.05pp）**、中位 63.43% → 43.14%；18 对改善（1 对换游戏不可比）。数据：`qa-4c845f02/overlay-measure-round2.md`（20 对逐项 JSON/差异图在 `overlay-measure-round2/`；R1 见 `overlay-measure-round1.md`）。**注意：本轮 Aurora 实拍是 `5cb02734`（W07–W09），不是最新 `c0c412ce`（W10+W11）** → 下一轮需重拍再测。Lane 08 第 2 轮裁决：独立复算 24 对（含顶栏 97.98%、底栏 89.90%、管理子菜单 48.82% 等），13 组吻合；正式仍 **已完成 0 / 待测 20 / 未完成 1 / 疑似 6**（状态列不改）；另记诊断观察 0/9/1/17（非正式）。

**第 3 轮 overlay（2026-12-20）**　QA 用同工具（`tools/odin3-1to1-overlay.py --tolerance 16 --max-shift 8`）测 **23 对**：候选 `c0c412ce`（W10+W11）的 `full-ui-capture-c0c412ce-1418/` 实拍（41 张）× 官方 `official-steam-shots-1248/`（82 张）；**0 对通过**，diff **10.21%–91.88%**（中位 40.74%、均值 45.85%）。20 对可比：**19 对改善、1 对持平**（属性左轨 31.43%→31.43%），均值 **48.32% → 42.68%（−5.64pp）**、中位 43.89% → 40.43%；**排序菜单 10.21% 为当前最佳**（44.64→10.21，+34.44pp；offset [1,−1]），Home 66.29（+23.97）、左菜单 31.21（+20.13）、电源 45.22（+8.38）、QAM 快速设置 41.15（+4.28）、库 65.12（+3.89）；详情 ~92%（VVVVVV↔官方 The Witness 非同游戏，不可比）；新配对：辅助功能 20.12%、未安装详情 88.97%、详情手柄焦点 91.88%。数据：`qa-4c845f02/overlay-measure-round3.md`（逐项 JSON/差异图在 `overlay-measure-round3/`）。**本轮 Aurora 实拍是 `c0c412ce`（W10+W11），不是最新 W13** → 下一轮需重拍再测。正式仍 **已完成 0 / 待测 20 / 未完成 1 / 疑似 6**（状态列不改）。

**第 4–8 轮 overlay（2026-12-20）**　工具/容差/对齐同前（`--tolerance 16 --max-shift 8`）；每轮 23 对（官方 82 张 × 各候选 39–41 张），**均 0 对通过**；正式计数保持 **已完成 0 / 待测 20 / 未完成 1 / 疑似 6**（状态列不改）。

- **R4（`205f63cf` = W11b+W12）**：diff 10.20%–91.88%，中位 40.74%、均值 46.14%；较 R3 几乎持平略退（16 对 ≤0.05pp、2 微好、5 变差：辅助功能 −2.72、显示 −1.53、自定义 −1.36、控制器 −1.26、齿轮 −0.07）；排序菜单 10.20% 最佳；W12 settings 二轮未改善。
- **R5（`5f142287` = W13）**：diff 10.21%–91.75%，中位 40.77%、均值 46.06%；较 R4 几乎持平（21 对 ≤0.05pp；仅 QAM 性能 +1.40pp、详情手柄焦点 +0.37pp 微好，无变差）；Home 66.29 未动、QAM 快速设置 41.17；W13 二轮未改善。
- **R6（`734039e8` = W14 + W15 库日期条）**：diff 10.21%–91.88%，中位 43.35%、均值 45.21%；较 R5 7 改善 8 变差 8 持平，均值改善 0.86pp；Home 66.29→48.27（+18.01）、属性左轨 31.43→21.86（+9.57）、左菜单 31.21→25.44（+5.78）；QAM 5 页 −2.5~2.6pp、电源 −3.68、管理 −1.85。
- **R7（`ed106390` = W15）**：diff 10.21%–91.88%，中位 43.35%、均值 45.21%，与 R6 完全相同（W15 无视觉改动；逐对 |Δ|≤0.06pp）；23 对全量并行复测 **56.8 s**（串行约 5 min）。
- **R8（`1b57c202` = W16）**：diff 10.21%–91.88%，**中位 34.69%、均值 43.12%**；较 R7 10 改善 4 变差 9 持平，均值改善 2.09pp、中位改善 8.66pp；**电源 48.90→29.36（+19.55）、管理子菜单 50.04→34.69（+15.34）、齿轮 38.98→30.57（+8.40）、属性左轨 21.91→20.61（+1.30）**；QAM 快速设置 43.74→44.51（−0.78）、性能 47.59→48.26（−0.67）略差；排序菜单 10.21% 仍最佳、辅助功能 18.62% 设置新低；23 对并行 **59.9 s**，单窗口 360 s 采集（41 张）。

**提速（R7 起）**　overlay 并行 8 workers：23 对 **56.8–59.9 s**（串行约 5 min；R7 56.8 s 验证与串行一致、R8 59.9 s）；实拍改为 **360 s watchdog 单窗口采集**（R8 `full-ui-capture-1b57c202-1600/` 单窗口采 50 张、采用 41 张）；节奏改为**两波一候选**。数据：`qa-4c845f02/overlay-measure-round4.md` … `overlay-measure-round8.md`（逐项 JSON/差异图在 `overlay-measure-round4/` … `overlay-measure-round8/`）。

**界面级总项清单（27 项）**　原列表 28 个名称中的「QAM 快速设置」与「QAM 设置」经核对为同一 QAM 齿轮页（源码 `SteamRailTab::Settings` → `Section::System`，页面标题「设置」，规格书称「快速设置」），合并为 1 项；其余 26 项与列表一致。「最近差异% / 轮次」列记录每轮 overlay 的当前值：本轮（R8）为容差 16 / ±8 px 诊断值；R8 未测的沿用 R2/R3 并注明；「N/A」= 本轮未配对/无同态官方图；通过（≤1%）标「通过」，>1% 写明差异%。

| # | 界面 | 状态 | 最近差异% / 轮次 | 依据 / 备注 |
| ---: | --- | --- | --- | --- |
| 1 | 顶栏 | 疑似 | 97.98%（R2；R3–R8 未测） | r1 b-14：搜索仍在右侧状态簇；规格书要求搜索栏在左/中弹性区（旧包 A-05）；R2 诊断 97.98%（Lane 08 复算；无 R1 对照）；R3 未测（保留 R2 值）；R4–R8 未测（保留 R2 值） |
| 2 | 底栏双提示 | 疑似 | 89.90%（R2；R3–R8 未测） | r1 已见两套：Home 卡区「STEAM 菜单 · 选项 · 选择 · 快捷菜单」、下部 Tab「LB/RB 切换标签 · A 选择 · B 返回顶部」；「快捷菜单」vs 规格「快捷访问」待裁决（旧包 A-05）；R2 诊断 89.90%（Lane 08 复算）；R3 未测（保留 R2 值）；R4–R8 未测（保留 R2 值） |
| 3 | Home | 疑似 | 48.27%（R8 诊断） | r1 b-14/15/16 已见新 Home（「最近游戏」、新卡片/资讯）；A-04：Home 左菜单 Guide+X →「退出大屏幕模式？」，与官方规格 B/STEAM 收起不符（r2 直接 Guide+X 打开左菜单，非 OSK）；R2 诊断 90.26%（R1 92.57%，+2.31pp）；R3 诊断 66.29%（R2 90.26%，+23.97pp）；R8 48.27%（R7 48.27%，0.00pp） |
| 4 | 左侧主菜单 | 待测 | 25.44%（R8 诊断） | r1 c-05：8 项顺序同 spec，无头像大栏、无底部退出行；R2 实测 51.34%（R1 60.82%，+9.48pp）；R3 诊断 31.21%（R2 51.34%，+20.13pp）；R8 25.44%（R7 25.44%，0.00pp） |
| 5 | 左菜单运行中二级面板 | 待测 | N/A（R2–R8 未配对） | W04-03/W05 已合入；r1/r2 未进入运行中游戏，未拍到；R2 未配对（N/A）；R3 仍未配对；R4–R8 仍未配对 |
| 6 | QAM 快速设置 | 疑似 | 44.51%（R8 诊断） | c-01 已见（rail 左、无 ×、标题「设置」）；标题应为「快速设置」；A-02「刷新设备」裁切、A-03「单应用音量」行仅在 31133c11 见，5c163ab5 未见（待裁决）；R2 诊断 45.43%（R1 63.30%，+17.87pp）；R3 诊断 41.15%（R2 45.43%，+4.28pp）；R8 44.51%（R7 43.74%，−0.78pp，略差） |
| 7 | QAM 通知 | 待测 | 41.82%（R8 诊断） | r2-02 已见（0 未读、三开关、通知列表）；R2 诊断 42.34%（R1 64.47%，+22.12pp）；R3 诊断 40.13%（R2 42.34%，+2.21pp）；R8 41.82%（R7 42.74%，+0.92pp） |
| 8 | QAM 好友 | 待测 | 42.21%（R8 诊断） | r2-03 已见（好友列表）；R2 诊断 43.14%（R1 64.44%，+21.30pp）；R3 诊断 40.74%（R2 43.14%，+2.40pp）；R8 42.21%（R7 43.29%，+1.07pp） |
| 9 | QAM 性能 | 待测 | 48.26%（R8 诊断） | c-02 已见；顶部 LSFG-VK 卡片被上边界裁切（记录待核）；R2 诊断 49.13%（R1 62.39%，+13.26pp）；R3 诊断 46.44%（R2 49.13%，+2.68pp）；R8 48.26%（R7 47.59%，−0.67pp，略差） |
| 10 | QAM 客服 | 疑似 | 43.15%（R8 诊断） | c-03 已见；标题「客服」vs 规格「帮助」（旧包 A-06）；R2 诊断 43.09%（R1 63.85%，+20.76pp）；R3 诊断 41.19%（R2 43.09%，+1.89pp）；R8 43.15%（R7 43.73%，+0.58pp） |
| 11 | QAM Decky | 待测 | N/A（R2；R3–R8 未测） | c-04 已见（Decky Loader v3.3.1 等）；R2 未配对（N/A；官方无对应，按产品取舍）；R3 未测/无对应（保留 N/A）；R4–R8 未测/无对应（保留 N/A） |
| 12 | 游戏库 | 待测 | 65.12%（R8 诊断） | 已实现；R2 实测 69.01%（R1 73.42%，+4.41pp）；R3 诊断 65.12%（R2 69.01%，+3.89pp）；R8 65.12%（R7 65.12%，0.00pp） |
| 13 | 详情页 | 待测 | 91.69%（R8 诊断；非同游戏，不可比） | b-17 / r2-13 已见（开始游戏、云、时长、成就、tabs）；R2 实测 92.20%（Aurora 首卡 VVVVVV；与 R1 The Witness 非同游戏，不可比；详情-齿轮 92.54% 亦不可比）；R3 实测 91.69%（R2 92.20%，+0.51pp；VVVVVV↔官方 The Witness 非同游戏，不可比）；R3 新配对：未安装详情 88.97%、详情手柄焦点 91.88%（均非同游戏不可比）；详情-齿轮 91.75%（+0.79pp）亦不可比；R8 91.69%（R7 91.69%，0.00pp；VVVVVV↔官方 The Witness 非同游戏，不可比）；详情-齿轮 91.75%（R7 91.75%，0.00pp）、未安装详情 88.97%（0.00pp）、详情手柄焦点 91.88%（0.00pp）均不可比 |
| 14 | 齿轮菜单 | 待测 | 30.57%（R8 诊断） | r2-15 已见（添加至最爱 / 添加至收藏夹 / 管理 / 属性…）；R2 诊断 39.51%（R1 65.79%，+26.28pp）；R3 诊断 38.97%（R2 39.51%，+0.54pp）；管理子菜单 R3 48.27%（R2 48.82%，+0.55pp）；R8 30.57%（R7 38.98%，+8.40pp；W16 5 行新菜单）；管理子菜单 R8 34.69%（R7 50.04%，+15.34pp） |
| 15 | 属性左轨 | 待测 | 20.61%（R8 诊断） | W04-05/W05 已合入；R2 实测（通用）31.43%（R1 31.48%，+0.06pp，几乎未动）；R3 31.43%（R2 31.43%，+0.00pp，持平，仍几乎未动）；R8 20.61%（R7 21.91%，+1.30pp） |
| 16 | 电源弹窗 | 疑似 | 29.36%（R8 诊断） | r2-10 已见 6 行（睡眠 / 关机 / 重新启动 / 切换到桌面 / 切换账号 / 重启 Steam 置灰）；Odin 会话 `AURORA_ODIN_SESSION=1` 按代码隐藏「退出大屏幕模式」行，官方规格非 Gamescope 会话应显示，待裁决；未确认任何项；R2 诊断 53.60%（R1 63.43%，+9.83pp）；R3 诊断 45.22%（R2 53.60%，+8.38pp）；R8 29.36%（R7 48.90%，+19.55pp；W16 7 行，加 取消） |
| 17 | 退出确认 | 待测 | N/A（R2–R8 未配对） | 已实现（W05 ConfirmLeave/ConfirmSystem 测试）；31133c11 曾见「退出大屏幕模式？」确认；r1/r2 未拍；R2 未配对（N/A）；R3 仍未配对；R4–R8 仍未配对 |
| 18 | 卸载确认 | 待测 | N/A（R2–R8 未配对） | W05 已实现（共享 660px 壳、取消优先）；未拍；R2 未配对（N/A；官方 o-57，Aurora 无同态确认弹窗）；R3 仍未配对；R4–R8 仍未配对 |
| 19 | Handoff 弹窗 | 待测 | N/A（R2–R8 未配对） | W05 已实现（原生 consent、两 660px 按钮）；未拍；R2 未配对（N/A）；R3 仍未配对；R4–R8 仍未配对 |
| 20 | PIN 弹窗 | 待测 | N/A（R2–R8 未配对） | 已实现（`pin_modal.rs`，切桌面/家庭 PIN 门禁）；未拍；R2 未配对（N/A；官方无对应/未拍）；R3 仍未配对；R4–R8 仍未配对 |
| 21 | 设置-通用 | 待测 | N/A（R2–R8 未配对） | r2-04 已见（9 项 rail 首屏、界面大小 130% 下拉等）；R2 未配对（N/A）；R3 仍未配对；R4–R8 仍未配对 |
| 22 | 设置-系统 | 待测 | 24.31%（R8 诊断） | r2-05 已见（电池、Wi-Fi、版本 `5c163ab571cb`）；R2 诊断 27.61%（R1 42.01%，+14.40pp）；R3 诊断 25.41%（R2 27.61%，+2.20pp）；R8 24.31%（R7 24.24%，−0.07pp） |
| 23 | 设置-显示 | 待测 | 28.81%（R8 诊断） | r2-06 已见（6 色块、刷新率目标 120 Hz、色域预设鲜艳、色彩鲜艳度）；R2 诊断 30.61%（R1 45.02%，+14.41pp）；R3 诊断 28.90%（R2 30.61%，+1.71pp）；R8 28.81%（R7 29.95%，+1.14pp） |
| 24 | 设置-其余分类 | 未完成 | 控制器 22.25%、键盘 27.50%、自定义 21.73%、辅助功能 18.62%（R8 诊断，部分） | 已实现控制器、键盘、自定义、下载、存储空间、库、帐户、游戏中、兼容性、游戏录制等；**9 项官方分类已知缺失**：好友与聊天、云、家庭、远程畅玩、主页、界面、音乐、直播、语音（`settings_pages.rs` Unavailable）；R2 仅测 3 类：控制器 21.97%、键盘 28.69%、自定义 21.01%（均 >1%，仍不通过）；R3 测 4 类：控制器 21.03%（+0.94pp）、键盘 27.69%（+1.00pp）、自定义 20.79%（+0.22pp）、辅助功能 20.12%（新配对，新最佳设置页）；均 >1%，仍不通过；R8 4 类：控制器 22.25%（R7 22.29%，+0.04pp）、键盘 27.50%（R7 27.42%，−0.08pp）、自定义 21.73%（R7 22.15%，+0.42pp）、辅助功能 18.62%（R7 19.48%，+0.86pp，设置新低）；均 >1%，仍不通过 |
| 25 | 控制器布局页 | 待测 | N/A（R2–R8 未配对） | W04-05/W05 已合入；r2 可见的 9 项 rail 里无控制器项、未找到入口，未拍；R2 未配对（N/A；官方无对应）；R3 仍未配对；R4–R8 仍未配对 |
| 26 | OSK 虚拟键盘 | 待测 | N/A（R2–R8 未配对） | W03-05/W05 已合入；r1/r2 未拍到（Home Guide+X 未唤起 OSK）；R2 未配对（N/A；官方无同态参照）；R3 仍未配对；R4–R8 仍未配对 |
| 27 | 库排序菜单（☰） | 待测 | 10.21%（R8 诊断，当前最佳） | `steam_ui/library.rs` 已实现 Sort By（6 种 `LibrarySortMode`）；R2 实测 44.64%（R1 73.20% 为非同态；新弹层已出现，改善含从无到有；仍 >1%）；R3 实测 10.21%（R2 44.64%，+34.44pp；offset [1,−1]，当前最佳，距 ≤1% 仍约 10pp）；R8 10.21%（R7 10.21%，0.00pp；仍最佳，距 ≤1% 仍约 10pp） |

**疑似观察（待裁决；含跨界面/启动期，不占 27 项）**

- **A-02** QAM 设置页「刷新设备」首行半截裁切：仅 31133c11 见（`b-06-qam.png`），旧包无；5c163ab5 `c-01` 未见（首行蓝牙完整）。待裁决是否 W05 已修。
- **A-03** 「单应用音量 · pw-play 100%」行：仅 31133c11 见；5c163ab5 `c-01` 未见。待裁决是旧包漏读还是新增。
- **A-04** Home 左菜单 Guide+X →「退出大屏幕模式？」（非 OSK），A 基线同；官方规格为 B/STEAM 收起左菜单。r2 Home 直接 Guide+X 打开左菜单而非 OSK，待裁决。
- **OBS-001** 回 A 后 DSI-1 `Atomic commit failed: EBUSY` + `Page-flip failed`：31133c11 回切瞬间 1 次（04:24:26）；5c163ab5 r1/r2 均未复现，verify-A 正常、无再发。疑瞬态，待复看。
- **CM TlsFailure**：5c163ab5 r1 首次启动 4×5001 ms TlsFailure → 连接错误页 → 重试登录成功；同候选 r2 未再现（TlsWebSocket Complete 733 ms）。疑瞬态，待复看。

**规则**

- 核准复刻必须用**官方参考图**逐界面一一核对；官方参考图必须用掌机切换到**官方 Steam 客户端（`gamescope-session-plus@steam`）现场截取 1920×1080 zh-CN 图**（同设备同语言，直接叠图）；**网上素材只作 interim 参考**；旧包、规格书摘录、单测与 CI 只能作线索，不能代替。
- 必须用**奥丁 3 真实截图**，每个界面都截（27 项逐项留图；无图不得判已完成）。
- **产品取舍**：官方无对应者（Decky、自定义主题等）→ 按「**以 Steam 官方相同风格设计**」原则处理并写说明（不保留 Aurora 旧设计）。
- **通过判据 = 同一界面的官方参考图与奥丁 3 实拍两张图重叠叠放后，画面差异 ≤1%**；>1% 记为未通过/疑似，写差异% 与主要差异区。
- **每个界面持续迭代**：不是跑一轮就完事。每轮 Dot 都用官方参考图与奥丁 3 实拍逐界面重叠比对并给出差异%；未达 ≤1% 的界面进入下一轮迭代（出方案 / 前端设计 / 写代码 → 再截图 → 再 overlay），直到通过。
- **Dot 负责核对、出方案与前端设计、写代码**；QA 只在奥丁 3 实机截图，证据按界面归档。
- **每轮更新此表**：按轮次更新、轮次数递增（当前第 8 轮），追加新行并刷新每界面「最近差异% / 轮次」；未重拍的界面保持原判定，不凭旧图升级状态。R8 数值为容差 16 / ±8 px 诊断值（R8 未测沿用 R2/R3 并注明），不改变状态列（正式仍 0 已完成）。

依据：W05 合并内容、[小功能台账](docs/odin3-features.zh-CN.md)，及 QA 的 `ab-31133c11-audit.md`、`ab-smoke-5c163ab5.md`、`ab-smoke-5c163ab5-r2.md`、`oldpack-audit-summary.md`（`target/odin-dev/r5-logs/takeover-20261220/qa-4c845f02/`，本地证据不入库）。官方 Steam 客户端实拍见 `qa-4c845f02/official-steam-shots-1248/`（82 张）；第 8 轮测量见 `qa-4c845f02/overlay-measure-round8.md`（逐项 JSON/差异图在 `overlay-measure-round8/`）；第 4–7 轮见 `qa-4c845f02/overlay-measure-round4.md` … `overlay-measure-round7.md`（各自 `overlay-measure-round4/` … `overlay-measure-round7/`）；第 3 轮见 `qa-4c845f02/overlay-measure-round3.md`（`overlay-measure-round3/`）；第 2 轮见 `qa-4c845f02/overlay-measure-round2.md`（`overlay-measure-round2/`）；第 1 轮见 `qa-4c845f02/overlay-measure-round1.md`；overlay 工具与首轮 dry-run 见 `overlay-diff-round1.md`。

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

把证据记入[场景清单](docs/odin3-game-mode.zh-CN.md)和[小功能明细](docs/odin3-features.zh-CN.md)，运行 `python tools/odin3-progress.py` 同步两种语言的双指标。加上 `--check` 只校验，不改文件。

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
