# 进展记录

此前逐日进展记录，2026-12-21 自 README 移出，保留备查。最新状态见 [README](../README.zh-CN.md) 与 [12 月 21–22 日进展](odin3-2026-12-21-progress.zh-CN.md)；1:1 完整台账见[这里](odin3-steam-1to1-acceptance.zh-CN.md)。

English: [odin3-progress-history.md](odin3-progress-history.md)

## 2026-12-22 · Wave 1A–6

截至 `2b4ea523`，Wave 1A–6 共 44 路已合入，本地四项门禁通过；[ARM64 CI 50881543266](https://github.com/54pkp/Aurora-ARM64/actions/runs/50881543266) 在交接时仍运行。这是 12 月 22 日 QA 快照，不是发布或新一轮实测。

**奥丁 3 实机：**此前八项失败中，跨页和静置直出（各 60/60）、200 帧 Vulkan 正常退出、游戏退出回首页、切回恢复全屏、连续两次注销重登，共六项已通过。菜单键和 Guide+X 已挂接，仍待真手按键。另有连续睡眠唤醒、逐帧呈现反馈两项修复，待 Wave 6 实机复测。

**纯手柄实屏盲测：**首页、主菜单、库与筛选、详情与属性、OSK、QAM、媒体、设置等已测状态通过；左右跨栏焦点、原声带封面排版和部分 QAM 细节仍待回测。内屏 HDR 回落 SDR，NPU 控件保持只读。

[完整实机账本与保留项](odin3-2026-12-21-progress.zh-CN.md#wave-1-6) · [混合验收口径](odin3-steam-1to1-acceptance.zh-CN.md)

## 2026-12-21 23:41（北京时间）快照

W201 已合入主线 `80b26fab`，ARM64 CI [50835442514](https://github.com/54pkp/Aurora-ARM64/actions/runs/50835442514) 当时为 `in_progress`。实机已部署的 QA 候选是 `.aurora-qa-7677afc8-2338`，对应 `7677afc8`（CI [50829372194](https://github.com/54pkp/Aurora-ARM64/actions/runs/50829372194)：`success`）。W201 E 组 6 份补丁待预审。QA 计数未变。

## 2026-12-21 22:55（北京时间）

W194B 至 W200 已合入主线（`7f15c854`）；实机已部署 W198 候选。W10–W13a 无新增 Aurora UI 帧过 2%。各版本、CI、排序同焦点与筛选诊断分的区别见[当日进展](odin3-2026-12-21-progress.zh-CN.md)。

**《VVVVVV》、《TUNIC》以及经授权官方 Steam 交接的《讨鬼传 2》均已在奥丁 3 无 Gamescope 原生 Sway Vulkan 120 Hz 内屏全屏运行。** 首轮 17 项实体屏失败已全部清零（17/17 通过）。在完整端到端回归验收完成前仍建议保留原有启动入口。

## 整体进度

**上游功能移植**方面，[19 项上游功能](odin3-core-coverage.zh-CN.md)在 ARM64 源码中已有入口或实现，涵盖登录、库管理、游戏启动和云存档等。各项完整流程仍需验收。上游明确未支持远程畅玩和游戏录制。

**掌机游戏模式**的[首轮实体屏复测](odin3-game-mode.zh-CN.md#2026-12-15-实体屏复测)使用[构建 `2a5005a`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49537374552)，临时禁用 Gamescope WSI 图层并指定简体中文。

[构建 `7bc2aea`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49561785978) 的 ARM64 测试有 1469 项通过，3 项忽略。新版在 120 Hz 内屏启动时，自动登录早于网络就绪而失败。手动重试一次后，Aurora 识别到 SD 卡 109 条安装记录、机身 13 条。卡上有一张原声带，游戏库的「已安装」显示 121 款游戏。

**本轮实机结果**　首轮 86 个场景中，58 个通过、17 个失败、8 个受阻，另有 3 项观察。第二轮复测的 17 项均通过。[第三轮内屏回归](odin3-game-mode.zh-CN.md#第三轮内屏回归)使用[构建 `300253b`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49795854604)。《VVVVVV》在 120 Hz 内屏以 1920 × 1080 显示，发出关闭窗口请求后约 0.4 秒内恢复游戏详情页焦点。测试结束后重启后曾因显示设备占用黑屏，重新启动官方游戏模式后用户确认已恢复。

**12 月 17 日实机补测**　[构建 `c009c82`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49835015576) 自动测试 2,115 项通过、3 项忽略。奥丁 3 首页和《VVVVVV》标题页均自动唤醒，游戏焦点及音频流保留。商店预告片可播放，Tech Collections 显示状态可还原，但收藏预览失败。三个下载样本返回 HTTP 403，五项性能设置已保存，游戏进程未见对应变量。焦点恢复和直出仍待处理。[实机证据与待复测清单](odin3-game-mode.zh-CN.md)

**当前限制**　下载失败原因待查。下载中休眠、唤醒后实体手柄、云冲突、游戏内文字输入、《TUNIC》Steamworks 和真实游戏直出仍需验收。[剩余 70 项与所需条件](odin3-game-mode.zh-CN.md#尚未整项通过的-70-项) · [待修复和定向复测清单](odin3-game-mode.zh-CN.md#待测清单与执行顺序)

**12 月 19 日源码与构建**　ARM64 分支已合入 [`950d4fea`](https://github.com/54pkp/Aurora-ARM64/commit/950d4fea8b57bed4ef88a40398a4655c517bf6f1)，将性能设置冲突的回执限定在当前游戏会话。该提交已通过[正式 ARM64 验证](https://github.com/54pkp/Aurora-ARM64/actions/runs/50463539691)。此前的正式构建 [`1d5766e5`](https://github.com/54pkp/Aurora-ARM64/actions/runs/50460697896) 加入跨库移动护栏：检测到或无法核验可能含存档的 Proton 兼容目录时，不移动文件。它不能恢复此前移动影响的旧存档。

**12 月 19 日奥丁 3 实机**　临时测试 `7e7edc56`：Steam 皮肤切到键盘提示后，Home 打开左侧菜单，Esc 回到原来的《Hades》卡片；在「自定义 → 主题」（非键盘主题）中，第一次 Esc 回到原入口，第二次回首页。15:54（北京时间）未重启即恢复到测试前的 `69c01a0d`。另一份仅限 QA 的构建还观察到封面稍后加载，以及库仍有结果时修改筛选后保留原游戏焦点；没有验到筛选后首个可交互帧的确认键行为。这些临时测试没有更换设备默认版本。

**尚未覆盖的范围**　独立桌面窗口和「设置 → 界面」只在 ARM64 隔离离屏会话验证，不是实体屏结果。本轮未验真实 Wi-Fi；Steam 游戏模式的 1:1 视觉对照留到第三阶段。下方验收数字仍是已有清单快照，不是本轮 CI 的统计。

**12 月 19 日收尾**　[`a4fc1a34` 的正式 ARM64 验证](https://github.com/54pkp/Aurora-ARM64/actions/runs/50478438626)已逐名通过成就通知与独立成就列表快照的回归，仅新增测试，未更新掌机。实体机上，《VVVVVV》从标题正常退出后，原 Aurora 会话自动回前台；历史请求注意标记的失败变体未触发。目标窗抓帧和同名诱饵拒绝在 ARM64 私域通过，不等于实体座席。详见[交接与剩余条件](archive/odin3-2026-12-19-handoff.zh-CN.md)。

**Aurora v3.1 · 12 月 19 日 21:39（北京时间）**　[第一批](https://github.com/54pkp/Aurora-ARM64/actions/runs/50488072039)在 ARM64 上通过了 Guide 组合键、Decky 重连与窗口恢复测试。[第二、三批合并构建](https://github.com/54pkp/Aurora-ARM64/actions/runs/50489203561)也已通过 CI，包含 Sway 启动重试、讨论区导航和媒体分页修复，等待掌机验证。

**12 月 20 日增量 · 04:05（北京时间）**　[`315172ef`](https://github.com/54pkp/Aurora-ARM64/commit/315172ef21fd317361c22dd916fcc353b65ac95a) 把排行榜下载失败与合法空榜、空页分开：失败不再清空上次有效总数，也不会发出可用的条目句柄。[`20d85eb6`](https://github.com/54pkp/Aurora-ARM64/commit/20d85eb681f0e88de9212a8d5bcbbe0412339462) 修正 Steam 皮肤下详情页窄宽内联元数据的 clamp 边界和属性左轨在紧凑缩放下的命中高度，并移除 Steam QAM 的专用关闭叉号，AuroraDefault 保留原关闭入口。Windows 本地与 ARM64 具名回归、aarch64 check、i18n 及 33 项 Python 守卫通过。未部署掌机，真实 Steam、实体屏与实体按键验收仍未完成。

**12 月 20 日 G10/G11 组 · 04:10（北京时间）**　[`2391b390`](https://github.com/54pkp/Aurora-ARM64/commit/2391b3909fef25e3804591b8a31af0fd3f622330) 修复左菜单中 Guide+X 被吞、捕获释放后迟到退场重开键盘、替代层首帧前失败未走 RETIRE→RESYNC、双 Aurora 实例回焦，以及 Steamworks 浮动键盘按已验证游戏窗口与真实缩放定位并在 150% 缩放下避让字段和草稿栏。ARM64 具名用例 19/19、合并预演 aarch64 check、i18n 8/8 与 33 项 Python 守卫通过。测试在掌机只运行独立二进制，未换包，未签实体 Guide+X、手柄或 1:1；`4c845f02` 与 `5e44f113` 的补记见[交接](archive/odin3-2026-12-19-handoff.zh-CN.md)。

**12 月 20 日 W05 与 early5 · 05:15（北京时间）**　[`8115a7ab`](https://github.com/54pkp/Aurora-ARM64/commit/8115a7ab54b69133ec96375ea63c068d4a5e14e3) 补齐 Steam 模式的 Home、弹窗与电源、左菜单二级、设置、详情与控制器及 OSK。ARM64 具名用例 62/62 通过（QA v4，05:04:01，退出 0；v1 56/62 → v3 61/62 → v4 62/62；修复链为 7 处 `TexturesDelta` clear、4 个 locale 各补 22 个缺键、handoff 弹窗测试时钟），aarch64 check 退出 0、i18n 8/8、33 项 Python 守卫与静态 62/62 通过。[`5c163ab5`](https://github.com/54pkp/Aurora-ARM64/commit/5c163ab571cbaed93ecb55c4ee3955ecf36ec285) 合入 w01-01 的 IPC 重连增量、w01-03 的直出归档证据与 w02-04 的 A05.02 测试：ARM64 具名用例 14/14（QA，05:10:11，退出 0），aarch64 check 退出 0、i18n 8/8、33 项 Python 守卫通过（检查前修了 4 处 `.map(Vec::as_slice)`）。`31133c11` 的 A/B 实机烟测整体通过：切换、看门狗自动回退、A 状态未变。仍不签实机 1:1；G11 请求身份隔离未做；audit 新发现 A-02（QAM「刷新设备」首行半截裁切）与 A-03（多出「单应用音量」行）仍待处理，不计入通过项。详见[交接](archive/odin3-2026-12-19-handoff.zh-CN.md)。

**12 月 21 日 · 17:42（北京时间）**　[`bf373a54`](https://github.com/54pkp/Aurora-ARM64/commit/bf373a5445a4332a04d6c9d4943e2de6220be501) 合入 W177 桥接 P0（PICS 本地化、库计数/排序、BP 启动弹窗、时长/presence），[Linux ARM64 CI](https://github.com/54pkp/Aurora-ARM64/actions/runs/50765212475) 通过并部署到掌机 QA 候选。离线 gap 场景 mock 在 W170 冻结 broad non-art 2% 口径下达到 **535/537**，仍余 gap16-20、gap16-21。掌机 QA W1–W5 累计 244 有效（31 NA、3 invalid、259 未拍），**0 个 Aurora UI 的 gap 过 2%**。六个 P1 桥接包已合并为候选，但被独立审计拦下，未合 main；四个 P2 包仍为候选。详见[12 月 21 日进展](odin3-2026-12-21-progress.zh-CN.md)。
