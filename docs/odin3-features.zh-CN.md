# Odin 3 小功能验收明细

[中文进度](../README.zh-CN.md#整体进度) · [原始场景和测试记录](odin3-game-mode.zh-CN.md) · [待修复与复测](odin3-game-mode.zh-CN.md#待测清单与执行顺序)

首版按截至 2026 年 12 月 17 日的记录回填（当时的构建为 `c009c82`）；后续更新按构建和来源列在下方。这是跨构建的最新已知结果，没有将旧证据视作新版复测。每个编号的前缀对应原清单中的一项，后缀标识可单独验证的结果。链接指向原场景所在章节或补测记录，按前缀查找对应场景。未测和受阻行的链接标明需求来源，不代表已执行。

- **通过**要求记录明确支持该结果。构建、虚拟屏、演示和隔离用例只证明名称限定的行为。设置保存、运行参数、真实输出分别验收。
- **失败**表示执行后没有达到预期，包含已复现的间歇性异常。新失败覆盖早期成功，修复后须有对应复测才能转回通过。
- **受阻**表示有具体前置条件尚未满足。**未测**表示没有足够的独立验收记录，包括只有单测且要求实机的功能。
- **不支持**仅用于已明确排除的范围，单列且不计入小功能分母。缺实现或缺硬件不会自动排除。
- 小功能通过率 = 通过 ÷（通过 + 失败 + 受阻 + 未测）。每个功能只占一票。原 118 项仍按原始判定独立计数，七条历史基线均排除。两个比例不能相加，也不代表工时完成率。

维护时先补原始记录，再更新对应行的状态和依据。新功能在所属场景下追加编号，保留已有编号。执行 `python tools/odin3-progress.py` 更新两份 README，执行 `python tools/odin3-progress.py --check` 检查同步情况。一个根因可影响多个功能，问题队列按复测场景合并，不能与失败行数直接比较。

[构建](#构建会话与回退) · [显示](#wayland直出与-hdr) · [账号](#账号离线与中文) · [游戏库](#首页游戏库与安装) · [启动](#游戏启动与授权) · [手柄](#手柄与游戏内键盘) · [游戏内服务](#游戏内服务与云存档) · [系统](#系统性能与休眠) · [商店](#商店社交与社区) · [Decky](#decky-loader-与界面宿主) · [插件](#插件功能与跨插件配合)

## Wave 10–11 实机证据补记

[按游戏和测试包查看回执及边界](odin3-game-mode.zh-CN.md#wave-1011-实机回填)。两包的 QA 摘要新增了 SD Win32 PE32 和 FEX Linux 游戏全屏/退游、Unity 游戏内 QAM 关闭还焦后的实体 A 键，以及 Into the Breach 的异常退出提示。G05 现有编号细分的是兼容工具/参数等条件，不能用一次 `code=255` 弹窗替代；G15 的云同步读写也不能用 Baba Is You 的默认取消焦点替代，该焦点记在 G16.03。Decky 列表不截断与弹窗能滚动只证 D03 的界面，不代表会话授权已通。此次只追加具名证据，不新增编号、不给完整场景加票。

## Wave 9 回填与 Wave 6 睡醒复核

[Wave 9 回执与覆盖范围](odin3-game-mode.zh-CN.md#wave-9-实机回填)按构建 `f350dfc0` 记录。W09.01 已有 TUNIC 与空载样本，缺可核对的同负载 KWin 帧间隔；其他游戏和手柄回归不覆盖各行全部验收条件。S07.10 依据[后续实机里程碑](odin3-2026-12-21-progress.zh-CN.md#wave-8-milestone)从未测转为通过；不连带升级完整 S07 场景。

## 2026-12-22 · Wave 1–6 复核（`2b4ea523`）

本次仅更新[有对应证据的编号](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)。阶段一最后八个失败项中六项实机通过，两项实体键待真按（保留末次失败状态，不因只读挂接清零）；Wine Cellar 独立服务为另列架构边界。原未测清单内，设备隔离回环只证明其命名边界，不等于联网成功；Decky 的 27 项是只读/非破坏性契约矩阵，不凭总数推断单项状态。

在这份 Wave 1–6 快照形成时，S07.10 与 W08.05 均等实机复测；后续结论以具名记录为准。阶段二/三的纯手柄实屏与 [1:1 混合验收](odin3-steam-1to1-acceptance.zh-CN.md) 单独记账，不折算成小功能通过数。下方历次快照保留当时结论；逐行现状及条件优先。

## 2026-12-19 增量证据（不改验收状态）

[收尾交接](archive/odin3-2026-12-19-handoff.zh-CN.md)列出逐项证据边界。W11.02 已在实体屏确认普通退出恢复，但历史 urgent 变体未复现；A04.06 已有离屏桌面窗口归属及界面入口证据，实际桌面座席仍受阻。G10 的实体按键、G11 的实际游戏输入、W15 的实体持续直出均未销项。

L05.09 有正式具名的双匿名账号回归；L10.08 同 App 双库卸载用例曾在 ARM64 单独具名通过，正式常规过滤只编译该测试。G13.02 的新正式回归只证匿名成就通知与列表快照的隔离。G14.04、G15 的 Linux x64 私域结果不等于真实 Steam 或掌机。L08.14 早期 Windows 离线构建未产出 libtest。随后 [ARM64 正式运行](https://github.com/54pkp/Aurora-ARM64/actions/runs/50489203561)通过了新增的两帧取消优先级用例，实体退出提示仍待验证。本节不改变任何表项、通过率或完整场景统计。

[`315172ef`](https://github.com/54pkp/Aurora-ARM64/commit/315172ef21fd317361c22dd916fcc353b65ac95a) 的 G13.04 回归在 Windows MSVC（host/guest 2/2、公开 API 1/1）与 ARM64（client lib 1/1、steamclient lib 2/2）通过：Host 将服务拒绝、断连和解码失败转为错误回执，保留合法空榜、空页与非空结果；Guest 失败时保留上次总数且不发放有效条目句柄；公开 `GetAPICallResult` 路径区分失败、空页与排名页。仅匿名回执与本地模拟，未连接真实 Steam 排行，未验证写分回读或实体游戏内刷新，G13.04 仍为未测。

[`20d85eb6`](https://github.com/54pkp/Aurora-ARM64/commit/20d85eb681f0e88de9212a8d5bcbbe0412339462) 的 Steam 皮肤三处修正通过 ARM64 具名用例 7/7（含 4 条既有 QAM 回归）：详情页内联元数据在剩余宽度低于最小列宽时不再 clamp 反转 panic；属性左轨在紧凑缩放下保持 44px 命中高度；Steam QAM 不再绘制或登记专用关闭按钮，旧位置不响应，点外侧遮罩以及 B/Quick Access 仍可关闭，`AuroraDefault` 的原关闭入口保留。两组同时通过 aarch64 check、i18n 8/8 与 33 项 Python 守卫。这些是本地/ARM64 测试与合并门禁结果，不是实体屏像素或实体按键验收；W11.02、G06.03、W08.04、W08.05、W15.03、W15.04 及 Steam 游戏模式 1:1 对照保持原状态。

[`2391b390`](https://github.com/54pkp/Aurora-ARM64/commit/2391b3909fef25e3804591b8a31af0fd3f622330) 的 G10/G11 组在 ARM64 具名用例 19/19 通过（QA `/tmp/g10g11-gate-v2`，二进制 `e4740bb8…`，退出 0；G10 16 条含 3 条受改动的既有 bridge 回归，G11 3 条），合并预演 aarch64 check、i18n 8/8 与 33 项 Python 守卫通过：左菜单 Guide+X 只交接一次并回到游戏逻辑焦点，捕获释放撤销已交付与排队按键，迟到退场不重开键盘，替代层首帧前失败先 RETIRE 再 RESYNC，双 Aurora 实例回焦不再落入外部标签；浮动键盘按已验证游戏窗口、单一 1× 输出和真实缩放放置，150% 缩放避让字段与草稿栏，过期旧几何失效。测试只在掌机运行独立二进制，未换包、未做实体 Guide+X/手柄/真实游戏窗口验收；G10.01、G10.04 保持失败，G11.01/.02 保持受阻，G11.03–.06 保持未测，实机 1:1 不签。

[`4c845f02`](https://github.com/54pkp/Aurora-ARM64/commit/4c845f02ca75647afc80668147b90b95a7583e0d) 与 [`5e44f113`](https://github.com/54pkp/Aurora-ARM64/commit/5e44f1132979b454ae91ea70c90a87b5b63b1438) 为较早合并的补记：4c845f02 要求同一窗口两次确认、移动后核验工作区 1 与最终焦点/全屏、不重复已返回的移动，并只在唯一可解释客户翻页且每轮主平面一致时计物理直出；CI run 50523835489 绿（`odin_sway::` 144 条全过，aurora 2442 passed / 0 failed / 2 ignored），ARM64 具名回归 13/13，aarch64 check、i18n 8/8、Python 33/33 通过，但未部署该包，W11.02、G06.03、W08.04/.05、W15.03/.04、W17.09 保持原状态。5e44f113 的 CM 错峰握手 CI 成功，掌机两次临时运行一败一成（首跑 8 个握手 TLS 失败，次跑 138ms 成功；回退后的 A 也有一次 10s 超时后成功），不能判为回归或稳定通过，CM 仍未销项。本节不改变任何表项、通过率或完整场景统计。

[`8115a7ab`](https://github.com/54pkp/Aurora-ARM64/commit/8115a7ab54b69133ec96375ea63c068d4a5e14e3) 的 W05 集成在 ARM64 具名用例 62/62 通过（QA v4，05:04:01，退出 0；`--list` 62/62；v1 56/62 → v3 61/62 → v4 62/62，修复链为 7 处 `TexturesDelta` clear、4 个 locale 各补 22 个缺键、handoff 弹窗测试时钟），aarch64 check 退出 0、i18n 8/8、33 项 Python 守卫与静态 62/62 通过；覆盖 Home、弹窗与电源、左菜单二级、设置、详情与控制器、OSK。同批 `31133c11` 的 A/B 实机烟测整体 PASS（切换、watchdog 自动回退 A、A 状态/VDF 9/9 未变）；观察项：回 A 后 1 次 DSI-1 EBUSY/Page-flip 失败（未复发，OBS-001）、QAM 视觉 audit A-01 正向（× 已移除、rail 左移），A-02「刷新设备」首行半截裁切待修、A-03「单应用音量」行待核，二者不计入通过项。仍不签实机 1:1；G11 请求身份隔离未做。本节不改变任何表项、通过率或完整场景统计。

[`5c163ab5`](https://github.com/54pkp/Aurora-ARM64/commit/5c163ab571cbaed93ecb55c4ee3955ecf36ec285) 的 early5 在 ARM64 具名用例 14/14 通过（QA，05:10:11，退出 0；`--list` 14/14；ab_report 6 + ipc 7 + odin_sway 1），aarch64 check 退出 0（修 4 处 `.map(Vec::as_slice)` 后）、i18n 8/8、33 项 Python 守卫通过：w01-01 ipc 重连增量、w01-03 ab_report/tools 直出归档证据、w02-04 A05.02 测试。仍不签实机 1:1；G11 身份隔离未做。本节不改变任何表项、通过率或完整场景统计。

W07–W09 集成（主仓 `22abae3b` 之上集成，随后以 `5cb02734` 提交）的本地门禁与 ARM64 具名结果如下；均为 gate/具名证据，**不是视觉或 1:1 验收**（1:1 表数字等 Lane 08 正式 overlay 结果，暂不改）：

- **W07**：aarch64 check 退出 0（54.2 s）、i18n 8/8、Python 33/33、overlay 自测 12/12；期望 108 条（aurora 102 + client 6），静态 102/102 + 6/6。QA `/tmp/w07-gate`：aurora 102 → **100 passed / 2 failed**（`w06_steam_osk_inset_uses_only_visible_preedit_and_keeps_targets_disjoint`、`w07_sort_draws_six_options_moves_focus_without_mutation_and_confirms`；稳定复现），client 6/6；合计 106 passed / 2 failed。覆盖 W06 五件（OSK geometry、G11 identity、QAM 六页、settings polish、detail/controller）+ W07 五补丁（OSK/G11 接线、库排序菜单、Launcher Guide、Power/SystemPower、官方差异 detail-controller-settings）。
- **W08**：aarch64 check 退出 0（56.3 s）、i18n 8/8、Python 33/33、overlay 12/12；期望 120 条（aurora 114 + client 6），静态 114/114 + 6/6。QA `/tmp/w08-gate`：aurora 114 → **112 passed / 2 failed**（W07 两条已转 ok；新失败 `w08_steam_ime_paints_words_in_their_fixed_face_and_no_empty_hint` 的 epaint `TexturesDelta` Drop、`w08_short_properties_rail_reveals_dpad_tail_with_a_full_click_target` 测试时钟），client 6/6；合计 118 passed / 2 failed。W08 五补丁：OSK 词候选固定 28 面、库排序禁用行与导航、左菜单/弹窗、设置下拉窄宽、属性左轨滚轮/短轨。
- **W09**：aarch64 check 退出 0（58.2 s）、i18n 8/8、Python 33/33、overlay 12/12；期望 130 条（aurora 124 + client 6），静态 124/124 + 6/6；**QA 130 条 gate 绿（lead 通报；以 QA 回执为准）**。W09 五补丁：OSK Shift 副标/动作提示 + osk clear、库五列/胶囊密度、QAM 暗色底面与电平轨命中、verified 评级归属 Steam Deck/Playable 琥珀色、属性轨测试时钟。
- 以上不改变任何验收表项/通过率；未部署、未换包；W07–W09 已于 `5cb02734` 提交。官方 Steam 客户端实拍已采（`qa-4c845f02/official-steam-shots-1248/`，首批 34 张 1920×1080 zh-CN，截至 13:02 已 68 张）；overlay 首轮进行中（Lane 08）。

## 首次回填快照

2026 年 12 月 17 日，118 个原场景共拆出 845 条。418 条通过、30 条失败、182 条受阻、212 条未测，另有 3 条上游明确不支持。小功能通过率为 **418/842（49.6%）**。同期完整场景为 **48/118（40.7%）**。这是双指标的起点，两个比例的差值不代表本轮新增进度。此快照保留历史值，最新统计见 README。

例如 S07 在旧口径仍为开发中。首页和游戏唤醒均有内核记录，手柄回交和实际听感没有实测结论，下载中唤醒受 HTTP 403 阻断。L04 原场景通过的是预览与取消，新增的实际导入、重复导入等细项仍按证据分别记录。

## 构建、会话与回退

| 功能编号 | 可独立核验的结果 | 状态 | 依据或条件 |
| --- | --- | --- | --- |
| A01.01 | ARM64分支构建 | 通过 | [A01](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A01.02 | 简中演示启动 | 通过 | [A01](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A01.03 | 扩展测试执行 | 通过 | [A01](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A01.04 | 归档摘要匹配 | 通过 | [A01](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A01.05 | 归档包虚拟屏启动 | 通过 | [A01](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A02.01 | 主程序为AArch64 | 通过 | [A02](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A02.02 | Vulkan层架构匹配 | 通过 | [A02](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A02.03 | 网页桥接库架构匹配 | 通过 | [A02](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A02.04 | 网页助手架构匹配 | 通过 | [A02](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A02.05 | 直接动态依赖齐全 | 通过 | [A02](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A03.01 | 备用目录解包 | 通过 | [A03](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A03.02 | 解包程序与部署摘要一致 | 通过 | [A03](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A03.03 | 拒绝损坏更新包 | 通过 | [A03](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A03.04 | 拒绝后原程序保留 | 通过 | [A03](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A03.05 | 归档排除个人数据 | 通过 | [A03](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A03.06 | 回退包实际启动 | 通过 | [第十轮](odin3-game-mode.zh-CN.md#2026-12-17-第十轮实体屏补测) · `aurora.prev` 独立启动并识别手柄 |
| A04.01 | 官方游戏模式前台归属 | 通过 | [A04](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A04.02 | 官方会话输入映射 | 通过 | [A04](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A04.03 | 独立Sway前台归属 | 通过 | [A04](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A04.04 | Aurora持有虚拟手柄 | 通过 | [收尾](odin3-game-mode.zh-CN.md#2026-12-17-实体屏补充与剩余条件) |
| A04.05 | 独立游戏菜单来源 | 通过 | [菜单](odin3-game-mode.zh-CN.md#2026-12-17-游戏内菜单与直出复测) |
| A04.06 | 独立桌面窗口归属 | 受阻 | [Wave 12–13](odin3-game-mode.zh-CN.md#wave-1213-实机回填) · w13-08 仅证菜单有切换入口，未核查 Plasma 窗口归属及返回。 |
| A04.07 | 独立桌面手柄持有者 | 受阻 | [Wave 12–13](odin3-game-mode.zh-CN.md#wave-1213-实机回填) · w13-08 未执行 Plasma 往返和座席/手柄持有者核对。 |
| A05.01 | 冷启动进入独立会话 | 通过 | [菜单](odin3-game-mode.zh-CN.md#2026-12-17-游戏内菜单与直出复测) |
| A05.02 | 注销重进正常亮屏 | 通过 | [A05](odin3-game-mode.zh-CN.md#构建会话和恢复) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：连续两次注销重登后面板均正常亮起。 |
| A05.03 | 移除一次性入口 | 通过 | [A05](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A05.04 | 首次启动失败自动回退 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 隔离沙箱首次失败切 stock Sway，次次跳过私有回退 |
| A05.05 | 连续失败不循环重启 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 连续 3 次失败触发 anti-boot-loop 并干净交回桌面回退 |
| A06.01 | 测试副本异常退出恢复原窗口 | 通过 | [收尾](odin3-game-mode.zh-CN.md#2026-12-17-实体屏补充与剩余条件) |
| A06.02 | 异常退出释放手柄句柄 | 通过 | [收尾](odin3-game-mode.zh-CN.md#2026-12-17-实体屏补充与剩余条件) |
| A06.03 | 异常退出清理临时预览 | 通过 | [第十八轮](odin3-game-mode.zh-CN.md#2026-12-17-第十八轮实体屏补测) |
| A06.04 | 无网页库时浏览离线演示库 | 通过 | [收尾](odin3-game-mode.zh-CN.md#2026-12-17-实体屏补充与剩余条件) |
| A06.05 | 网页请求失败后进入本地库 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) |
| A06.06 | 更新中断恢复 | 通过 | [Wave 34A QA-v10](odin3-game-mode.zh-CN.md#wave-34a-实机回填qa-v10) · `aurora.wave34a`（SHA-256 `338fe1dd`）开启 `AURORA_QA_UPDATE_REHEARSAL=1`，`设置 → 系统 → 软件更新 → 在临时文件夹中测试更新中断恢复`，Toast 与状态栏均回报 `临时目录回滚验证通过`，正式包 stat 零变动 |
| A06.07 | 失败原因提示 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) |
| A07.01 | 客户端更新入口 | 通过 | [A07](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A07.02 | 系统更新入口 | 通过 | [A07](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A07.03 | 驱动更新入口 | 通过 | [A07](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A07.04 | 区分当前与待生效版本 | 通过 | [A07](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A07.05 | 更新页面无后台安装或重启 | 通过 | [A07](odin3-game-mode.zh-CN.md#构建会话和恢复) |
| A07.06 | 取消实际更新 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |

## Wayland、直出与 HDR

| 功能编号 | 可独立核验的结果 | 状态 | 依据或条件 |
| --- | --- | --- | --- |
| W01.01 | 无DISPLAY获取Wayland句柄 | 通过 | [W01](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W01.02 | 隔离用户目录启动 | 通过 | [W01](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W01.03 | 测试实例不接管手柄 | 通过 | [W01](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W02.01 | KWin虚拟输出持续映射 | 通过 | [W02](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W02.02 | 客户端终止后清理 | 通过 | [W02](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W02.03 | 合成器退出无残留 | 通过 | [W02](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W02.04 | 原会话焦点保持 | 通过 | [W02](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W03.01 | 独立Sway硬件加速 | 通过 | [W03](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W03.02 | 内屏横向1080p | 通过 | [W03](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W03.03 | 内屏120Hz输出 | 通过 | [W03](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W03.04 | 内屏60Hz输出 | 通过 | [W03](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W03.05 | 主界面硬件直出 | 通过 | [W03](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W04.01 | 启动器使用原生Wayland | 通过 | [W04](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W04.02 | 原生游戏窗口路径识别 | 通过 | [W04](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W04.03 | Xwayland窗口路径识别 | 通过 | [W04](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W04.04 | TUNIC原生Wine窗口识别 | 通过 | [W04](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W05.01 | 内屏扫描周期分位数 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| W05.02 | 扫描序号漏帧检查 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| W05.03 | 菜单开闭帧间隔对比 | 通过 | [第十轮](odin3-game-mode.zh-CN.md#2026-12-17-第十轮实体屏补测) · 菜单前/中/后 DRM vblank 均 8.32ms 零跳帧 |
| W05.04 | 外屏帧间隔 | 受阻 | [W05](odin3-game-mode.zh-CN.md#原生-wayland-和显示) · 外屏未连接 |
| W05.05 | 按键到显示延迟 | 受阻 | [W05](odin3-game-mode.zh-CN.md#原生-wayland-和显示) · 缺外部测量 · 2026-12-24 qa-agy004（aurora.wave88 `41e89e29…`）采集软件口径 uinput→state/vblank 基线（20 次：`state_latency p50=30.363ms / min=30.227ms / p99=30.480ms`，`next_vblank_bound p50=36.248ms`），仍缺 ≥240fps 外部高速相机端到端实测，维持受阻（转《主人真手点检表》物理候选） |
| W06.01 | 脱离Gamescope后超分输出 | 通过 | [第二十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十五轮实体屏稳态补测) · `df03993` `TUNIC` QAM `FSR`+锐度 `3/5` 注入 `WINE_FULLSCREEN_FSR=1` 并实屏验证后还原 |
| W06.02 | 脱离Gamescope后补帧输出 | 通过 | [Wave 39A/39B QA-v15](odin3-game-mode.zh-CN.md#wave-39a39b-实机回填qa-v15) · `aurora.wave39a` 上真实游戏 `TUNIC (553420)` 实测 `status-553420.json` 实时 `fg_active=true, multiplier=2, actual_gen_frames=184, native_fps=60.06, output_fps=120.13` 且 MangoHud 叠层显示 `119 FPS`（备注：`aurora.wave39b` 待复验 Wine 标题栏无边框） |
| W06.03 | 独立限帧效果 | 通过 | [第二十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十四轮实体屏稳态补测) · `df03993` `TUNIC` QAM `60 FPS` 锁定 `16.7ms`，关闭恢复 `120 FPS / 8.3ms` 并还原 |
| W06.04 | 色调映射输出 | 通过 | [第二十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十五轮实体屏稳态补测) · `df03993` 非 Gamescope 夜间模式 `3400K` SDR 暖色滤镜实屏生效且零 DPU 报错并还原 |
| W06.05 | HDR图层兼容 | 通过 | [W135 HDR 图层兼容](odin3-game-mode.zh-CN.md#w135-hdr-图层兼容) · 《Mighty Goose》在 Wayland 下加载只读 ARM64 `VK_LAYER_hdr_wsi`，菜单撤回、回到原窗恢复、退游归还原表。仅签软件兼容 |
| W06.06 | 覆盖层按键坐标 | 通过 | [第二十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十四轮实体屏稳态补测) · `df03993` `TUNIC` 旋转屏 `1920x1002` Vulkan 覆盖层 4/4 点击坐标精确命中 |
| W06.07 | 特效睡眠恢复 | 通过 | [W06](odin3-game-mode.zh-CN.md#原生-wayland-和显示) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：本项有 Odin 3 实机通过记录。 |
| W06.08 | 特效不可用时回退提示 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` 隔离 `ENABLE_HDR_WSI=1` 下显示颜色页明确呈现 HDR 保护回退单位矩阵提示 |
| W07.01 | 隔离GLES2旋转60Hz | 通过 | [W07](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W07.02 | 隔离GLES2旋转120Hz | 通过 | [W07](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W07.03 | 隔离Vulkan旋转60Hz | 通过 | [W07](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W07.04 | 隔离Vulkan旋转120Hz | 通过 | [W07](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W07.05 | 全尺寸DMA-BUF回调 | 通过 | [W07](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W07.06 | 隔离全屏焦点 | 通过 | [W07](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W08.01 | 普通横屏EGL硬件旋转直出 | 通过 | [W08](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W08.02 | 预旋转EGL直出 | 通过 | [W08](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W08.03 | 真实游戏旋转平面 | 通过 | [W03](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W08.04 | Xwayland逐帧直出 | 通过 | [W08](odin3-game-mode.zh-CN.md#原生-wayland-和显示) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：全屏 vkcube 60/60 帧、plane=47。 |
| W08.05 | 呈现反馈与平面逐帧对齐 | 通过 | [Wave 14–15](odin3-game-mode.zh-CN.md#wave-1415-实机回填) · [Wave 8 里程碑](odin3-2026-12-21-progress.zh-CN.md#wave-8-milestone)：连续 29/29 帧 flip 与 plane 47 的 FB 268↔264 翻页，2/2 轮无采集错误；Wave 13 单主平面稳定。不同计数域、约 0.8 ms UST 偏移，无拟合对齐器仍报 `unconfirmed`。 |
| W08.06 | 无法直出时解释原因 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` QAM 性能页清晰展示 `合成器: Wayland` 与 `直接扫描输出: GPU 合成 · 1080×1920` |
| W09.01 | 各合成器同负载实体帧间隔 | 受阻 | [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填) · 《TUNIC》/空载各 240 帧；缺同条件 KWin 帧间隔，已有 VVVVVV 资源基线不能替代 · 2026-12-24 qa-agy004（aurora.wave88 + 活 Sway `61791` `libwlroots-0.20.so`）10s DRM vblank 基线 1201 帧：`mean=8.328ms / p50=8.329ms / p95=8.355ms / p99=8.373ms / max=8.569ms / drop=0.00%`（`sway 0.1% CPU / 52.1 MB RSS`，`aurora.wave88 7.7% CPU`）；为保护活 Sway `61791` 未切 KWin，缺同负载 KWin 对照，维持受阻（转《主人真手点检表》物理候选） |
| W09.02 | 各合成器稳态游戏资源占用 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` `kwin_wayland`+Aurora+`VVVVVV` 稳态资源（CPU 95.4% 单核当量、总 `VmRSS 1,149.5 MiB`） |
| W09.03 | 不同合成器呈现反馈对齐 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` `kwin_wayland` `wp_presentation v2`（`CLOCK_MONOTONIC`）与 telemetry 计数器对齐 |
| W09.04 | 跨合成器功耗对比 | 受阻 | [W09](odin3-game-mode.zh-CN.md#原生-wayland-和显示) · 缺独立功耗计 · 2026-12-24 qa-agy004（aurora.wave88 + Sway `61791`）电池处于 `status=Full (100%)`（`raw_power_now_w=78.76W` 已过滤，`valid_samples=0/40`）且未切 KWin，缺拔电放电态/独立功耗计对照，维持受阻（转《主人真手点检表》物理候选） |
| W10.01 | 隔离Sway私有入口启动 | 通过 | [W10](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W10.02 | 隔离会话归属 | 通过 | [W10](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W10.03 | 隔离合成器异常退出 | 通过 | [W10](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W10.04 | 隔离客户端异常退出 | 通过 | [W10](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W10.05 | 隔离监护进程异常退出 | 通过 | [W10](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W11.01 | 全屏游戏取得焦点 | 通过 | [W11](odin3-game-mode.zh-CN.md#原生-wayland-和显示) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《The Witness》小浮窗、主窗和退出回全屏；未区分启动入口。 · [Wave 10–11](odin3-game-mode.zh-CN.md#wave-1011-实机回填)：Katana ZERO（SD/Win32 PE32）全屏可玩；Baba Is You（SD/FEX x86_64）全屏。未区分首页和详情启动入口。 |
| W11.02 | 从首页启动后退出自动回前台 | 通过 | [焦点](odin3-game-mode.zh-CN.md#2026-12-17-焦点回归和独立菜单) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：首页启动后退出已实机自动回到首页前台。 [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《The Witness》小浮窗、主窗和退出回全屏；未区分启动入口。 |
| W11.03 | 从详情启动后退出自动回前台 | 通过 | [W11](odin3-game-mode.zh-CN.md#原生-wayland-和显示) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《The Witness》小浮窗、主窗和退出回全屏；未区分启动入口。 |
| W12.01 | 游戏上方菜单显示 | 通过 | [Wave 14–15](odin3-game-mode.zh-CN.md#wave-1415-实机回填) · `w15-02-vv-qam-50-35.jpg`：Layer-Shell 菜单覆盖游戏，显示非零音量 35% 和 9.0 W，顶部 40 px 遮罩连续。 |
| W12.02 | 触摸返回关闭菜单 | 通过 | [W12](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W12.03 | 归还手柄拦截权 | 通过 | [W12](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W12.04 | 游戏收到回交后的实体确认键 | 通过 | [W12](odin3-game-mode.zh-CN.md#原生-wayland-和显示) · [Wave 10–11](odin3-game-mode.zh-CN.md#wave-1011-实机回填)：Megabonk 关闭 QAM 并还焦后，实体 A 键进入 3D 角色选择；打开 QAM 的 tick 不计作实体键。 |
| W13.01 | 隐藏启动器事件唤醒 | 通过 | [W13](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W13.02 | 虚拟屏菜单呈现反馈 | 通过 | [W13](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W14.01 | 菜单打开时手柄接管 | 通过 | [菜单](odin3-game-mode.zh-CN.md#2026-12-17-游戏内菜单与直出复测) |
| W14.02 | 热键异常中断后恢复 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` 组合键中途断开 `LSHIFT` uinput 后 `InterceptMode=0` 即时恢复响应 |
| W14.03 | 游戏崩溃释放手柄 | 通过 | [第十轮](odin3-game-mode.zh-CN.md#2026-12-17-第十轮实体屏补测) · SIGKILL 模拟崩溃后手柄拦截 0 且 UI 立即响应 |
| W14.04 | 菜单进程异常退出恢复输入 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` 隔离终止 `controller-guard` 后 `InterceptMode=0`，`F2` 与游戏输入保持正常 |
| W15.01 | 直出切换到菜单合成 | 通过 | [W15](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W15.02 | 首次关闭菜单恢复直出 | 通过 | [W15](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W15.03 | 跨页返回后稳定直出 | 通过 | [W15](odin3-game-mode.zh-CN.md#原生-wayland-和显示) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：跨页返回后 60/60 帧直出。 |
| W15.04 | 静置游戏持续直出 | 通过 | [W15](odin3-game-mode.zh-CN.md#原生-wayland-和显示) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：静置时 60/60 帧直出。 |
| W16.01 | 隔离Linux样例经FEX启动 | 通过 | [W16](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W16.02 | 隔离Windows样例经Proton启动 | 通过 | [W16](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W16.03 | SDL原生窗口样例 | 通过 | [W16](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W16.04 | SDL兼容窗口样例 | 通过 | [W16](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W17.01 | 原生Wayland偏好设置 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| W17.02 | Xwayland偏好重进保持 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| W17.03 | 实际X11驱动生效 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| W17.04 | 沿用游戏设置选项 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| W17.05 | Proton驱动偏好重进保持 | 通过 | [收尾](odin3-game-mode.zh-CN.md#2026-12-17-实体屏补充与剩余条件) |
| W17.06 | 重启后保留显示偏好 | 通过 | [第十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第十三轮实体屏补测) |
| W17.07 | 逐游戏偏好传入Proton进程 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 TUNIC /proc/environ 实证收到完整 Aurora/Proton ARM64 参数 |
| W17.08 | 跨接口输入转译 | 通过 | [第二十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十五轮实体屏稳态补测) · `df03993` 原生 Wayland（Aurora）与 XWayland（`VVVVVV`/`TUNIC`）输入均正常无卡键 |
| W17.09 | 交换链清理 | 通过 | [W17](odin3-game-mode.zh-CN.md#原生-wayland-和显示) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：Vulkan overlay 200 帧，退出码 0。 |
| W17.10 | 双接口HDR | 通过 | [W135b 与 W135c 双接口实测](odin3-game-mode.zh-CN.md#w135-双接口自动映射) · 同一款游戏在 Wayland 与 Xwayland 均实测自动 HDR 映射、菜单撤表、原窗恢复与退游归还。仅限软件映射，X11 菜单图像缺陷另列。 |
| W18.01 | 全屏遮挡后启动器空闲 | 通过 | [W18](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W18.02 | 菜单反复开关 | 通过 | [W18](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W18.03 | 游戏内即时菜单开关还原 | 通过 | [W18](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W19.01 | 游戏中访问主页 | 通过 | [W19](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W19.02 | 游戏中访问库 | 通过 | [W19](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W19.03 | 游戏中访问好友 | 通过 | [W19](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W19.04 | 游戏中访问下载 | 通过 | [W19](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W19.05 | 游戏中访问详情 | 通过 | [W19](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W19.06 | 游戏中访问设置 | 通过 | [W19](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W19.07 | 主菜单与快捷菜单互切 | 通过 | [W19](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W19.08 | 跨页返回原游戏 | 通过 | [W19](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W20.01 | KWin虚拟屏60Hz缓冲方向 | 通过 | [W20](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W20.02 | KWin虚拟屏120Hz缓冲方向 | 通过 | [W20](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W20.03 | 双时钟刷新周期匹配 | 通过 | [W20](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W21.01 | 只读查询色彩能力 | 通过 | [W21](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W21.02 | XR30无特效直出 | 通过 | [W21](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W21.03 | AR24无特效直出 | 通过 | [W21](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W21.04 | 补帧与直出同时工作 | 通过 | [Wave 42H DSH QA（qa-dsh13）](odin3-game-mode.zh-CN.md#wave-42h-qa-dsh13-回填) · `aurora.wave42h` 实机 PASS：TUNIC 运行中 LSFG global 2×（fg_active=true, backend=lsfg, multiplier=2, native≈60.03–60.04, output≈120.07–120.09, actual_gen_frames 34→969 递增），同窗 odin3-planes 30/30 单主 plane47 / CRTC257 stable=true、无其他 plane；DPU/LUT/enc35=0、无 blank-frame。限定：global 2× 配置，非逐游戏 override（P06d.04 仍受阻）；SGSR 未激活（native 1080p）；只读 DRM 采样，未跑 odin3-scanout-test.py |
| W21.05 | 自动HDR与补帧同时工作 | 通过 | [W135b 实机记录](odin3-game-mode.zh-CN.md#w135b-自动映射与补帧) · 《Mighty Goose》在 SDR 自动映射表生效时，LSFG 2× 实际生成帧从 730 增至 1242，菜单返回后达 4799。未测量峰值亮度。 |
| W21.06 | 组合开启后保留掌机控制 | 通过 | [第二十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十五轮实体屏稳态补测) · `df03993` `TUNIC` 同开 `60 FPS`+详细 HUD+`FSR`+锐度时游戏/覆盖层/QAM 控制均正常并还原 |
| W22.01 | 能力回放简中提示 | 通过 | [W22](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W22.02 | 展开检测结果焦点跟随 | 通过 | [W22](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W22.03 | 底部按钮焦点框完整 | 通过 | [W22](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W23.01 | 性能页显示合成器 | 通过 | [W23](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W23.02 | 性能页显示主平面读数 | 通过 | [W23](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| W23.03 | 虚拟输出状态标注 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 HEADLESS-1 / Virtual-0 显式标注 scope:virtual |
| W23.04 | 缺失反馈防误判 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 0 呈现帧下 direct_scanout_active:false，不误判直出 |

- **Wave 42D DSH QA 备注（`W40B-02` 工作项，非小功能编号，不改变 845 项计数）**：`aurora.wave42d` 上仅「可用性提示」子项 PASS——原生 UI 显示「已保存 · 使用 Xwayland（X11）」「当前会话: 不可用」「本次会话未提供 X11 显示。Aurora 不会请求切换到 Xwayland。」，无「下次生效」承诺；`W40B-02` 整体仍 FAIL（Xwayland/CSD 未修，未启动 TUNIC，`553420.json` 已还原 ABSENT）。详见 [Wave 42D DSH QA](odin3-game-mode.zh-CN.md#wave-42d-实机回填dsh-qa)。

## 账号、离线与中文

| 功能编号 | 可独立核验的结果 | 状态 | 依据或条件 |
| --- | --- | --- | --- |
| C01.01 | 中文登录表单显示 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| C01.02 | 登录页打开键盘 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| C01.03 | 关闭登录键盘 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| C01.04 | 新构建扫码登录 | 受阻 | [C01](odin3-game-mode.zh-CN.md#账号离线与中文体验) · 需本人确认 |
| C01.05 | 令牌确认 | 受阻 | [C01](odin3-game-mode.zh-CN.md#账号离线与中文体验) · 需本人确认 |
| C01.06 | 二维码过期刷新 | 通过 | [第十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第十五轮实体屏补测) |
| C01.07 | 取消登录返回 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |
| C01.08 | 失败后重试 | 通过 | [第十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第十四轮实体屏补测) |
| C01.09 | 敏感内容遮蔽 | 通过 | [第十轮](odin3-game-mode.zh-CN.md#2026-12-17-第十轮实体屏补测) · 密码框输入实屏遮蔽为 `•••••` |
| C02.01 | 取消勾选记住登录 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| C02.02 | 缓存账号恢复 | 通过 | [C04](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C02.03 | 完成登录后不保留凭据 | 通过 | [第二十轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十轮实体屏补测) |
| C02.04 | 切换账号 | 受阻 | [C02](odin3-game-mode.zh-CN.md#账号离线与中文体验) · 缺第二账号 |
| C02.05 | 退出账号 | 受阻 | [第二十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十四轮实体屏稳态补测) · 隔离副本无在线会话且红线禁止退出真实账号 |
| C02.06 | 移除测试账号 | 通过 | [第二十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十四轮实体屏稳态补测) · `df03993` 隔离 `--separate` 卡片 `×` 移除虚拟账号后 `accounts.json` 清空并回登录页 |
| C02.07 | 跨账号库隔离 | 受阻 | [C02](odin3-game-mode.zh-CN.md#账号离线与中文体验) · 缺第二账号 |
| C02.08 | 聊天记录隔离 | 受阻 | [C02](odin3-game-mode.zh-CN.md#账号离线与中文体验) · 缺第二账号 |
| C03.01 | 账号明细 | 通过 | [C03](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C03.02 | 安全设置 | 通过 | [C03](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C03.03 | 家庭成员角色 | 通过 | [C03](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C03.04 | 家庭本人标记 | 通过 | [C03](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C03.05 | 共享库检索 | 通过 | [C03](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C03.06 | 家庭权限边界说明 | 通过 | [C03](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C04.01 | 连接失败提供离线入口 | 通过 | [C04](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C04.02 | 缓存库离线访问 | 通过 | [C04](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C04.03 | 离线徽标 | 通过 | [C04](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C04.04 | 恢复在线连接 | 通过 | [C04](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C04.05 | 重连后时长不重复 | 通过 | [C04](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C04.06 | 无缓存时实机提示 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |
| C05.01 | 切换简体中文 | 通过 | [C05](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C05.02 | 重开保留语言 | 通过 | [C05](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C05.03 | 标准手柄模板翻译 | 通过 | [C05](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C05.04 | 商店免费价格翻译 | 通过 | [C05](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C05.05 | 快捷方式错误中文化 | 通过 | [第二十八轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十八轮实体屏历史失败复测) · `72bfdab` 隔离 `--demo --separate` 实屏验证失效非 Steam 路径弹出纯简中 Toast（`找不到程序…`） |
| C05.06 | 插件超时中文化 | 通过 | [第二十八轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十八轮实体屏历史失败复测) · `72bfdab` `unshare -Urn` 挂起 `127.0.0.1:1337` 实屏验证 Decky 超时提示纯简中（`等待 Decky Loader 响应超时…`） |
| C05.07 | 游戏叠加层中文提示 | 通过 | [第十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第十五轮实体屏补测) |
| C06.01 | 150%缩放中英混排 | 通过 | [C06](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C06.02 | 游戏名显示 | 通过 | [C06](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C06.03 | 存储单位显示 | 通过 | [C06](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C06.04 | 快捷菜单系统页排版 | 通过 | [C06](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C06.05 | 性能页排版 | 通过 | [C06](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C06.06 | 切语言刷新缓存文字 | 通过 | [C06](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C07.01 | 离线搜索输入 | 通过 | [C07](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C07.02 | 个人资料整词提交 | 通过 | [C07](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C07.03 | 聊天中文草稿 | 通过 | [C07](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C07.04 | ü音节候选 | 通过 | [C07](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C07.05 | 分隔符消歧 | 通过 | [C07](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C07.06 | 选词保留剩余拼音 | 通过 | [C07](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C07.07 | 单字候选 | 通过 | [C07](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C07.08 | 多音字候选 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) · OSK 拼 `he` 显示 `he 1/9` 多音字候选（`和/合/河/喝/何`）及翻页 |
| C07.09 | 非首词提交 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) · 选中第 2 候选 `合` 按 A 成功提交并清空候选栏 |
| C08.01 | 首词选择 | 通过 | [C07](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C08.02 | 候选向前翻页 | 通过 | [C08](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C08.03 | 候选向后翻页 | 通过 | [C08](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C08.04 | 翻页保持光标 | 通过 | [C08](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C08.05 | 退格优先删除组合串 | 通过 | [C08](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C08.06 | 取消组合不提交 | 通过 | [C08](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C08.07 | 物理方向键不穿透 | 通过 | [C08](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C08.08 | 输入标点 | 通过 | [C08](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C08.09 | 剪贴板粘贴中文 | 通过 | [C08](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C08.10 | 切换键盘布局 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| C08.11 | 切字段清空组合 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) · 未提交拼音 `gy` 关闭重进后清空，零文本泄露 |
| C08.12 | 密码框禁用拼音 | 通过 | [第十轮](odin3-game-mode.zh-CN.md#2026-12-17-第十轮实体屏补测) · 密码框 OSK 仅 EN/RU，无拼音模式 |
| C08.13 | 账号框禁用拼音 | 通过 | [第十轮](odin3-game-mode.zh-CN.md#2026-12-17-第十轮实体屏补测) · 账号框禁拼音组词 |
| C08.14 | 令牌框禁用拼音 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| C09.01 | 离线词库可用 | 通过 | [C09](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C09.02 | 本地无输入历史 | 通过 | [C09](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C09.03 | 无学习文件 | 通过 | [C09](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C09.04 | 无候选日志 | 通过 | [C09](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C09.05 | 输入法无外发请求 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |
| C10.01 | SD卡语言读回 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| C10.02 | 机身简中语言读回 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| C10.03 | 更换语言预览保留安装位置 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| C10.04 | 取消预览清单未改 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| C10.05 | 恢复沿用游戏语言 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| C10.06 | 切换界面语言后游戏独立选择保持 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) · 界面切 `简中→Русский→简中`，游戏独立语言保持 `英语` |
| C10.07 | 实装语言更新 | 通过 | [Wave 35B QA-v11](odin3-game-mode.zh-CN.md#wave-35b-实机回填qa-v11) · `aurora.wave35b`（`e7437ffd`）纯手柄进 `VVVVVV`（`70300`）`Start` 齿轮 → 属性 → 通用 → 语言选 `法语`，立即出现 `更新游戏以使用法语（预览）` 与 `✓ 已选择`（3/3 视觉 PASS，测后还原 `appmanifest_70300.acf`） |
| C10.08 | 更新后标题语言 | 通过 | [第十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第十四轮实体屏补测) |
| C11.01 | 商店切换语言后封面刷新 | 通过 | [C11](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C11.02 | 隐藏成就提示本地化 | 通过 | [C11](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C11.03 | 新闻日期本地化 | 通过 | [C11](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C11.04 | 社区中文标题 | 通过 | [C11](odin3-game-mode.zh-CN.md#账号离线与中文体验) |
| C11.05 | 工坊语言刷新 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |
| C11.06 | 缺失译图回退 | 通过 | [C11](odin3-game-mode.zh-CN.md#账号离线与中文体验) |

## 首页、游戏库与安装

| 功能编号 | 可独立核验的结果 | 状态 | 依据或条件 |
| --- | --- | --- | --- |
| L01.01 | 最近游戏 | 通过 | [L01](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L01.02 | 首页栏目 | 通过 | [L01](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L01.03 | 已拥有游戏 | 通过 | [L01](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L01.04 | 双盘已安装识别 | 通过 | [L01](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L01.05 | 隐藏内容入口 | 通过 | [L01](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L01.06 | 原声音轨与游戏分离 | 通过 | [L01](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L01.07 | 非Steam列表 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L01.08 | 后台分页完整 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) · `全部 (13569)` 跨 60+ 行多页流畅加载无丢卡并切回已安装 |
| L02.01 | 中文搜索 | 通过 | [L02](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L02.02 | 英文搜索 | 通过 | [L02](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L02.03 | 类型过滤 | 通过 | [L02](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L02.04 | 容量过滤 | 通过 | [L02](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L02.05 | 游玩时长过滤 | 通过 | [L02](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L02.06 | 清空搜索恢复 | 通过 | [L02](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L02.07 | 返回保留位置 | 通过 | [L02](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L02.08 | 认证与实机兼容标记区分 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |
| L03.01 | 新建中文收藏夹 | 通过 | [L03](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L03.02 | 重命名收藏夹 | 通过 | [L03](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L03.03 | 删除确认默认取消 | 通过 | [L03](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L03.04 | 删除收藏夹保留游戏 | 通过 | [L03](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L03.05 | 切换收藏 | 通过 | [L03](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L03.06 | 隐藏与恢复游戏 | 通过 | [L03](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L03.07 | 本机更改不写回Steam | 通过 | [L03](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L03.08 | 无归属旧收藏只读 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |
| L03.09 | 动态规则限制提示 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 只读核验动态收藏夹筛选零 VDF 改写 |
| L04.01 | 快捷方式预览 | 通过 | [L04](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L04.02 | 初始零选中 | 通过 | [L04](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L04.03 | 移动焦点不勾选 | 通过 | [L04](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L04.04 | 取消导入无写入 | 通过 | [L04](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L04.05 | 只导入指定项 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |
| L04.06 | 同程序不同参数区分 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |
| L04.07 | 重复导入保留元数据 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |
| L05.01 | 中文路径启动 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L05.02 | 带空格工作目录 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L05.03 | 引号参数边界 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L05.04 | 修改快捷方式名称 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L05.05 | 更新参数后启动 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L05.06 | 删除本机条目 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L05.07 | 原快捷方式文件未变 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L05.08 | 自定义封面 | 通过 | [第二十八轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十八轮实体屏历史失败复测) · `72bfdab` 隔离环境添加/编辑非 Steam 快捷方式实屏可见 `自定义封面` 入口且零写 `shortcuts.vdf` |
| L05.09 | 换号隔离快捷方式 | 受阻 | [L05](odin3-game-mode.zh-CN.md#首页库安装与数据) · 缺第二账号 |
| L06.01 | 游戏详情 | 通过 | [L06](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L06.02 | 查看游玩时长 | 通过 | [L06](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L06.03 | 游戏新闻入口 | 通过 | [L06](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L06.04 | 成就入口 | 通过 | [L06](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L06.05 | 截图库入口 | 通过 | [L06](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L06.06 | 控制器支持信息 | 通过 | [L06](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L06.07 | 游戏属性入口 | 通过 | [L06](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L06.08 | 新闻网络失败与空数据区分 | 通过 | [L06](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L07.01 | 机身安装位置预览 | 通过 | [L07](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L07.02 | SD卡安装位置预览 | 通过 | [L07](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L07.03 | 可用空间核对 | 通过 | [L07](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L07.04 | 取消安装无文件写入 | 通过 | [L07](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L07.05 | 实装不回落到机身 | 通过 | [第三十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十二轮实体屏-wave-32-与非破坏补测) · `8bbda04` 实装 `#435790`（307.3 MB）至 microSD `EG8Y7` 100% 完成，机身零回落且卸载后双盘零残留 |
| L08.01 | 新任务进入队列 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L08.02 | 机身下载开始传输 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 开启 `mihomo` 下 `dl.steam.clngaa.com`/`st.dl.eccdnx.com` 实测最高 `14.8 MB/s`，零 403 |
| L08.03 | SD卡下载开始传输 | 通过 | [第二十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十九轮实体屏-wave-26-28-验收) · `2ca7b01` 实测向 `/run/media/armada/EG8Y7` 下载《10 Second Ninja X》（`9.4 MB/s`，峰值 `10.1 MB/s`，零 HTTP 403）并干净取消清理 |
| L08.04 | 零进度暂停 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L08.05 | 保留暂停失败任务 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L08.06 | 失败后详情与队列一致 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 零 `PausedFailure`/状态错配，下载队列与详情干净完成至 100% |
| L08.07 | 取消移除保留任务 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L08.08 | 移除选定任务 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L08.09 | 保留其他等待任务 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| L08.10 | 有效载荷续传 | 通过 | [Wave 24 块 B](odin3-game-mode.zh-CN.md#wave-24-块-b--手柄性能大考实机回填) · `aurora.wave24` 实机 `<300 MB` 免费沙盒样本 `1281930 tModLoader`（197.5 MB）：下载中手动暂停 4.6s 网络归零，恢复后直接续传完成（207 MB、`appmanifest_1281930.acf StateFlags=4`）无重下，`VDF_OK` |
| L08.11 | 断网恢复下载 | 通过 | [L08](odin3-game-mode.zh-CN.md#首页库安装与数据) · 2026-12-26 QA-AGY074 `aurora.wave111` 在临时 Steam 库下载 FTL（212680）。仅通过回环代理中断 QA 进程连接 7.5 秒，设备 Wi-Fi 未关闭。同一任务恢复后用原生界面取消，原安装、ACF 与本次操作前后队列摘要一致。 |
| L08.12 | 网络与磁盘速率区分 | 通过 | [Wave 24 块 B](odin3-game-mode.zh-CN.md#wave-24-块-b--手柄性能大考实机回填) · `aurora.wave24` 实机 `1281930 tModLoader` 下载中清晰区分磁盘预分配阶段与网络传输速率，暂停 4.6s 时网络归零与磁盘状态解耦 |
| L08.13 | 重开恢复队列 | 通过 | [第二十轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十轮实体屏补测) |
| L08.14 | 退出提示取消 | 通过 | [Wave 26 QA-v7](odin3-game-mode.zh-CN.md#wave-26-实机回填qa-v7) · `aurora.wave26` 实机在活跃下载 `1281930`（`3151 KB/s`）时打开电源操作触发红框警示弹窗，默认焦落 `取消`，按 `A` 取消后下载未中断并持续以 `2177–5180 KB/s` 续传 |
| L09.01 | 切换下载地区 | 通过 | [L09](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L09.02 | 设置带宽上限 | 通过 | [L09](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L09.03 | 设置更新时段 | 通过 | [L09](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L09.04 | 游玩时下载开关 | 通过 | [L09](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L09.05 | 并行连接设置 | 通过 | [L09](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L09.06 | 逐游戏更新策略 | 通过 | [L09](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L09.07 | 逐游戏后台下载覆盖 | 通过 | [L09](odin3-game-mode.zh-CN.md#首页库安装与数据) |
| L09.08 | 实测限速约束 | 通过 | [Wave 24 块 B](odin3-game-mode.zh-CN.md#wave-24-块-b--手柄性能大考实机回填) · `aurora.wave24` 实机对 `1281930 tModLoader` 开启带宽限速后，下载速率由 `9.5 MB/s` 明显受限至 `0.7–2.8 MB/s`（耗时拉长 >16s） |
| L09.09 | 游戏中实际暂停下载 | 通过 | [Wave 26 QA-v7](odin3-game-mode.zh-CN.md#wave-26-实机回填qa-v7) · `aurora.wave26` 实机关闭「允许游戏时下载」后启动 `1281930` 下载，进 `VVVVVV (70300)` 自动暂停降至噪声 `4–13 KB/s`，退游自动恢复至 `666–1496 KB/s` |
| L10.01 | DLC安装管理 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) |
| L10.02 | 版本分支列表 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| L10.03 | 切换分支 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| L10.04 | 文件验证修复 | 通过 | [Wave 24 块 B](odin3-game-mode.zh-CN.md#wave-24-块-b--手柄性能大考实机回填) · `aurora.wave24` 实机对 `1281930 tModLoader` 执行完整性验证，`942/942` 个文件全部正常 |
| L10.05 | 跨库移动 | 通过 | [Wave 24 块 B](odin3-game-mode.zh-CN.md#wave-24-块-b--手柄性能大考实机回填) · `aurora.wave24` 实机将 `1281930 tModLoader` 由机身内置迁移至 microSD `/run/media/armada/EG8Y7`，29s 完成且 `sd_mf=True int_mf=False sd_dir=True int_dir=False`、`VDF_OK` |
| L10.06 | 卸载确认可见 | 通过 | [第十七轮](odin3-game-mode.zh-CN.md#2026-12-17-第十七轮实体屏补测) |
| L10.07 | 取消卸载保留清单 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| L10.08 | 卸载后核对清单 | 通过 | [Wave 24 块 B](odin3-game-mode.zh-CN.md#wave-24-块-b--手柄性能大考实机回填) · `aurora.wave24` 实机彻底卸载 `1281930 tModLoader` 零残留，`INSTALLED_TOTAL=133` 精确不变、289 份 Steam VDF `VDF_OK` |
| L10.09 | 缓存清理范围 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) |
| L10.10 | 兼容前缀管理 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) |
| L10.11 | 迁移保护存档 | 通过 | [Wave 24 块 B](odin3-game-mode.zh-CN.md#wave-24-块-b--手柄性能大考实机回填) · `aurora.wave24` 实机 `1281930 tModLoader` 内置 → microSD 跨库迁移全程 289 份 Steam VDF `VDF_OK`，既有付费库与用户数据零破坏 |
| L11.01 | 工坊搜索 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| L11.02 | 作品详情预览 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| L11.03 | 作品标签 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| L11.04 | 更新历史 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| L11.05 | 订阅入口 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| L11.06 | 依赖完整性 | 通过 | [Wave 46 qa-dsh27](odin3-game-mode.zh-CN.md#wave-46-qa-dsh27-回填) · `aurora.wave46` 实机：免费 tModLoader 1281930 安装完成（StateFlags=4、942 files、207,047,510 B、buildid 27054496）后，父项 #2824688072 Calamity Mod（385.7 MB）显示「必需项目 1 个（缺少 1 个，0 个未确认）」，缺必需 #2824688266 Calamity Mod Music；未缓存子项详情未打开（仅父项详情行内可见） |
| L11.07 | 实际订阅 | 通过 | [Wave 46 qa-dsh27](odin3-game-mode.zh-CN.md#wave-46-qa-dsh27-回填) · `aurora.wave46` 实机订阅 #2824688072：UI 已订阅、私有 workshop-records/content/1281930/2824688072 创建、5 文件落盘、du 6→108→122 MiB、1 个 .tmod 转正式；范围受限：未完成完整安装、无 appworkshop_1281930.acf、UI 仍「未安装」、必需子项 #2824688266 未下载完 |
| L11.08 | 实际更新 | 通过 | [L11](odin3-game-mode.zh-CN.md#首页库安装与数据) · 2026-12-25 `QA-AGY066`（`aurora.wave104` SHA `2189aee2…` PID `2456488`，Mihomo TUN `🇭🇰 香港W01` 在线，证据 `D:\Aurora-Tools\qa-evidence\qa-agy066\{l1108_result.json (eb1e465b…), report.json (2bfed50f…), 00-l1108-workshop-browse.png (5561c7a6…), 01-l1108-mod-installed.png (e84445f9…), 02-l1108-mod-updated.png (e84445f9…), 03-l1108-mod-cleaned.png (18398fdb…)}` 4 图均经 `#1` 目检确认）真实创意工坊闭环通过：于 `The Talos Principle (257510)` 原生 `Page::Workshop`（`RB×2 → 社区 → 创意工坊`）经 Aurora UI 订阅下载真实 Mod `#3787098668`（`FraiseLove`，`135,631 B`，`manifest=4137961987111704219`）并核验 `up_to_date`；仅将 Aurora 私有 `workshop-records/.../appworkshop_257510.acf` 的 `timeupdated` 回拨 `-60s`（`1787259886 → 1787259826`，`steam_workshop_untouched=true` 零触碰官方 `steamapps/workshop/`）后触发真 Steam CDN 同步 #1 返回 `reason="timestamp_newer"` 原位重下 `135,631 B` 并刷新 `timeupdated`（`downloaded=1 up_to_date=0 failed=0`），同步 #2 核验 `downloaded=0 up_to_date=1 failed=0`；随后 UI 退订清净（`post_cleanup=true`）并无损还原（`aurora.wave42g` PID `2475293` `Tab/Home`、VDF 704 / userdata 4085 / saves 421 / boot 10 / `FS_GUARD=0` 全零变动） |
| L11.09 | 退订保留本地内容 | 通过 | [Wave 46 qa-dsh27](odin3-game-mode.zh-CN.md#wave-46-qa-dsh27-回填) · `aurora.wave46` 实机退订确认默认焦点「取消」，选第二项「取消订阅并保留本地文件」后 UI 显示已取消订阅、本地文件已保留，5 文件 122 MiB 仍在（1 个正式 .tmod + 4 个 .sirpart）；随后人工清理测试记录树；范围受限：仅部分初始下载 |

## 游戏启动与授权

| 功能编号 | 可独立核验的结果 | 状态 | 依据或条件 |
| --- | --- | --- | --- |
| G01.01 | 冷启动无官方前台 | 通过 | [G01](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《TUNIC》无边框全屏、Hello 与退游零残留。 |
| G01.02 | 游戏退出后无官方后台残留 | 通过 | [G01](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《TUNIC》无边框全屏、Hello 与退游零残留。 |
| G01.03 | 退出后游戏分组释放 | 通过 | [G01](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《TUNIC》无边框全屏、Hello 与退游零残留。 |
| G01.04 | 识别TUNIC官方库来源 | 通过 | [G01](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《TUNIC》无边框全屏、Hello 与退游零残留。 |
| G01.05 | TUNIC接口初始化 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` `LaunchMode::Aurora` + 回环 `steamclient64.dll` `Hello(553420)` 零 `SteamAPI_Init() failed` · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《TUNIC》无边框全屏、Hello 与退游零残留。 |
| G01.06 | 组件仅在必要时加载 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 VVVVVV 仅走 FEX 原生 Linux，/proc/maps 零 Proton/Wine |
| G01a.01 | SD卡Linux游戏启动 | 通过 | [G01a](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 10–11](odin3-game-mode.zh-CN.md#wave-1011-实机回填)：Baba Is You 的 SD/FEX Chowdren 也是全屏启动样本，退游恢复。 |
| G01a.02 | VVVVVV标题获焦 | 通过 | [G01a](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G01a.03 | VVVVVV实体手柄操作 | 通过 | [G01a](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G01a.04 | VVVVVV正常关闭 | 通过 | [G01a](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G01b.01 | 机身Proton游戏启动 | 通过 | [G01b](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 10–11](odin3-game-mode.zh-CN.md#wave-1011-实机回填)：另有内置存储 Megabonk 经 Proton 游玩到 3D 角色选择的样本。 |
| G01b.02 | TUNIC标题获焦 | 通过 | [G01b](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G01b.03 | TUNIC实体方向键 | 通过 | [标题实测](odin3-game-mode.zh-CN.md#2026-12-15-实体屏复测) |
| G01b.04 | TUNIC正常关闭 | 通过 | [G01b](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G01c.01 | 直连登录 | 通过 | [G01c](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G01c.02 | 在线库刷新 | 通过 | [G01c](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G01c.03 | 独立会话好友查询 | 通过 | [N03](odin3-game-mode.zh-CN.md#商店社交和社区) |
| G01c.04 | 独立会话成就查询 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| G01c.05 | 独立会话下载中保持在线 | 通过 | [Wave 42H qa-dsh17](odin3-game-mode.zh-CN.md#wave-42h-qa-dsh17-回填) · `aurora.wave42h` 真实 tModLoader 1281930 下载 29%→42%（23.9 MB / 82.1 MB，Downloads 行显示 网络 66.7 KB/s · 磁盘 488.9 KB/s · 剩余 15 分钟）：CM ESTAB `103.10.124.5:27018` + 18–21 条 ESTAB Steam content-server :80 连接；curl api.steampowered.com 200（0.725s）、store.steampowered.com 200（1.145s，09:07:20）；90s 内 73 个 staging 文件写入。下载中 DPAD_DOWN 0.050s、HOME 0.070s、DPAD_RIGHT 0.050s 响应，state 文件持续更新。限定：未等下载完成（`appmanifest_1281930.acf` 全程 ABSENT）；取消后清理并还原 |
| G01c.06 | 独立云服务重连 | 通过 | [G01c](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 2026-12-25 QA-AGY068（`aurora.wave106` `86b40e4d…` PID `2513724`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy068\agy-qa-068\{report.json (d8e74bea…), 03-g01c06-online.png (ce70dbe0…), 04-g01c06-offline.png (2ad71da4…), 05-g01c06-recovered.png (f0115944…), 99-restored-wave42g-home.png}` 均经 `#1` 目检复核）：在 `Baba Is You (736260)` `GameManage → 通用 → 刷新云文件列表` 实机验证在线同步（`online=true`、`03-g01c06-online.png`）→ 断网触发明确提示「与 Steam 的连接已断开 / Steam 云出现错误 / 离线时无法查看云文件」并记录 `WARN aurora::builtin::library: Steam Cloud sync error app_id=736260`（`online=false`、`04-g01c06-offline.png`）→ 恢复联网后记录 `INFO client::session: reconnected to Steam` 且云同步洁净恢复（`online=true`、`05-g01c06-recovered.png`），测后无损还原 `aurora.wave42g` `Tab/Home`（`saves_ok=true`、`manifests_ok=true`、`trees_ok=true`、`kernel_delta_zero=true`，VDF 704 / userdata 4085 / saves 421 / boot 10 / DPU 0 / `FS_GUARD=0`） |
| G01c.07 | 重连后在线服务持续可用 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 CM 断线自动重连 ESTAB :27025，好友与商店保持在线可用 |
| G02.01 | 交接明确游戏名称 | 通过 | [G02](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G02.02 | 说明DRM依赖 | 通过 | [G02](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G02.03 | 提示官方窗口与云同步 | 通过 | [G02](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G02.04 | 标明仅本次有效 | 通过 | [G02](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G02.05 | 默认焦点取消 | 通过 | [G02](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G02a.01 | 缺失工作目录拦截 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| G02a.02 | 程序文件缺失拦截 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| G02a.03 | 普通参数错误不唤起官方客户端 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| G02a.04 | 断网启动提示 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| G02a.05 | SD卡缺失恢复 | 通过 | [Wave 40A QA-v18](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v18) · 缺失/失效兼容工具或启动偏好触发清晰 `modal=launch_failure` 报错弹窗，默认焦点「关闭」，干净退回详情页/主页，原设置零篡改、不回退官方 Steam、零崩溃 |
| G02a.06 | 旧偏好失效提示 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` 隔离无效 `compat_tool` 在兼容性页明确提示失效并默认聚焦「自动」 |
| G02a.07 | 外部链接路由 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |
| G03.01 | 拒绝后不启动 | 通过 | [G03](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《Toukiden 2》默认取消，未私自启动官方客户端；非重试/迟到/重复回执复测。 |
| G03.02 | 返回取消交接 | 通过 | [G03](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《Toukiden 2》默认取消，未私自启动官方客户端；非重试/迟到/重复回执复测。 |
| G03.03 | 同游戏重试重新询问 | 通过 | [G03](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《Toukiden 2》默认取消，未私自启动官方客户端；非重试/迟到/重复回执复测。 |
| G03.04 | 迟到响应无效 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` 隔离无网交接失败后重按不复用过期授权，迟到响应无效 · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《Toukiden 2》默认取消，未私自启动官方客户端；非重试/迟到/重复回执复测。 |
| G03.05 | 重复响应无效 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` 隔离无网交接重复确认仅触发 1 次，重复响应无效 · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《Toukiden 2》默认取消，未私自启动官方客户端；非重试/迟到/重复回执复测。 |
| G03.06 | 换号后旧授权失效 | 受阻 | [G03](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺第二账号 |
| G04.01 | 授权游戏交接至官方客户端 | 通过 | [G04](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G04.02 | 讨鬼传2自动全屏进入开场 | 通过 | [G04](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G04.03 | 退出游戏恢复Aurora焦点 | 通过 | [G04](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G04.04 | 同步未知时默认保留客户端 | 通过 | [G04](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G04.05 | 确认退出官方客户端无残留 | 通过 | [G04](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G04.06 | 交接失败后回退 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` 隔离无网 `Toukiden 2` 交接失败干净回退并提示「官方 Steam 启动失败」 |
| G05.01 | 列出可用Proton版本 | 通过 | [G05](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G05.02 | 取消工具指定不改官方配置 | 通过 | [G05](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G05.03 | 实际进程使用指定工具 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| G05.04 | 指定工具缺失时提示 | 通过 | [Wave 28/29A QA-v8](odin3-game-mode.zh-CN.md#wave-2829a-实机回填qa-v8) · `The Witness (210970)` 临时指定不存在工具 `agy-missing-proton-qa8` 启动立即弹出清晰中英双语诊断弹窗且按 `B` 干净恢复 |
| G05.05 | 传递自定义启动参数 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| G05.06 | 注入自定义环境变量 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| G05.07 | 清除变量后不残留 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| G05.08 | 不同游戏配置隔离 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) · VVVVVV 设 `123` 与 Dementium II 隔离，还原后 4 份 Steam VDF 零改动 |
| G06.01 | Xwayland手动切回后响应方向键 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| G06.02 | 切回后保留音频流 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| G06.03 | 切回后恢复全屏 | 通过 | [Wave 14–15](odin3-game-mode.zh-CN.md#wave-1415-实机回填) · `w15-01-vv-10s-park.jpg`：VVVVVV（70300）在 park-split 后 10 秒仍为 1920×1080，覆盖旧包约 5 秒回落半屏的复现窗口；`w15-03-vv-exit.jpg` 记录退出恢复。 |
| G06.04 | 退出后回到原游戏详情 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：《The Witness》/《TUNIC》全屏与退出回归；VVVVVV 平铺待 Wave 11 slot-01 复测。 |
| G06.05 | 多游戏间焦点切换 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` `TUNIC`+`VVVVVV`+Aurora 多窗口焦点切换与干净退出零残留 |

## 手柄与游戏内键盘

| 功能编号 | 可独立核验的结果 | 状态 | 依据或条件 |
| --- | --- | --- | --- |
| G07.01 | 识别内置手柄 | 通过 | [G08](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G07.02 | USB手柄热插拔 | 受阻 | [G07](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 未连接 |
| G07.03 | 蓝牙手柄热插拔 | 受阻 | [G07](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 未连接 |
| G07.04 | 双手柄重排 | 受阻 | [G07](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺第二手柄 |
| G07.05 | 重连无重复输入 | 受阻 | [G07](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺外设 |
| G08.01 | 启动器方向键移动焦点 | 通过 | [G08](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G08.02 | 实体A键确认 | 通过 | [W12](odin3-game-mode.zh-CN.md#原生-wayland-和显示) |
| G08.03 | 实体返回 | 通过 | [G10](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G08.04 | 右肩键切页 | 通过 | [G10](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G08.05 | 左肩键响应 | 通过 | [第十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第十三轮实体屏补测) |
| G08.06 | 左摇杆全轴 | 通过 | [第十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第十三轮实体屏补测) |
| G08.07 | 右摇杆全轴 | 通过 | [第十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第十三轮实体屏补测) |
| G08.08 | 左扳机阈值 | 通过 | [第十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第十三轮实体屏补测) |
| G08.09 | 右扳机阈值 | 通过 | [第十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第十三轮实体屏补测) |
| G08.10 | 背键响应 | 通过 | [Wave 24 块 B](odin3-game-mode.zh-CN.md#wave-24-块-b--手柄性能大考实机回填) · `aurora.wave24` 实机主列表常驻露出 `P1 (R4)..P4 (L5)`，修改 `P1` 为 `a` 立刻原子落盘 `~/.config/steaminrust/paddle_config.json`，测完还原 |
| G08.11 | 长按连发 | 通过 | [第十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第十三轮实体屏补测) |
| G08.12 | 互换AB提示翻转 | 通过 | [G08](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G08.13 | 互换AB实际操作 | 通过 | [第十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第十三轮实体屏补测) |
| G08.14 | 触摸后恢复按键焦点 | 通过 | [G08](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G08.15 | 输入测试页阈值展示 | 通过 | [G08](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G09.01 | 全局Xbox开关还原 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| G09.02 | 逐游戏输入开关持久化 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| G09.03 | 本机布局映射预览 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| G09.04 | 游戏内切换输入 | 通过 | [第二十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十四轮实体屏稳态补测) · `df03993` `VVVVVV` ↔ QAM 及 `TUNIC` ↔ Vulkan 覆盖层往返切焦输入持续响应 · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| G09.05 | 死区调节生效 | 通过 | [第十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第十四轮实体屏补测) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| G09.06 | 自定义映射生效 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 互换 A/B 与高摇杆灵敏度即时生效于页脚与 Xbox360 实时遥测 · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| G09.07 | 震动到达目标设备 | 通过 | [Wave 24 块 B](odin3-game-mode.zh-CN.md#wave-24-块-b--手柄性能大考实机回填) · `aurora.wave24` 实机输入测试页一等按钮 `Y · 测试震动` 可见；无 `EV_FF` 诚实提示「未检测到振动端点」；启用 `EV_FF+FF_RUMBLE` 虚拟手柄首按与间隔 `1.01s (>600ms)` 二按均被 `/dev/uinput` 底层实捕双脉冲 `UPLOAD/PLAY` |
| G09.08 | 陀螺仪输出 | 通过 | [Wave 14–15](odin3-game-mode.zh-CN.md#wave-1415-实机回填) · QA-v3，`w14-04-ctrl-ds5-hot.jpg`：InputPlumber 切至 ds5 后 2 秒内刷新，实屏三轴角速度 `X -0.31 / Y -0.55 / Z -0.12`。 |
| G09.09 | 关闭后恢复原始输入 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 还原 A/B 与普通灵敏度后页脚与实时遥测即刻恢复基线 · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| G10.01 | 主菜单键稳定唤起 | 失败 | [焦点](odin3-game-mode.zh-CN.md#2026-12-17-焦点回归和独立菜单) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：菜单 guard 已只读挂接；待实体菜单键复测，不用 SSH 和弦替代。 |
| G10.02 | 快捷菜单键唤起 | 通过 | [G10](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G10.03 | Guide+A组合 | 通过 | [第十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第十三轮实体屏补测) |
| G10.04 | Guide+X唤起键盘 | 失败 | [G10](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：菜单 guard 已只读挂接；待实体 Guide+X 确认，SSH 绕开 Source→Profile。 |
| G10.05 | 连按去重 | 通过 | [第十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第十三轮实体屏补测) |
| G11.01 | 命名框调起键盘 | 通过 | [G11](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [W126 实机复核](#2026-12-26-w126--g11-luanti-游戏输入)，Luanti 世界命名框中按 Guide+X，拼音预编辑 `da` 后按 B 取消，原框保持空白。 |
| G11.02 | 游戏内聊天框输入 | 通过 | [G11](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [W126 实机复核](#2026-12-26-w126--g11-luanti-游戏输入)，Luanti 单机聊天框实际收到“打”，退格清空后按 Esc 退出，未发送。 |
| G11.03 | 浮动键盘定位 | 通过 | [G11](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：设备隔离回环组 G11.03–G11.06 共 4/4；限回环，不推及任意真实游戏。 |
| G11.04 | 游戏接收中文候选 | 通过 | [G11](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：设备隔离回环组 G11.03–G11.06 共 4/4；限回环，不推及任意真实游戏。 |
| G11.05 | 完成事件回传 | 通过 | [G11](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：设备隔离回环组 G11.03–G11.06 共 4/4；限回环，不推及任意真实游戏。 |
| G11.06 | 取消保留原文 | 通过 | [G11](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：设备隔离回环组 G11.03–G11.06 共 4/4；限回环，不推及任意真实游戏。 |

## 游戏内服务与云存档

| 功能编号 | 可独立核验的结果 | 状态 | 依据或条件 |
| --- | --- | --- | --- |
| G12.01 | 原生Vulkan叠加 | 通过 | [第三十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十一轮实体屏-wave-30-31-验收) · `7fc87de` `W31-A` 锁存消除误报后，《TUNIC》120 FPS 实屏成功唤出原生 Vulkan 叠加层（`libVkLayer_aurora_overlay.so`）与顶部工具栏 |
| G12.02 | Proton叠加 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` `TUNIC` Proton 实机挂载 `libVkLayer_aurora_overlay.so`（`1920x1002`）原生渲染叠加层 |
| G12.03 | 不支持叠加时提示 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` 非 Vulkan `VVVVVV` 运行中明确提示「游戏内覆盖层未连接」并提供独立窗口回退 |
| G12.04 | 游戏内消息 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` 游戏内聊天只读核验双好友草稿严格隔离零误发 |
| G12.05 | 游戏内成就面板 | 通过 | [第三十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十一轮实体屏-wave-30-31-验收) · `7fc87de` 在《TUNIC》120 FPS 实屏原生 Vulkan 叠加层内完整展开成就面板（`0/36` 及全球解锁率） |
| G12.06 | 游戏内笔记 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` 游戏内叠加层「笔记」正常输入/回删/关闭，真实存档零改动 |
| G12.07 | 游戏内指南 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` 游戏内叠加层「指南」正常渲染搜索、排序与社区指南卡片 |
| G12.08 | 游戏内好友 | 通过 | [第三十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十一轮实体屏-wave-30-31-验收) · `7fc87de` 在《TUNIC》120 FPS 实屏原生 Vulkan 叠加层内只读展开好友面板（`群聊 · 25`、`游戏中 · 85–86`） |
| G12.09 | 游戏概览 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` 游戏内叠加层「游戏概览」正常展示游玩时长、成就与快捷入口 |
| G12.10 | 置顶 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` 游戏内叠加层 `📌` 置顶开关视觉状态切换与取消正常 |
| G12.11 | 透明度调节 | 通过 | [第二十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十二轮实体屏稳态补测) · `df03993` 游戏内叠加层置顶透明度滑块下调与恢复正常 |
| G13.01 | 已有成就详情百分比 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| G13.02 | 新解锁同步 | 通过 | [G13](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：设备隔离回环组 G13.02–G13.06 共 4/4；不等于线上 Steam 服务已复测。 |
| G13.03 | 统计更新 | 通过 | [G13](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：设备隔离回环组 G13.02–G13.06 共 4/4；不等于线上 Steam 服务已复测。 |
| G13.04 | 排行榜更新 | 通过 | [G13](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：设备隔离回环组 G13.02–G13.06 共 4/4；不等于线上 Steam 服务已复测。 |
| G13.05 | DLC状态 | 通过 | [第二十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十四轮实体屏稳态补测) · `df03993` `管理 Toukiden 2` 只读准确列出 `DLC (13)` 名称、体积与开/关状态；[Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6) 另有本组 4/4 隔离回环，不代表逐项新增线上证据 |
| G13.06 | 游戏库存更新 | 通过 | [G13](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：设备隔离回环组 G13.02–G13.06 共 4/4；不等于线上 Steam 服务已复测。 |
| G13.07 | 好友游戏状态回传 | 通过 | [第二十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十四轮实体屏稳态补测) · `df03993` 叠加层与好友页实时展示 `游戏中 (39)` 标题与 Rich Presence 细状态 |
| G14.01 | 大厅列表 | 受阻 | [G14](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺联机样本 |
| G14.02 | 加入大厅 | 受阻 | [G14](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺联机样本 |
| G14.03 | 邀请到达 | 受阻 | [G14](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺测试对端 |
| G14.04 | 联机断线重连 | 受阻 | [G14](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺测试对端 |
| G14.05 | 好友直连持续游玩 | 受阻 | [G14](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺测试对端 |
| G14.06 | 陌生人中继 | 受阻 | [G14](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺测试对端 |
| G14.07 | 专用服务器 | 受阻 | [G14](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺授权样本 |
| G14.08 | 跨客户端联机 | 受阻 | [G14](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺测试对端 |
| G15.01 | 全局云开关还原 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| G15.02 | 逐游戏同步开关还原 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| G15.03 | 支持云时列出文件 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| G15.04 | 不支持云时隐藏操作 | 通过 | [收尾](odin3-game-mode.zh-CN.md#2026-12-17-实体屏补充与剩余条件) |
| G15.05 | 关闭后无误报 | 通过 | [第二十轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十轮实体屏补测) |
| G15.06 | 关闭后不上传 | 通过 | [第二十轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十轮实体屏补测) |
| G15.07 | 启动前下载 | 通过 | [Wave 30 QA-v9](odin3-game-mode.zh-CN.md#wave-30-实机回填qa-v9) · 移走本地 `levelstats.vvv` 启动 `VVVVVV (70300)` 精准拦截弹出 `Steam 云冲突`（默认焦 `× 取消`）→ 创建回滚备份 → 从 Steam Cloud 逐字节拉回 `levelstats.vvv`（SHA-1 一致）并进游，VDF 0 新变动 |
| G15.08 | 退出后上传 | 通过 | [Wave 28/29A QA-v8](odin3-game-mode.zh-CN.md#wave-2829a-实机回填qa-v8) · `VVVVVV (70300)` 启动退出弹出 `VVVVVV 的存档已上传至 Steam 云`，私有云缓存 `70300.json` 4 份文件 SHA-1 确认、`cloud-pending.json` 清空为 `[]`，0 改官方 `remotecache.vdf` |
| G15.09 | 单一同步方 | 通过 | [第二十轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十轮实体屏补测) |
| G16.01 | 识别双端改动 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 隔离 Mock-Cloud E2E 准确识别 `2 conflicting files` |
| G16.02 | 显示两端时间 | 通过 | [Wave 14–15](odin3-game-mode.zh-CN.md#wave-1415-实机回填) · `w15-09-baba-cloud-ts.jpg`：云冲突弹窗完整显示中文时间戳「2026年12月22日, 02:26」，无截断。 |
| G16.03 | 冲突取消 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 冲突弹窗默认聚焦 `Cancel` · [Wave 10–11](odin3-game-mode.zh-CN.md#wave-1011-实机回填)：Baba Is You 冲突对话框默认聚焦取消；不据此认定已确认覆盖或上传。 |
| G16.04 | 覆盖前备份 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 原子写入 `BackupReceipt`（`manifest.json` + SHA-1）并保留仅本地文件 |
| G16.05 | 备份恢复 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 一键回滚精准还原冲突前本地 SHA-1 |
| G16.06 | 断网后重试 | 通过 | [Wave 35B QA-v11](odin3-game-mode.zh-CN.md#wave-35b-实机回填qa-v11) · `aurora.wave35b`（`e7437ffd`）实机触发 `VVVVVV` 真实 `cloud_conflict` 双栏对账弹窗（本地 vs 云存档 + 回滚备份提示 + 4 按钮，`B` 取消未污染云端、`remotecache.vdf` 0 变动），并实测 `chmod 000 levelstats.vvv` 报错恢复 `chmod 600` 后自动重试同步 |
| G16.07 | 离线游玩后对账 | 通过 | [Wave 35B QA-v11](odin3-game-mode.zh-CN.md#wave-35b-实机回填qa-v11) · `aurora.wave35b`（`e7437ffd`）实机 `chmod 000 levelstats.vvv` 精准拦截 `Permission denied (os error 13)` 弹 `launch_dialog` + Toast，恢复 `chmod 600` 后自动重试同步恢复；双栏对账弹窗完整展示本地 vs 云存档与回滚备份提示 |
| G17.01 | SDL标题页F12截图回执 | 通过 | [第二十七轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十七轮实体屏-wave-25-与-steamgamemode-验收) · `72bfdab` 非 Vulkan Wayland 截图成功写入缩略图并弹出 `截图已保存 / 大屏幕` Toast（已清理测试图） |
| G17.02 | Vulkan截图写入 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` `TUNIC` `F12` 成功写入非黑 `1920x1002` Vulkan 截图与缩略图 |
| G17.03 | 截图预览 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) |
| G17.04 | 定位文件 | 通过 | [第十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第十二轮实体屏补测) |
| G17.05 | 删除测试媒体 | 通过 | [G17](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) |
| G17.06 | 未经确认禁止上传 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) |
| G17.07 | 游戏录制 | 通过 | [Wave 12–13](odin3-game-mode.zh-CN.md#wave-1213-实机回填) · w13b-02 显示后台录制、回放缓冲区已启用及红点；现场 QA 另记 262,144 B TS 切片与停录清理。仅签后台录制，不含回放、剪辑。 |
| G17.08 | 回放 | 通过 | [Wave 26 QA-v7](odin3-game-mode.zh-CN.md#wave-26-实机回填qa-v7) · `aurora.wave26` 实机 `Media -> 游戏录像片段` 正常加载，点击 `播放视频` 触发 `ffplay` 1080p 全屏回放正常，`B` 键干净退出、零僵尸进程 |
| G17.09 | 剪辑 | 通过 | [Wave 26 QA-v7](odin3-game-mode.zh-CN.md#wave-26-实机回填qa-v7) · `aurora.wave26` 实机 `裁剪片段` 8s→3s 导出 `aurora_clip_70300_20261222_173000_trim_0_3.mp4`（`ffprobe`: `h264/aac`, `3.018594s`），原片 SHA-256 100% 不变 |
| G18.01 | 局域网发现 | 受阻 | [G18](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺串流对端 |
| G18.02 | 配对 | 受阻 | [G18](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺串流对端 |
| G18.03 | 画面接收 | 受阻 | [G18](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺串流对端 |
| G18.04 | 声音接收 | 受阻 | [G18](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺串流对端 |
| G18.05 | 远程手柄输入 | 受阻 | [G18](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺串流对端 |
| G18.06 | 断开恢复本地控制 | 受阻 | [G18](odin3-game-mode.zh-CN.md#启动叠加界面手柄和云存档) · 缺串流对端 |

## 系统、性能与休眠

| 功能编号 | 可独立核验的结果 | 状态 | 依据或条件 |
| --- | --- | --- | --- |
| S01.01 | 音量调节还原 | 通过 | [S01](odin3-game-mode.zh-CN.md#系统与性能) |
| S01.02 | 静音切换 | 通过 | [S01](odin3-game-mode.zh-CN.md#系统与性能) |
| S01.03 | 音频输出枚举 | 通过 | [S01](odin3-game-mode.zh-CN.md#系统与性能) |
| S01.04 | 背光调节还原 | 通过 | [S01](odin3-game-mode.zh-CN.md#系统与性能) |
| S01.05 | 热插拔后输出恢复 | 受阻 | [S01](odin3-game-mode.zh-CN.md#系统与性能) · 缺外接音频设备 |
| S02.01 | Wi-Fi状态 | 通过 | [S02](odin3-game-mode.zh-CN.md#系统与性能) |
| S02.02 | 电量读数 | 通过 | [S02](odin3-game-mode.zh-CN.md#系统与性能) |
| S02.03 | 充电状态 | 通过 | [S02](odin3-game-mode.zh-CN.md#系统与性能) |
| S02.04 | 温度读数 | 通过 | [S02](odin3-game-mode.zh-CN.md#系统与性能) |
| S02.05 | 时钟同步 | 通过 | [S02](odin3-game-mode.zh-CN.md#系统与性能) |
| S02.06 | 外设图标 | 通过 | [S02](odin3-game-mode.zh-CN.md#系统与性能) |
| S02.07 | 蓝牙状态实屏一致 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 切换开关与 `bluetoothctl Powered: yes/no` 一致并已还原 |
| S02.08 | 飞行模式实屏一致 | 通过 | [第十八轮](odin3-game-mode.zh-CN.md#2026-12-17-第十八轮实体屏补测) |
| S02.09 | 断线重连提示 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 unshare -Urn 无网隔离清晰呈现「连接错误」与重试入口 |
| S03.01 | 内屏模式枚举 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S03.02 | 内屏旋转读数 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S03.03 | 内屏缩放读数 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S03.04 | 内屏色彩能力 | 通过 | [S03](odin3-game-mode.zh-CN.md#系统与性能) |
| S03.05 | 内屏HDR实际输出 | 通过 | [W135hr2 内屏自动 HDR 实机输出](odin3-game-mode.zh-CN.md#w135hr2-内屏自动-hdr-实机输出) · 受管 Sway 实机，自动映射与背光 3123 → 1041 → 3123 → 1041，原表恢复。原生 PQ 与 650 cd/m² 仍待独立物理核验 |
| S03.06 | 自动HDR还原 | 通过 | [第二十轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十轮实体屏补测) |
| S03.07 | 可变刷新生效 | 受阻 | [第二十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十四轮实体屏稳态补测) · `DSI-1` 硬件 `Vrr: incapable`，Aurora 未暴露伪 VRR 开关且零 DPU 报错 |
| S03.08 | 外屏分辨率 | 受阻 | [S03](odin3-game-mode.zh-CN.md#系统与性能) · 未连接 |
| S03.09 | 外屏刷新率 | 受阻 | [S03](odin3-game-mode.zh-CN.md#系统与性能) · 未连接 |
| S03.10 | 外屏缩放与旋转 | 受阻 | [S03](odin3-game-mode.zh-CN.md#系统与性能) · 未连接 |
| S03.11 | 外屏HDR | 受阻 | [S03](odin3-game-mode.zh-CN.md#系统与性能) · 未连接 |
| S03.12 | 拔出恢复内屏 | 受阻 | [S03](odin3-game-mode.zh-CN.md#系统与性能) · 未连接 |
| S04.01 | 全局性能档保存 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S04.02 | 恢复性能默认值 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S04.03 | 性能变量传入游戏 | 通过 | [第二十八轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十八轮实体屏历史失败复测) · `72bfdab` 实测 `/proc/<pid>/environ` 精准注入 `AURORA_PERF_OVERLAY=detailed`、`MANGOHUD=1`、`MANGOHUD_CONFIG`、`LD_PRELOAD` |
| S04.04 | 启用FPS浮层 | 通过 | [第三十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十一轮实体屏-wave-30-31-验收) · `7fc87de` 实屏《TUNIC》120 FPS（8.4 ms）标题屏完整渲染 MangoHud GPU/CPU/VRAM/RAM/电量与帧时曲线 |
| S04.05 | 实际限帧 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| S04.06 | 刷新率提示消费 | 通过 | [第十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第十五轮实体屏补测) |
| S04.07 | 允许撕裂生效 | 通过 | [S04](odin3-game-mode.zh-CN.md#系统与性能) |
| S04.08 | 最近邻缩放输出 | 通过 | [第十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第十五轮实体屏补测) |
| S04.09 | 锐度调节 | 通过 | [第十七轮](odin3-game-mode.zh-CN.md#2026-12-17-第十七轮实体屏补测) |
| S04.10 | 逐游戏覆盖 | 通过 | [第二十八轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十八轮实体屏历史失败复测) · `72bfdab` 实屏切换 `TUNIC`/`VVVVVV` `使用单游戏配置` 并验证 `perf_profiles.json` 持久化与还原 |
| S04.11 | 换游戏清除覆盖 | 通过 | [Wave 24 块 B](odin3-game-mode.zh-CN.md#wave-24-块-b--手柄性能大考实机回填) · `aurora.wave24` 实机 `store_ready=true`，`VVVVVV (70300)` `reason="override" profile=Some(Performance) baseline=Some(Balanced)` → 退游 `reason="restore" profile=Some(Balanced) remaining_baseline=None` → `The Witness (210970)` `reason="idle"` → 清除恢复 `Global/Balanced` |
| S05.01 | 同亮度首页空闲采样 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S05.02 | 快捷菜单负载采样 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S05.03 | 全屏游戏后台采样 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S05.04 | GPU引擎时间采样 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S05.05 | USB输入功率采样 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S05.06 | 线程级负载 | 通过 | [第十轮](odin3-game-mode.zh-CN.md#2026-12-17-第十轮实体屏补测) · 首页空闲 31 线程 2s 采样主线程 1.50%、tokio 0.50%、其余 29 线程 0.00% |
| S05.07 | 整机功耗 | 通过 | [Wave 14–15](odin3-game-mode.zh-CN.md#wave-1415-实机回填) · QA-v3，设备电池计／USB-PD 的实时整机读数：Wave 12、13、15 分别为 7.3 W、2.8 W、9.0 W。仅按设备读数项验收，不是同负载外接仪表对照。 · [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14)：QAM Performance `4 级 · 完整遥测` 实机回读 `5.1 W / 3.3 W`。 |
| S05.08 | 游戏渲染帧时间 | 通过 | [第二十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十四轮实体屏稳态补测) · `df03993` `TUNIC` 详细 HUD 实时输出 `16.7ms`/`8.3ms` 帧时间与曲线 |
| S05.09 | 插帧输出计数 | 通过 | [Wave 39A/39B QA-v15](odin3-game-mode.zh-CN.md#wave-39a39b-实机回填qa-v15) · `aurora.wave39a` 上真实 Proton/Vulkan 游戏 `TUNIC (553420)` 实机 1080p 视觉核验 MangoHud 叠层清晰显示 `DXVK: 119 FPS · 8.4 ms` + GPU/CPU/VRAM/RAM/BATT/帧时间曲线 |
| S06.01 | 短时反复开关后资源释放 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| S06.02 | 长时游玩无卡死 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` `VVVVVV` 连续稳态运行 60s（`Rl` 36–44% CPU）无卡死 · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| S06.03 | 持续内存增长检查 | 通过 | [第十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第十四轮实体屏补测) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| S06.04 | 重连无忙等 | 通过 | [第十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第十四轮实体屏补测) · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| S06.05 | 着色器编译期间响应 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` `TUNIC` Proton Vulkan 负载下 `F2` QAM 与 `Shift+Tab` 叠加层即时响应 · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| S06.06 | 长时游玩后返回首页 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` 稳态游玩后 `Alt+F4` 干净退出回首页，零孤儿进程 · [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填)：ds5 设备识别与还原；不替代本行原项验证。 |
| S07.01 | 首页定时唤醒 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S07.02 | 游戏标题定时唤醒 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S07.03 | 唤醒后网络恢复 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S07.04 | 原音频流活动 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S07.05 | 游戏不重复启动 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S07.06 | 恢复原游戏焦点 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S07.07 | 唤醒后键盘响应 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| S07.08 | 实体手柄回交 | 通过 | [S07](odin3-game-mode.zh-CN.md#系统与性能) · [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6)：实机休眠恢复后的实体手柄回交通过。 |
| S07.09 | 扬声器听感 | 受阻 | [第二十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十五轮实体屏稳态补测) · PipeWire `VVVVVV` 音频流 `ERR=0` 零欠载已核验，人耳主观听感与休眠后听感无法经 SSH 远程验收 |
| S07.10 | 连续快速睡醒 | 通过 | [Wave 9](odin3-game-mode.zh-CN.md#wave-9-实机回填) · [Wave 6 实机里程碑](odin3-2026-12-21-progress.zh-CN.md#wave-8-milestone)：原生电源菜单两次睡眠、自动唤醒，success 3→4→5、fail=0。 |
| S07.11 | 下载中恢复 | 通过 | [Wave 43-A qa-dsh19](odin3-game-mode.zh-CN.md#wave-43-a-qa-dsh19-回填) · `aurora.wave43` 真下载 tModLoader 1281930（downloads.json c62b0f6c→e68e0102…，stage 已分配块不含 stage.json 121,962,496→133,308,416→139,599,872→142,745,600 B，UI 4%→17%→81%，66.5/82.1 MB）：原生确认「让此设备进入睡眠？」按 A 后 s2idle 10:04:23.202779→10:05:00.277562 = 37.074783 s，suspend_stats success 0→1 fail 0，WakeSystem 计时器 10:04:57，10:05:14 SSH 回连；醒后 dlsha e68e0102… 与同一 stage 目录不变、任务继续（非从零重下）。限定：同一虚拟手柄跨睡连续性未证（醒后新 VirtualPad 有效）、未测实体手柄；81% 取消未等完成。S07 场景仍开发中（S07.09 仍受阻） |
| S07.12 | 存档完整性 | 通过 | [Wave 59 实机回填（qa-dsh62）](odin3-game-mode.zh-CN.md#wave-59-实机回填qa-dsh62-s0712) · 2026-12-24 qa-dsh62 在 aurora.wave59 上，限“已装 2 游戏（1446780 / 301280）存档树只读 hash/清单在 wave42g→wave59→wave42g 窗口逐字节一致、0 写”：unshare user+mount private + ro bind，三次 92/92 冻结清单行匹配（missing0/mismatch0），三挂载 write_bytes delta=0，tree digest 一致；未睡眠/未启动游戏，不涵盖 s2idle 睡醒语义，损坏检测仅合成离线非产品 PASS。 |
| S08.01 | 睡眠确认取消 | 通过 | [S08](odin3-game-mode.zh-CN.md#系统与性能) |
| S08.02 | 重启确认取消 | 通过 | [S08](odin3-game-mode.zh-CN.md#系统与性能) |
| S08.03 | 关机确认取消 | 通过 | [S08](odin3-game-mode.zh-CN.md#系统与性能) |
| S08.04 | 退出客户端取消 | 通过 | [S08](odin3-game-mode.zh-CN.md#系统与性能) |
| S08.05 | 退出账户取消 | 通过 | [S08](odin3-game-mode.zh-CN.md#系统与性能) |
| S08.06 | 退出大屏取消 | 通过 | [S08](odin3-game-mode.zh-CN.md#系统与性能) |
| S08.07 | 锁定不可用说明 | 通过 | [S08](odin3-game-mode.zh-CN.md#系统与性能) |
| S08.08 | 下载开始后旧确认失效 | 通过 | [Wave 42H qa-dsh17](odin3-game-mode.zh-CN.md#wave-42h-qa-dsh17-回填) · `aurora.wave42h` PASS：先选中库行 `home`（未选时 `安装` 是 Muted 禁用，是 qa-dsh14 无反应的第二个原因），pad A 在启用 `安装` 上启动真实 tModLoader 1281930 下载（toast 已请求下载，`downloads.json` 写入 1281930 条目）；旧 ConfirmSignOut（退出当前账号，`退出登录` focused）1.087s 后出现。轮询 +5.26s（09:03:52.9）焦点自动 `退出登录`→`取消`，modal 仍 `left_menu`、同一对话框仍开；同秒 depot::cdn 活动、`stage.json` mtime 09:03:52.205、ss aurora ESTAB 4→18→21，前后截图经 vis-b 确认。失效后只按 B 关闭，全程从未对 退出登录 或任何电源项按 A/Enter；不推及真实退出/电源操作 |
| S09.01 | 界面缩放还原 | 通过 | [S09](odin3-game-mode.zh-CN.md#系统与性能) |
| S09.02 | 滚动速度 | 通过 | [S09](odin3-game-mode.zh-CN.md#系统与性能) |
| S09.03 | 平滑滚动开关 | 通过 | [S09](odin3-game-mode.zh-CN.md#系统与性能) |
| S09.04 | 减弱菜单动效 | 通过 | [S09](odin3-game-mode.zh-CN.md#系统与性能) |
| S09.05 | 控制器提示切换 | 通过 | [S09](odin3-game-mode.zh-CN.md#系统与性能) |
| S09.06 | 主题切换还原 | 通过 | [S09](odin3-game-mode.zh-CN.md#系统与性能) |
| S09.07 | 主题变体本地化 | 通过 | [S09](odin3-game-mode.zh-CN.md#系统与性能) |
| S09.08 | 导航音效开关 | 通过 | [S09](odin3-game-mode.zh-CN.md#系统与性能) |
| S09.09 | 导航音频播放 | 通过 | [S09](odin3-game-mode.zh-CN.md#系统与性能) |
| S09.10 | 导航提示音实听 | 通过 | [第十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第十五轮实体屏补测) |

## 商店、社交与社区

| 功能编号 | 可独立核验的结果 | 状态 | 依据或条件 |
| --- | --- | --- | --- |
| N01.01 | 商店首页栏目 | 通过 | [N01](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N01.02 | 搜索标注所有权 | 通过 | [N01](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N01.03 | 商品介绍 | 通过 | [N01](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N01.04 | 商品标签 | 通过 | [N01](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N01.05 | 商品地区价格 | 通过 | [N01](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N01.06 | 发现队列首项 | 通过 | [N01](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N01.07 | 队列逐项推进 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 探索队列 `1/12 -> 2/12` 正常推进 |
| N01.08 | 愿望单重新进入加载 | 通过 | [N01](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N01.09 | 愿望单详情完整 | 通过 | [第二十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十九轮实体屏-wave-26-28-验收) · `2ca7b01` 实测 6,548 项真实愿望单分批拉取完成 6,159 项封面/价格/评价与 499 款促销（零 429 阻塞，389 项下架条目提供重试） |
| N01.10 | 平台筛选及清除 | 通过 | [N01](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N01.11 | 预告片播放 | 通过 | [N01](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N01.12 | 视频暂停续播 | 通过 | [N01](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N01.13 | 快进 | 通过 | [N01](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N01.14 | 退出释放视频流 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| N01.15 | 商品兼容性说明 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 商店详情与 Steam Deck 兼容性正常渲染，零 `expected u32` 错误 |
| N02.01 | 购物车只读入口 | 通过 | [N02](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N02.02 | 购物车返回取消 | 通过 | [N02](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N02.03 | 激活框按钮关闭 | 通过 | [N02](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N02.04 | 激活框返回键关闭 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 大屏 CD-Key 激活弹窗打开及按 `Esc` 关闭正常 |
| N02.05 | 钱包外部跳转并返回 | 通过 | [N02](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N02.06 | 购买历史 | 通过 | [N02](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N02.07 | 购买确认前取消 | 通过 | [Wave 61 实机回填 qa-dsh67](odin3-game-mode.zh-CN.md#wave-61-实机回填qa-dsh67-n02070910) · wave61 StoreApp《Red Dead Redemption 2》1174180（未入库，₹1,249）按购买 → 仅出现“在商店窗口购买”预确认，默认焦点取消；A 取消回 StoreApp 原购买按钮，重开 B 取消同回原按钮；未确认购买/不扣款/无外链。安全取消前预览范围 |
| N02.08 | 送礼取消 | 通过 | [Wave 39B QA-v16](odin3-game-mode.zh-CN.md#wave-39b-实机回填qa-v16) · `aurora.wave39b` 实机 `StoreApp -> 作为礼物购买...` 弹出安全预确认，默认焦点 `取消`，`B` 与默认焦点 `A` 均干净取消回 `StoreApp`，0 跳转/0 扣款/0 购物车残留 |
| N02.09 | 退款确认前取消 | 通过 | [Wave 61 实机回填 qa-dsh67](odin3-game-mode.zh-CN.md#wave-61-实机回填qa-dsh67-n02070910) · wave61 设置→账号→隐私与安全→“申请退款”→ Aurora 预确认“将在外部浏览器中打开 Steam 客服页面…Aurora 不会提交客服请求”（HelpWithPurchase），默认焦点取消；A 取消回“隐私与安全”Support 页，未打开浏览器/未提交退款。 |
| N02.10 | 地区限制提示 | 通过 | [Wave 61 实机回填 qa-dsh67](odin3-game-mode.zh-CN.md#wave-61-实机回填qa-dsh67-n02070910) · **限确认框内地区提示可见**：wave61 购买预确认实屏显示“商店地区：CN · 钱包币种：INR”及“受地区限制约束：商品可用性、跨区送礼资格与激活码兑换均以你的 Steam 商店地区为准。”和黄色“将在浏览器中打开…Aurora 不会自动下单或扣款。”；未切区、未验证真实跨区拒购，不声称跨区拒购。 |
| N03.01 | 好友在线状态 | 通过 | [N03](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N03.02 | 游戏中标记 | 通过 | [N03](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N03.03 | 好友代码 | 通过 | [N03](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N03.04 | 待处理邀请列表 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| N03.05 | 屏蔽列表 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| N03.06 | 添加好友入口 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| N03.07 | 最近玩家空状态 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| N03.08 | 隐身切换还原 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| N03.09 | 好友分组 | 通过 | [第十七轮](odin3-game-mode.zh-CN.md#2026-12-17-第十七轮实体屏补测) |
| N03.10 | 好友资料 | 通过 | [第十轮](odin3-game-mode.zh-CN.md#2026-12-17-第十轮实体屏补测) · 好友资料页正常展示等级/在玩卡片/游戏徽章评测数并可 B 返回 |
| N03.11 | 对端核对隐身 | 受阻 | [N03](odin3-game-mode.zh-CN.md#商店社交和社区) · 缺第二账号 |
| N03.12 | 实际邀请和撤销 | 受阻 | [N03](odin3-game-mode.zh-CN.md#商店社交和社区) · 缺测试联系人 |
| N03.13 | 屏蔽生效 | 受阻 | [N03](odin3-game-mode.zh-CN.md#商店社交和社区) · 缺测试联系人 |
| N04.01 | 单聊空历史 | 通过 | [N04](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N04.02 | 中文输入不误发 | 通过 | [N04](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N04.03 | 演示草稿重进保留 | 通过 | [收尾](odin3-game-mode.zh-CN.md#2026-12-17-实体屏补充与剩余条件) |
| N04.04 | 群聊列表 | 通过 | [N04](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N04.05 | 文字频道 | 通过 | [N04](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N04.06 | 群聊历史 | 通过 | [N04](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N04.07 | 成员栏 | 通过 | [N04](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N04.08 | 表情渲染 | 通过 | [第三十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十一轮实体屏-wave-30-31-验收) · `7fc87de` 经 `skrifa + resvg::tiny_skia` `COLR` v0/v1 矢量光栅化器加载奥丁 3 `Noto-COLRv1.ttf`，清晰渲染 Unicode 15.0/15.1 全彩 Emoji（零豆腐块） · 2026-12-24 qa-agy002（aurora.wave87b `a73dfde9…`）OSK Emoji 页实屏复验彩色 Emoji 渲染（`c16c-osk-emoji-color.png`） |
| N04.09 | 游戏邀请 | 受阻 | [N04](odin3-game-mode.zh-CN.md#商店社交和社区) · 缺测试对端 |
| N04.10 | 消息送达 | 受阻 | [N04](odin3-game-mode.zh-CN.md#商店社交和社区) · 缺测试对端 |
| N04.11 | 语音通话 | 受阻 | [N04](odin3-game-mode.zh-CN.md#商店社交和社区) · 仅有预告 |
| N05.01 | 未读历史 | 通过 | [N05](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N05.02 | 全部已读入口 | 通过 | [N05](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N05.03 | 勿扰开关还原 | 通过 | [N05](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N05.04 | 隐藏预览开关 | 通过 | [N05](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N05.05 | 游戏内通知出现 | 通过 | [第二十七轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十七轮实体屏-wave-25-与-steamgamemode-验收) · `72bfdab` `Guide+RB` 实屏弹出可见 `截图已保存 / 大屏幕` 通知 Toast |
| N05.06 | 去重 | 通过 | [第二十轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十轮实体屏补测) |
| N05.07 | 静音生效 | 通过 | [第二十轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十轮实体屏补测) |
| N05.08 | 隐私内容遮蔽 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) · 设置与 QAM 通知页核验「隐藏聊天预览」开关切换并还原 |
| N05.09 | 通知关闭后归还输入 | 通过 | [第十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第十一轮实体屏补测) · 关闭 QAM 通知页后立即方向键移焦主页无卡死 |
| N06.01 | 个人资料浏览 | 通过 | [N06](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N06.02 | 徽章 | 通过 | [N06](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N06.03 | 评测浏览 | 通过 | [N06](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N06.04 | 新闻浏览 | 通过 | [N06](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N06.05 | 社区指南排序 | 通过 | [N06](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N06.06 | 切换工坊返回原焦点 | 通过 | [N06](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N07.01 | 库存加载 | 通过 | [N07](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N07.02 | 可出售筛选 | 通过 | [N07](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N07.03 | 交易报价交接取消 | 通过 | [N07](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N07.04 | 市场价格曲线 | 通过 | [N07](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N07.05 | 买卖报价 | 通过 | [N07](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N07.06 | 我的挂单加载 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 只读社区市场「在售」加载正常，零 404 |
| N07.07 | 费用未知时禁售 | 通过 | [N07](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N07.08 | 费用确认预览 | 通过 | [N07](odin3-game-mode.zh-CN.md#商店社交和社区) · 2026-12-25 qa-agy023（aurora.wave95 SHA `398075a1…` PID `2110714`，`n0708/report_agy018.json`、`n0708/shots/n0708-00..04.png`，独立审计 `ssot-agy023-verified.md`）实机闭环通过：真实 Steam 会话与钱包规则验通（`http_status=200 login_redirect=false validation_code="wallet.validated"`、`parsed_fee_events=2`、`rejected_fee_events=0`、`has_wallet_assignment_unavailable=false`，终结历史 `wallet.assignment_unavailable`）；两件真实可售物品（`Outlast 2 补充包` `2100=1819+100+181`、`Little Nightmares 补充包` `1300=1091+100+109`，INR `currency=24`）实算 `aurora::market::n0708` 费率；`n0708-02-item-selected.png` 解锁原生「上架出售」按钮，`n0708-03-fee-preview.png` 真手柄 `BTN_SOUTH` 实开 SteamOS D01「上架出售」费用预览模态框（四行费用结构、风险提示、默认安全聚焦「取消」、`listing_submitted=false`、`real_sell_or_buy_clicked=false`），`n0708-04-after-b-cancel.png` 连续 `B` 洁净回首页且红线全绿（DPU `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / boot 10 零改动，回 `aurora.wave42g` PID `2111201`）；附注：脚本 JSON 因 `Embedded` 库存页 `focused_label=null` 误报 `preview_opened=false`，且由空白定价入口打开时模态框内四行占位符暂为 `—`（实算报价由详情栏及 `aurora::market::n0708` 实帧落盘） |
| N07.09 | 求购管理 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 只读社区市场「求购订单」加载正常，零 404 |
| N07.10 | 交易历史 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 只读社区市场「市场历史记录」真实成交加载正常，零 404 |
| N08.01 | 客服入口 | 通过 | [N08](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N08.02 | 安全入口 | 通过 | [N08](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N08.03 | 排障入口 | 通过 | [N08](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N08.04 | 家长控制网页边界 | 通过 | [N08](odin3-game-mode.zh-CN.md#商店社交和社区) |
| N08.05 | 跨会话儿童限制 | 受阻 | [N08](odin3-game-mode.zh-CN.md#商店社交和社区) · 无儿童账号 |

## Decky Loader 与界面宿主

| 功能编号 | 可独立核验的结果 | 状态 | 依据或条件 |
| --- | --- | --- | --- |
| D01.01 | 识别Loader版本 | 通过 | [D01](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D01.02 | 已装插件数量 | 通过 | [D01](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D01.03 | 区分已加载与隐藏 | 通过 | [D01](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D01.04 | 按实际目录列出插件 | 通过 | [D01](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D02.01 | 列表读取后释放连接 | 通过 | [D02](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D02.02 | 关闭菜单无重连风暴 | 通过 | [D02](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D02.03 | 未启动提示 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| D02.04 | 被占用提示 | 通过 | [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收) · `605857d` 隔离 `unshare -Urn` 404 服务准确报端口被非 Decky 占用（非 `Auth`） |
| D02.05 | 认证失败提示 | 通过 | [第二十轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十轮实体屏补测) |
| D02.06 | 请求超时提示 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| D02.07 | 连接中断恢复 | 通过 | [第二十轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十轮实体屏补测) |
| D02.08 | 官方前端共存 | 通过 | [第十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第十五轮实体屏补测) |
| D03.01 | 首页无游戏目标 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) · [Wave 16–17](odin3-game-mode.zh-CN.md#wave-1617-实机回填)：两张 Vela 实屏均显示「未打开游戏」；手柄导航没有产生运行中的游戏目标。 |
| D03.02 | 详情游戏ID正确 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| D03.03 | 关闭插件释放WebKit进程 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| D03.04 | 单次许可后轮询可用 | 通过 | [第二十八轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十八轮实体屏历史失败复测) · `72bfdab` `Armada Control`/`Armada Store` 单次允许只读 getter 后持续轮询零重复弹窗 · [Wave 10–11](odin3-game-mode.zh-CN.md#wave-1011-实机回填)：列表防截断/弹窗滚动有正向记录；Armada Control 的会话信任后零参 get_initial_config 仍报错，不能据此重签该权限路径。 · [Wave 16–17](odin3-game-mode.zh-CN.md#wave-1617-实机回填)：Vela 系统入口仍弹出 `npu_update_status [false]`；此图仅佐证触发权限请求，未验授权后轮询。 |
| D03.05 | 永久许可 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| D03.06 | 撤销许可 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| D03.07 | 运行中目标切换 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` `QAM -> Decky -> Vela` 只读核验 `551730` → `70300` 目标实时切换 |
| D03.08 | 非Steam目标传递 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` 隔离 `--separate` 非 Steam 快捷方式准确传递 `R23 Dummy Shortcut`（零写 VDF） |
| D03.09 | 旧响应不串游戏 | 通过 | [第二十三轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十三轮实体屏稳态补测) · `df03993` 切换游戏后旧 `551730` 响应不串入 `70300` |
| D04.01 | 管理页版本显示 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| D04.02 | 查看已保存权限 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| D04.03 | 隐藏状态来回切换 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| D04.04 | 排序取消不写入 | 通过 | [收尾](odin3-game-mode.zh-CN.md#2026-12-17-实体屏补充与剩余条件) |
| D04.05 | 禁用取消不写入 | 通过 | [收尾](odin3-game-mode.zh-CN.md#2026-12-17-实体屏补充与剩余条件) |
| D04.06 | 重载取消不写入 | 通过 | [收尾](odin3-game-mode.zh-CN.md#2026-12-17-实体屏补充与剩余条件) |
| D04.07 | 排序持久化 | 通过 | [第十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第十四轮实体屏补测) |
| D04.08 | 真实启停 | 通过 | [Wave 34A QA-v10](odin3-game-mode.zh-CN.md#wave-34a-实机回填qa-v10) · `aurora.wave34a` 实机 `QAM → Decky → 管理插件 → Tech Collections (v0.1.3) → 禁用插件 → 确认`，回执 `Decky Loader 已确认更改。`，`PluginLoader` 0.0s 停止，`/var/home/armada/homebrew/settings/loader.json` 落盘 `"disabled_plugins": ["Tech Collections"]` 且重启 `aurora.wave34a` 回读保持禁用，测完通过 WS RPC 100% 恢复启用 |
| D04.09 | 真实重载 | 通过 | [Wave 28/29A QA-v8](odin3-game-mode.zh-CN.md#wave-2829a-实机回填qa-v8) · `QAM → Decky → 管理插件 → Tech Collections → 重新加载插件` 弹出确认框（默认焦 `< 取消`），确认后返回回执 `Decky Loader 已确认更改。` |
| D04.10 | 升级 | 通过 | [Wave 41B DSH QA](odin3-game-mode.zh-CN.md#wave-41b-实机回填dsh-qa) · `agy-test-dummy` 1.0.0 → 2.0.0 经 Loader WS 两阶段确认升级，`get_plugins`、包版本与 heartbeat v2 一致；[Wave 42B DSH QA](odin3-game-mode.zh-CN.md#wave-42b-实机回填dsh-qa) 复核通过（0 新 PASS） |
| D04.11 | 失败回滚 | 通过 | [Wave 54 + QA-dsh40 + QA-AGY009](odin3-game-mode.zh-CN.md#wave-41b-实机回填dsh-qa) · Odin 3 ARM64 隔离工装 `qa-dsh40` 4/4 PASS（5.11s，`98593615…` 验阶段链与磁盘备份原子补偿，缺真实管理页路由）+ `qa-agy009`（`aurora.wave89a` `926c9db3…`、`targeted_probe2.log` + `probe2/shots/d0411-01..05.png`）真机补齐真实 QAM 管理路由：`管理插件 → Armada Emulation (0.1.2) → 禁用插件 → 确认更改` 默认焦 `< 取消`（`0x4e0084de71110956`）、Down 可达 `禁用插件`（`0xa81ccbdc71056307`）、B 安全取消退回详情，`plugin_loader` 保持 `active`（MainPID `1892`）、`loader.json` SHA `5bceaa98…` 零变动并 100% 还原 `wave42g`（注：坏 v3 回滚由 ARM64 隔离工装覆盖，现网 Loader 零破坏；`batch1_pics_d0411.log` 为 PARTIAL 不作依据） |
| D04.12 | 加载失败隔离 | 通过 | [Wave 41B DSH QA](odin3-game-mode.zh-CN.md#wave-41b-实机回填dsh-qa) · `agy-test-crash` 异常仅影响自身，`plugin_loader` 保持 active、MainPID 1892 不变，9 个真实插件仍在线；[Wave 42B DSH QA](odin3-game-mode.zh-CN.md#wave-42b-实机回填dsh-qa) 复核通过（0 新 PASS） |
| D05.01 | 隔离加载九份原版入口 | 通过 | [D05](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D05.02 | 虚拟按键后出帧 | 通过 | [D05](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D05.03 | 九个前端卸载 | 通过 | [D05](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D06.01 | 虚拟屏发现未硬编码插件 | 通过 | [D06](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D06.02 | 确认键改变控件 | 通过 | [D06](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D06.03 | 退出归还资源 | 通过 | [D06](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| D06.04 | 样例补帧共存 | 通过 | [D06](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |

## 插件功能与跨插件配合

| 功能编号 | 可独立核验的结果 | 状态 | 依据或条件 |
| --- | --- | --- | --- |
| P01a.01 | Decky Clash ARM64 · 拒绝敏感读取 | 通过 | [Wave 14–15](odin3-game-mode.zh-CN.md#wave-1415-实机回填) · QA-v3，`w15b-03-clash-panel.jpg`：Decky Clash ARM64 本次面板样本未暴露凭据或订阅内容。 |
| P01a.02 | Decky Clash ARM64 · 核心状态对照 | 通过 | [P01a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy005（aurora.wave88 `41e89e29…` PID `1742456`）PASS：原装 QAM→Decky→Decky Clash ARM64 实屏显示「启用 Mihomo=开 / Mihomo 正在运行」、内存 `41.8 MB`、出站模式「规则」（`shots/a01-clash-top.png`、`a02-clash-step4.png`），与宿主机实测进程（`root PID 2291 PPID 2084 .../Decky Clash ARM64/bin/mihomo -f .../running_config.yaml`）及版本（`Mihomo Meta v1.19.31 linux arm64 with go1.26.8`）独立对照一致；零明文凭据泄露、真实配置零破坏、测后还原 `aurora.wave42g` 且红线全绿 |
| P01a.03 | Decky Clash ARM64 · 配置读取 | 通过 | [P01a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy003（aurora.wave88 `41e89e29…`）PASS：原装 QAM→Decky→Decky Clash ARM64 0 弹窗只读打开并滚屏（`shots/30-clash-panel-readonly.png`、`31-clash-panel-scrolled.png`，`states/clash-panel/scrolled.state.json`），实机读通全部真实配置项（`启用 Mihomo=开`、`运行模式=规则`、订阅下拉项已加载且脱敏不记名、`管理面板=yacd`、`自动启动=开`、`允许远程访问=关`、`覆写配置 DNS 设置=开`、`增强模式=Redir Host`、`Steam 下载使用本地 CDN=开`）；零明文凭据泄露、真实 Clash 目录零改动（`real_clash_unchanged=true`）、测后还原 `aurora.wave42g` 且红线全绿（`redline.all_ok=true`） |
| P01a.04 | Decky Clash ARM64 · 连接状态 | 通过 | [P01a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy005（aurora.wave88 `41e89e29…`）PASS：原装 QAM→Decky→Decky Clash ARM64「状态」区实时刷新由 `加载中` 转为实屏动态读数（`shots/a01-clash-top.png` → `a02-clash-step4.png`：`上传 11.3 KB/s (67.7 MB)`、`下载 1006 KB/s (3.6 GB)`、`内存 41.8 MB`、`出站模式 规则`），零凭据泄露、零改动、测后 100% 还原与红线全绿 |
| P01a.05 | Decky Clash ARM64 · 切换配置 | 通过 | [P01a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy027 Run 1（aurora.wave96 PID `2138507`，`run_id: agy009-20261225-085950`，`keys_sent=399`，`zero_urllib_fake_pass=true`，独立核验 `ssot-agy027-verified.md`）真实原装 UI 闭环通过：继 `qa-agy005` 实机验证出站模式 `规则 → 全局 → 规则` 切换后，本次原装 UI + 真 OSK 导入本地隔离订阅 `agy-test-sub-1` 与 `agy-test-sub-2`（`server_hits=2`），在 Clash 根面板打开真实订阅下拉先后选中 `agy-test-sub-1` 与 `agy-test-sub-2` 并独立回读落盘配置精确切换（`switched_sub1=true`、`switched_sub2=true`、`running_config_exists=true`、`mihomo_alive=true`），截图 `03/04-clash-switch-sub*.png` `qam_sub_row` 严密脱敏零真订阅泄露；测后经插件 `remove_subscription` RPC 洁净清理（`remaining_agy_order=[]`），真实配置/订阅/Geo SHA 精确不变，`redline.all_ok=true`（活 Sway PID `61791`、DPU `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / boot 10 零改动，回 `aurora.wave42g`） |
| P01a.06 | Decky Clash ARM64 · 操作仪表板 | 通过 | [P01a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy018（aurora.wave92 PID `1998084`，`report_yacd.json` / `yacd-webview.log`，独立审计 `ssot-agy018-verified.md`）真实原装 UI 闭环通过：点击 `Decky Clash ARM64` 面板 `管理面板 / yacd` 按钮后内嵌拉起 loopback `bwrap` 沙箱（5 进程、`sway_titles=[]`、零外部浏览器与不支持 Toast），`03-p01a06-yacd-overview.png` 正常渲染原生手柄顶栏、`127.0.0.1:9090/ui/yacd/` 与实时流量/曲线；`03c-p01a06-yacd-interactive.png` 手柄 `DPAD_DOWN` + `BTN_SOUTH` 交互零崩溃屏且数据推进（彻底消除 `qa-agy017` `Conns` 崩溃屏与配置变更）；`04-p01a06-after-b-qam.png` 单按 `B` 彻底销毁 `bwrap` 并无缝回到 QAM 且焦点保活；零凭据泄露，真实订阅/配置 SHA 精确不变，红线全绿（DPU `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / boot 10 零改动，回 `wave42g` PID `1998740`） |
| P01a.07 | Decky Clash ARM64 · 外部访问开关 | 受阻 | [P01a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 缺隔离网络 · 2026-12-24 qa-agy003（aurora.wave88）原装面板只读确认 `允许远程访问=关` 未切换，loopback mock 403 仅脚本自测，维持受阻（不虚升） |
| P01a.08 | Decky Clash ARM64 · 日志脱敏 | 通过 | [第十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第十四轮实体屏补测) |
| P01b.01 | Decky Clash ARM64 · 订阅导入 | 通过 | [P01b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy020-clash Run 1（aurora.wave92 PID `2065032`，`run_id: agy009-20261225-072610`，`keys_sent=467`，`zero_urllib_fake_pass=true`，独立审计 `ssot-agy020-verified.md`）原装 UI + 真 OSK 双样本导入通过：手柄导航 `QAM → Decky → Decky Clash ARM64 → 导入`（`01..03-clash-*.png`），先后通过真 OSK 键入并导入隔离本地服务 `agy-test-sub-1` 与 `agy-test-sub-2`（`server_hits=2`、`sub1_ok=true`、`sub2_ok=true`）；独立回读 `config.json` 与 `subscriptions/` 确证 `total_subs_count=8`（原 6 + 2 测试）、`agy_order=["agy-test-sub-1","agy-test-sub-2"]` 及 YAML SHA 匹配；测后经真插件 `remove_subscription` RPC 洁净清理（`rpc_ok=true`、`legacy_fallback=false`、`clean=true`），真实 Clash 配置/订阅/Geo SHA 精确不变，`redline.all_ok=true`（活 Sway PID `61791`、DPU `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / boot 10 零改动，回 `aurora.wave42g` PID `2066943`） |
| P01b.02 | Decky Clash ARM64 · 编辑订阅 | 通过 | [P01b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 QA-AGY045（`aurora.wave99` `411e1ad6…`，独立核验 `ssot-agy045-verified.md`）原装 UI 闭环通过：隔离测试订阅 `agy-test-sub-1`（`row 7`）经受保护上下文菜单打开编辑弹窗（`10-clash-edit-modal.png`），原生 OSK 改名保存（`11-clash-after-edit.png`），验证 `normal_mode_verified=true`、`error=null`、磁盘 `agy_order=['agy-test-sub-2', 'agy-test-sub-1_0', 'agy-test-sub-1-ed']`、`real_subs_unchanged=true`（`clash_real_subs_sha_exact=true`、0 真实用户订阅触碰）；测后洁净还原 `aurora.wave42g`（PID `2275335` `Tab/Home`），`agy_subs_leftovers=[]`、`agy_file_leftovers=[]`，红线全绿（活 Sway `61791`、`DSI-1=120000 mHz`、DPU/LUT/enc35 `0/0/0`、VDF 704 / userdata 4085 / boot 10 / saves 421 零改动） |
| P01b.03 | Decky Clash ARM64 · 复制订阅 | 通过 | [P01b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy043（aurora.wave99 `411e1ad6…` + RE-5 `host.js` `b9a3a963…`，`qa_agy009` `7942ed20…`，独立核验 `ssot-agy043-verified.md`）原装 UI 闭环通过：受保护真实交互焦点链 `P01b03_open_ctx`（`focused_label="agy-test-sub-1 · #2"`、`row_index=7`、`tab="管理"`）→ `guarded_detached_portal` `P01b03_copy`（`focused_label="复制"`、`tab="Decky"`），0 真实用户订阅触碰；磁盘回读验通 `P01b03_duplicate.ok=true`、`agy_order=["agy-test-sub-1", "agy-test-sub-2", "agy-test-sub-1_0"]`，脱敏截图 `09-clash-after-duplicate.png` 人工目检核验；测后洁净还原 `aurora.wave42g`（PID `2261322` `Tab/Home`），`synthetic_purged=true`、`agy_subs_leftovers=[]`、`clash_settings/real_subs/geo` SHA 精确不变、红线全绿（活 Sway PID `61791`、`DSI-1=120000 mHz`、DPU/LUT/enc35 `0/0/0/0`、VDF 704 / userdata 4085 / boot 10 / saves 421 零改动） |
| P01b.04 | Decky Clash ARM64 · 排序订阅 | 通过 | [P01b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 QA-AGY045（`aurora.wave99` `411e1ad6…`，独立核验 `ssot-agy045-verified.md`）原装 UI 闭环通过：进入真实 `快速编辑` 排序模式（`12-clash-reorder-mode.png`，实显 `A 保存 B 取消` 与排序控件），将隔离订阅 `agy-test-sub-2` 下移越过 `agy-test-sub-1_0` 并洁净退出（`13-clash-after-reorder.png`），验证 `quick_edit_enabled=true`、`quick_edit_disabled=true`、`normal_mode_verified=true`、`persisted_exact_swap=true`、磁盘 `agy_order` 持久化为 `['agy-test-sub-1_0', 'agy-test-sub-2', 'agy-test-sub-1-ed']`、`real_subs_unchanged=true`（`clash_real_subs_sha_exact=true`、0 真实用户订阅触碰）；测后洁净还原 `aurora.wave42g`（PID `2275335` `Tab/Home`），`agy_subs_leftovers=[]`、`agy_file_leftovers=[]`，红线全绿（活 Sway `61791`、`DSI-1=120000 mHz`、DPU/LUT/enc35 `0/0/0`、VDF 704 / userdata 4085 / boot 10 / saves 421 零改动） |
| P01b.05 | Decky Clash ARM64 · 更新订阅 | 通过 | [P01b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy038（aurora.wave99 `411e1ad6…` + RE-5 `host.js` `b9a3a963…` + `bridge.py` `3aa2d0f9…`，独立核验 `ssot-agy038-verified.md`）原装 UI 闭环通过：RE-5 `serde_json preserve_order` + `focus.js` 行级 SpatialNav 与 `qaLabel` 首次实机落地，`manage_guard_checks` 四步聚焦/点击全部精确锁定 `focused_label="agy-test-sub-1 · 更新"`（`row_index=7`、`tab="管理"`），0 真实用户订阅触碰；`P01b05_update` 验通 `update_btn_focused=true`、`v2_updated=true` 及 HTTP 500 降级保留 v2（`http500_preserved_v2=true`，脱敏截图 `06-clash-update-v2.png`、`07-clash-update-500-fallback.png` 人工目检核验）；测后洁净还原 `aurora.wave42g`（PID `2233045` `Tab/Home`），`AGY-TEST-GROUP=0`、红线全绿（活 Sway PID `61791`、`DSI-1=120000 mHz`、DPU/LUT/enc35 `0/0/0/0`、VDF 704 / userdata 4085 / boot 10 / saves 421 零改动） |
| P01b.06 | Decky Clash ARM64 · 删除订阅 | 通过 | [P01b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 QA-AGY050（`aurora.wave100` `75d2f27b…` PID `2283784`、`keys=767`，独立核验 `ssot-agy050-verified.md`）原装 UI 闭环通过：单轮连贯验通全部 7 项管理/订阅用例（`phases.subs.verdict=PASS`），经受保护上下文菜单逐项点击 `删除` 并于原生横向 ConfirmModal 确认删除全部 3 个隔离测试订阅（`deleted_via_ui=["agy-test-sub-1-ed", "agy-test-sub-2", "agy-test-sub-1_0"]`，脱敏截图 `14-clash-after-delete-agy.png` 人工目检核验），验证 `remaining_agy_order=[]`、`remaining_agy_files=[]`、`real_subs_unchanged=true`（`clash_settings/real_subs/geo` SHA 精确不变、0 真实用户订阅触碰）；测后洁净还原 `aurora.wave42g`（PID `2287046` `Tab/Home`），`agy_subs_leftovers=[]`、`agy_file_leftovers=[]`，红线全绿（活 Sway `61791`、`DSI-1=120000 mHz`、DPU/LUT/enc35 `0/0/0`、VDF 704 / userdata 4085 / boot 10 / saves 421 零改动） |
| P01b.07 | Decky Clash ARM64 · 地理数据更新 | 通过 | [P01b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy031（aurora.wave96 `e2c4670b` PID `2162103` + `host.js` `d63aaffe` + `bridge.py` `3aa2d0f9`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy031\clash\`，独立核验 `ssot-agy031-verified.md`）原装 `更新 → 杂项 → Geo 文件 → 重新安装` 实拍通过（`31-clash-geo-reinstall-focused.png` / `32-clash-geo-after-update.png`）：真实插件下载并替换磁盘全部 5 份 Geo 数据库（`GeoIP.metadb`/`ASN.mmdb`/`GeoIP.dat`/`GeoSite.dat`/`BundleMRS.7z`，合并摘要 `3aa1f926bcc2… → 0b2a554dc55b…` 均非空），测后精确还原 S0（`clash_geo_sha_exact=true` 回 `3aa1f926bcc2…`），红线全绿（活 Sway PID `61791`、`DSI-1=120.0Hz`、DPU/LUT/enc35 `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / boot 10 零改动，回 `aurora.wave42g` PID `2164555` `Tab/Home`） |
| P01b.08 | Decky Clash ARM64 · 升级取消 | 通过 | [第三十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十二轮实体屏-wave-32-与非破坏补测) · `8bbda04` 触发 `Geo 文件 -> 重新安装` 时默认 `< 拒绝` 拦截并安全取消，`mihomo` 与配置零改动 |
| P01b.09 | Decky Clash ARM64 · WebDAV备份 | 通过 | [P01b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy020-clash Run 2（aurora.wave92 PID `2067563`，`run_id: agy009-20261225-072854`，`keys_sent=471`，`zero_urllib_fake_pass=true`，独立审计 `ssot-agy020-verified.md`）原装 `备份` 页全 4 步实拍通过（`webdav/shots/20..23-clash-*.png`，`07:29` 全部完成）：真 OSK 键入非法 URL `ftp://invalid.agy-test/backup.zip` 实屏拒收（`WebDAV 测试失败 · WebDAV URL must start with http:// or https://`，`zero_requests=true`、`stayed_on_backup_tab=true`）；填入本地隔离 WebDAV（`http://127.0.0.1:37535/agy-test-dav/agy-test-backup.zip`，合成用户名 `ghj`，密码掩码 `• • •` 零泄露）实收 `PROPFIND → 207`（`✓ WebDAV 测试成功`）与备份上传 `PUT → 201`（`144,764 B` 合法 ZIP、`✓ 备份完成`、`zero_credential_leaks=true`）；注：`webdav/report.json` 中 `redline.all_ok=false` 唯一因 `hostjs_same=false` 系 `07:30:22–07:31:48` 并发 Wave 94 原子部署更新 `.aurora-qa-fast/.../libexec/decky/host.js` 所致（晚于 `P01b.09` 完成时刻），其余 16/16 项设备/生产/Clash/清单/内核/还原红线全部通过（活 Sway PID `61791`、DPU `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / boot 10 零改动，回 `aurora.wave42g` PID `2069928`） |
| P01b.10 | Decky Clash ARM64 · WebDAV恢复 | 通过 | [P01b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy027 Run 2（aurora.wave96 PID `2140382`，`run_id: agy009-20261225-090221`，`keys_sent=342`，`zero_urllib_fake_pass=true`，独立核验 `ssot-agy027-verified.md`）原装 `备份` 页全链路实拍通过（`clash-webdav/shots/20..25-clash-*.png`）：经本地隔离 WebDAV（`http://127.0.0.1:40775/agy-test-dav/agy-test-backup.zip`，`PROPFIND → 207`、`PUT → 201` `144,765 B` 合法 ZIP）依次实测损坏包拒收（`24-clash-webdav-corrupt-rejected.png`：`恢复失败 · Downloaded file is not a zip archive`，`GET 200` `26 B`）、ZipSlip 越权路径拒收（`24-clash-webdav-zipslip-rejected.png`：`恢复失败 · Unsafe path in backup: ../agy-test-escape.txt`，`GET 200` `160 B`）以及真实确认弹窗后完整恢复（`25-clash-webdav-restore-ok.png`：`恢复完成 · http://127.0.0.1:40775/agy-test-dav/agy-test-backup.zip`，`GET 200` `144,765 B`）；全程停驻 `备份` 页零漂移、零凭据泄露，真实 Clash 配置/订阅/Geo SHA 精确不变，`redline.all_ok=true`（活 Sway PID `61791`、DPU `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / boot 10 零改动，回 `aurora.wave42g`） |
| P02a.01 | Armada Control · 全局电源配置 | 通过 | [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14) · `default_profile balanced->eco->balanced` 实机切换并独立回读还原 |
| P02a.02 | Armada Control · 逐游戏电源配置 | 通过 | [Wave 41B DSH QA](odin3-game-mode.zh-CN.md#wave-41b-实机回填dsh-qa) · TUNIC 553420 保留原启动选项直启成功，逐游戏 Performance override 实机生效，退游恢复 Balanced 并还原配置基线 |
| P02a.03 | Armada Control · 性能调整 | 通过 | [Wave 39A/39B QA-v15](odin3-game-mode.zh-CN.md#wave-39a39b-实机回填qa-v15) · QAM 性能面板帧率限制 `off -> 30 -> off` 独立回读 `perf_profiles.json` 闭环 |
| P02a.04 | Armada Control · 风扇曲线 | 通过 | [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14) · 风扇状态与曲线配置实机读通 |
| P02a.05 | Armada Control · 充电与散热 | 通过 | [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14) · 散热与 `50°C` 实机温度读数读通 |
| P02a.06 | Armada Control · 灯效 | 通过 | [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14) · RGB 灯效控制状态实机读通 |
| P02a.07 | Armada Control · 退出游戏还原 | 通过 | [第二十七轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十七轮实体屏-wave-25-与-steamgamemode-验收) · `72bfdab` `VVVVVV` 运行期 `/run/armada/perf-state.json` 精准绑定子进程 PID 并在退游后干净清除 `override` |
| P02b.01 | Armada Control · 控制器类型切换 | 通过 | [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14) · `deck-uhid` 控制器模式实机读通 |
| P02b.02 | Armada Control · 陀螺仪方向 | 通过 | [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14) · `gyro.enabled true->false->true` 实机切换并独立回读还原 |
| P02b.03 | Armada Control · 手势 | 通过 | [Wave 40A QA-v18](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v18) · `控制器模拟=Steam Deck` 与 `/etc/armada/controller.conf` 一致 + 校准读回 |
| P02b.04 | Armada Control · 校准取消 | 通过 | [Wave 40A QA-v18](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v18) · 陀螺仪 UI 关闭 -> 独立回读 `/etc/armada/gyro.conf: ARMADA_GYRO=0` -> UI 开启恢复 `ARMADA_GYRO=1` 100% 还原 |
| P02b.05 | Armada Control · 屏幕刷新率 | 通过 | [P02b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy037（aurora.wave99 `411e1ad6…` + `host.js` `b9a3a963…` + `bridge.py` `3aa2d0f9…`，独立核验 `ssot-agy037-verified.md`）原装 UI 实机闭环通过：实屏打开 `Armada Control` `PanelCalibrationModal`（`p02b05-04-calibration-modal.png`：实测 `刷新率 120.07 Hz` + `自动校准` + `- +0 +` + `保存/取消/恢复默认设置`，0 不可用提示），经 QAM 性能页实切 `刷新率目标 < 60 Hz >`（`p02b05-05-60hz-active.png`）再恢复 `< 120 Hz >`（`p06b06-120hz-restored.png`）；硬件/落盘独立核验 `DSI-1` 真实切换 `120000 → 60000 → 120000 mHz`、`panel_refresh.json` `hz120 → hz60 → hz120` 并逐字节还原 S0 SHA（`2d7fc4b1…`）；测后还原 `aurora.wave42g` `Tab/Home`，全 4 阶段 `redline.all_ok=true`（活 Sway PID `61791`、DPU/LUT/enc35 `0/0/0/0`、VDF 704 / userdata 4085 / boot 10 / saves 421 零改动） |
| P02b.06 | Armada Control · 附屏检测 | 受阻 | [P02b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 无附屏 |
| P02c.01 | Armada Control · 持续读取控制面板 | 通过 | [第二十八轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十八轮实体屏历史失败复测) · `72bfdab` 只读渲染控制面板实时界面，安全拒绝 setter 且零重复弹窗 · [Wave 21/22](odin3-game-mode.zh-CN.md#wave-2122-块-a--插件大考实机回填)：`aurora.wave22` `get_compat_applied []` 会话信任后 `get_initial_config []` 不再二次弹窗，`Error: Aurora 服务不可用` 消除 |
| P02c.02 | Armada Control · SSH状态控制 | 通过 | [Wave 40A QA-v18](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v18) · 常规服务开关实机读回 `SSH=开 / MTP=关 / 滑动手势=开`，0 碰 sshd/Wi-Fi |
| P02c.03 | Armada Control · MTP | 通过 | [Wave 40A QA-v18](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v18) · 风扇配置 `激进/适中/舒缓` + 充电最低风扇 `0%` + 性能配置二级页完整读回 |
| P02c.04 | Armada Control · 桌面入口 | 通过 | [Wave 40A QA-v18](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v18) · `启用休眠日志` UI 改写 -> 独立回读 `/etc/armada/sleep-debug-hook` 创建与 drop-in 写入 -> UI 关闭清空 `systemd-suspend.service.d/` 100% 还原 |
| P02c.05 | Armada Control · 插件休眠 | 通过 | [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14) · 设备/面板校准/关于/休眠设置实机读通，0 触碰 sshd/Wi-Fi |
| P02c.06 | Armada Control · 日志查看 | 通过 | [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14) · 休眠与插件日志实机全读通，0 触碰 sshd/Wi-Fi |
| P02c.07 | Armada Control · 兼容映射 | 通过 | [Wave 21/22](odin3-game-mode.zh-CN.md#wave-2122-块-a--插件大考实机回填) · `aurora.wave22` 实机放行 `get_compat_applied []`（「本次会话信任此插件」）后免二次弹窗读回 `get_initial_config []`，`< Armada Control` 主设置面板完整展示兼容映射（`默认 Proton: Proton 11.0 CachyOS (ARM64)`、`应用于新游戏`、`游戏分辨率: 默认`），`Error: Aurora 服务不可用` 彻底消失 |
| P02c.08 | Armada Control · 游戏缓存取消清理 | 通过 | [Wave 40A QA-v18](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v18) · `启用休眠日志` 开关写入 `/etc/armada/sleep-debug-hook` 及 drop-in 后关闭清空 `systemd-suspend.service.d/` 100% 还原 |
| P03a.01 | Armada Emulation · 模拟器目录 | 通过 | [第三十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十二轮实体屏-wave-32-与非破坏补测) · `8bbda04` 单次只读许可完整渲染 `ARMSX2`/`Azahar`/`BigPEmu` 等模拟器目录 |
| P03a.02 | Armada Emulation · 安装状态 | 通过 | [第三十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十二轮实体屏-wave-32-与非破坏补测) · `8bbda04` 工具页准确呈现已安装状态（`Steam ROM Manager ✓`）且零改动 |
| P03a.03 | Armada Emulation · 安装 | 通过 | [P03a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy005（aurora.wave88 `41e89e29…`）PASS：原装 QAM→Decky→Armada Emulation→模拟器→`melonDS` 实机手柄触发真实下载与安装（`shots/b09-melonds-installing.png` → `b10-melonds-installed.png` 弹出「melonDS · 已安装」且右侧 ✓；`b11-melonds-installed-menu.png` 显示「已安装（drm-leasing 9月5日）」），实盘落盘 `melonDS.AppImage`（`34,626,056 B`）；测后经原装 UI 卸载并 100% 还原与红线全绿（`restore_and_bug.json`：`wave42g_ok=true`, `kernel_delta=0/0/0/0`, VDF 704/userdata 4085/saves 421/boot 10 零变动） |
| P03a.04 | Armada Emulation · 替换 | 通过 | [P03a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy028（aurora.wave96 `e2c4670b…` + `host.js` `d63aaffe…` + `bridge.py` `3aa2d0f9…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy028\p03a_p04a\agy-qa-p03p04-20261225-092426\`，独立核验 `ssot-agy028-verified.md`）隔离 `Azahar`（`Azahar-Enhanced.AppImage`）4096 B 占位桩（`20292f0e…`）经原装 UI `卸载 → 安装` 真实下载替换 `84,838,974 B` 正品二进制（`f2c13c95…`，`sha_changed=true`），实拍核验 `p03a04-03-replacing.png`（`Azahar 2%`）与 `p03a04-04-after-replace.png`（`Azahar ✓` + Toast `Azahar · 已添加到 Steam`），测后经原装 UI `卸载` 洁净移除（`emu_absent_after_cleanup=true`），`melonDS`（`eb89fb87…`）零触碰，红线全绿（`redline.all_ok=true`，回 `aurora.wave42g` PID `2149661` `Tab/Home`） |
| P03a.05 | Armada Emulation · 更新 | 通过 | [P03a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-26 QA-AGY074 `aurora.wave111` 在原生插件界面对 Steam ROM Manager 单独执行一次「更新到最新版」，2.5.44 → 2.6.3。AArch64 实包 SHA-256 与官方发行资产一致，Dolphin 未变。 |
| P03a.06 | Armada Emulation · 任务取消 | 通过 | [P03a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy005（aurora.wave88 `41e89e29…`）PASS：原装 QAM→Armada Emulation→`melonDS` 启动真实下载进行中（`shots/b06-melonds-downloading.png` 行尾显示 `...`）→ 打开任务菜单选择「取消」（`b07-melonds-cancel-menu.png`）→ 下载干净中止并回退未安装态（`b08-melonds-after-cancel.png`），无残留产物；终检 100% 还原与红线全绿 |
| P03a.07 | Armada Emulation · 卸载 | 通过 | [P03a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy005（aurora.wave88 `41e89e29…`）PASS：原装 QAM→Armada Emulation→`melonDS` 已安装菜单点击「卸载」（`shots/b11-melonds-installed-menu.png` → `b18-melonds-uninstalled.png` 清除 ✓ 回未装态），实盘 `melonDS.AppImage`（`34,626,056 B`）与配置/桌面入口干净移除（`apps_match=true, desktop_match=true, melonds_cfg_gone=true`），终检回归 `aurora.wave42g`（PID `1747102`）且红线全绿 |
| P03a.08 | Armada Emulation · 配置重置 | 通过 | [P03a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy007（aurora.wave88 `41e89e29…` PID `1780111`）PASS：原装 QAM→Decky→Armada Emulation 实机安装 `melonDS`（`shots/b01a..b01c`）→ 修改 `melonDS.toml`（`orig_toml_sha=28c42e54…` → `mod_toml_sha=45c5c285…`）→ 聚焦点击「重置配置」（`b02-melonds-reset-focused.png` → `b03-melonds-after-reset.png`），实盘回读 `after_reset_sha=28c42e54…`（`reset_restored_orig=true`）且生成 `.bak` 匹配改后值 `45c5c285…`（`bak_exists=true, bak_matches_modified=true`）；随后经原装 UI 卸载（`b04a`/`b04b`）并 100% 还原与红线全绿（终检 `aurora.wave42g` PID `1784971`，`kernel_after=0/0/0/0`，VDF 704/userdata 4085/saves 421/boot 10 零变动） |
| P03b.01 | Armada Emulation · 创建模拟器快捷方式 | 通过 | [P03b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy030（aurora.wave96 `e2c4670b` PID `2158498` + `host.js` `d63aaffe` + `bridge.py` `3aa2d0f9`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy030\agy-qa-030\`，独立核验 `ssot-agy030-verified.md`）原装 Armada Emulation UI 安装 `Azahar`（`84,838,974 B`，SHA `f2c13c95…`）并由真实插件 `host.js` `AddShortcut` 落盘 `decky-shortcuts/e280…json`（`appid: 3948366572`，SHA `2238cf13… → 9a48055b…`，0 Python `atomic_write()` 旁路）；实拍 `02-p03b01-nonsteam-azahar-card.png` 验证 `Library → 非 STEAM 23` 准确投影 `Azahar` 卡片，原 Steam `shortcuts.vdf` SHA（`9ebb8142…`）100% 不变，红线全绿（回 `aurora.wave42g` PID `2159843` `Tab/Home`） |
| P03b.02 | Armada Emulation · 启动模拟器 | 通过 | [P03b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy030（aurora.wave96 `e2c4670b` PID `2158498`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy030\agy-qa-030\`，独立核验 `ssot-agy030-verified.md`）在 `Library → 非 STEAM 23` 对 `Azahar` 卡片实按 `BTN_SOUTH` 拉起真实 `/var/home/armada/Applications/Azahar-Enhanced.AppImage`（PID `2159059`/`2159079`，Sway 窗口 `id=735`，`app_id=org.azahar_emu.Azahar`），实拍 `03-p03b02-azahar-launched.png` 验证全屏 1080p Vulkan UI；洁净退出后焦点无损回落 `非 STEAM 23`（`running_game=null`，`04-p03b02-after-exit.png`），红线全绿 |
| P03b.03 | Armada Emulation · 移除指定条目 | 通过 | [P03b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy030（aurora.wave96 `e2c4670b` PID `2158498`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy030\agy-qa-030\`，独立核验 `ssot-agy030-verified.md`）经原装 Armada Emulation UI `从 Steam 移除` + `卸载` 洁净移除 `Azahar-Enhanced.AppImage`（`azahar_absent_final=true`）；实拍 `07-p03b03-nonsteam-after-remove.png` 验证 `Library → 非 STEAM 22`（23 → 22）且 `Azahar` 消失、全部用户既有机非 Steam 条目完整保留，`decky-shortcuts/*.json` 精确回 S0 SHA（`2238cf13…`），原 Steam `shortcuts.vdf` 保持 S0 SHA（`9ebb8142…`），红线全绿 |
| P03b.04 | Armada Emulation · 重载入口 | 通过 | [P03b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 `QA-AGY067`（`aurora.wave105` SHA `4dd6e1e7…`、`online=true`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy067\agy-qa-067\{report.json (1879dff0…), plugin_loader_p2.log (aba48525…), npu-locked.png (306a5301…), p03b04-02-reloaded.png (b4bbaf29…), p03b04-03-panel-live.png (70a10bac…)}` 经 `#1` 目检确认）实机通过：于 `Decky → 管理插件 → Armada Emulation → 重新加载插件` 触发真实重载（`p03b04-02-reloaded.png`「Decky Loader 已确认更改。」），`PluginLoader[1976]` 日志实证 `Shutting down Armada Emulation (v0.1.2)` → `stopped in 0.1s` → `Loaded Armada Emulation (v0.1.2)`，`p03b04-03-panel-live.png` 确认活面板洁净重开（`decky_plugin="Armada Emulation"`、`focused_label="模拟器"`），同步 `npu-locked.png` 验证 `Odin3 NPU Power` 保持只读锁定；测后还原 `aurora.wave42g`（PID `2482548` `Tab/Home`），红线全绿（`exact_match=true`、DPU/LUT/enc35 `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / boot 10 / `app.ron` `26020efd…` 零变动） |
| P03b.05 | Armada Emulation · 桌面入口 | 未测 | [P03b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy003 仅隔离后端沙盒 `switch_desktop_shim` 校验（未触实机桌面切换）；qa-agy005 未测，维持未测 |
| P04a.01 | Armada Store · 商店持续读取 | 通过 | [第二十八轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十八轮实体屏历史失败复测) · `72bfdab` 单次允许只读 getter 后实屏加载 5 大分类目录，零权限循环；[Wave 26 QA-v7](odin3-game-mode.zh-CN.md#wave-26-实机回填qa-v7) 复验 `Armada Store 0.2.0` 授权后无报错完整渲染 5 大分类且未篡改用户快捷方式 |
| P04a.02 | Armada Store · Android搜索 | 通过 | [P04a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy012（aurora.wave90 `4616b69b…` PID `1872415` + `host.js` `dc6b4f2b…`，`report.json` + `shots/store-01..04b.png`）PASS：原装 QAM→Decky→Armada Store→`Android Apps` 搜索框唤起 `网页键盘` 键入 `firefox`（`store-02`）→ 单按 Enter 立刻关闭 OSK（`osk_closed_on_enter=true`）并进入 `搜索结果 / 搜索中...`（`store-03`）→ 真返回 9 条结果（`Firefox Fast & Private Browser`/`Firefox Nightly for Developers`/`Firefox Focus: No Fuss Browser`/`Firefox Beta for Testers`/`Opera Mini: Fast Web Browser`/`Yandex Search`/`Opera browser with VPN`/`Via Browser - Fast & Light`/`Google Go`，`store-04` 含分页 `上一页 第 1 页 下一页`）→ 复开 OSK 键入 `cancelprobe` 后按 B 干净取消且不触发提交（`osk_b_cancel_clean=true`，`store-04b` 搜索框回 `Q 搜索`）；测后 100% 还原 `aurora.wave42g`（PID `1876217`，Sway `61791`，`kernel_delta=0/0/0/0`，VDF 704/userdata 4085/boot 10/saves 421 零损，`redline.all_ok=true`） |
| P04a.03 | Armada Store · 手选导入 | 通过 | [P04a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy013（aurora.wave90 `4616b69b…` + `host.js` `dc6b4f2b…` PID `1886512`，`harvest2/report.json` + `harvest2/shots/p04a03-01..02.png`）PASS：以 `sandbox_apk_builder.py` 构造合法最小独立 AOSP AXML+DEX 包 `/var/home/armada/agy-test-w90.apk`（`1,026 B`，SHA-256 `22918dda…`，`dev.agy.test.w90`），原装 QAM→Decky→Armada Store→`Android Apps`→`+ 添加本地 .apk` 打开原生文件选择器（`p04a03-01-picker.png`）并精确步进选中 `agy-test-w90.apk`，`p04a03-02-after-pick.png` 目视确认入 `已安装应用` 呈现单条 `A agy test w90 ✓`，零未选文件导入、零 `Invalid shortcut launch options` 与零 `import_android` 失败（注：底部 `Steam 界面操作未完成` 指向后续快捷方式写盘链，仍由 `P04b.01` 单独跟踪）；测后删净测试 APK 并 100% 还原与红线全绿（`aurora.wave42g` PID `1888234`，Sway `61791`，`kernel_delta=0/0/0/0`，VDF 704/userdata 4085/boot 10/saves 421 零损，`redline.all_ok=true`） |
| P04a.04 | Armada Store · 应用安装 | 通过 | [P04a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy010（aurora.wave89a `926c9db3…` PID `1846794`，`report_agy010.json` + `work13/shots/p04a04-01..04*.png`）PASS：原装 QAM→Decky→Armada Store→`Turnip Drivers`→`Banners Turnip` 真 UI 下载安装（`...` → `✓` + `Banners Turnip · 已安装`），已安装菜单展示 `已安装 (27.0.0-20261224-r3)` 与红色 `卸载`，实盘落盘 `/var/home/armada/.local/share/armada/turnip/banners-turnip/libvulkan_freedreno.so`（`10,436,896 B`，SHA-256 `b86167a1…`），同步验证本地独立 APK `agy-test-p04a04-v1.apk` 入 `已安装应用`（`A agy test p04a04 v1 ✓`）；测后经原装 UI 卸载（`ui_cleanup_uninstalled=true`）并 100% 还原与红线全绿（`aurora.wave42g` PID `1852666`，Sway `61791`，`kernel_delta=0/0/0/0`，VDF 704/userdata 4085/boot 10/saves 421 零损，`dirs_changed={}`） |
| P04a.05 | Armada Store · 应用替换 | 通过 | [P04a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy028（aurora.wave96 `e2c4670b…` + `host.js` `d63aaffe…` + `bridge.py` `3aa2d0f9…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy028\p03a_p04a\agy-qa-p03p04-20261225-092426\`，独立核验 `ssot-agy028-verified.md`）原装文件选择器导入独立 APK `v1`（`b87018b6…`）→ `android-local:9be15ab6aa2328bc72386b7e`（`p04a05-01-v1-result.png` 呈单条 `A agy test p04a05 replace ✓`）；再导入异版本 `v2`（`0a018011…`，独立 AXML `versionCode` 与 SHA）就地替换同 ID 且 0 重复（`p04a05-02-v2-result.png`）；再选损坏 APK 触发真实拒收 Toast `Armada Store · Error: 插件调用失败`（`p04a05-03-bad-result.png`，`bad_apk_rejected=true`）并保留单份有效条目（`p04a05-03b-installed-apps.png` 实拍确证单条，无磁盘残留 `no_agy_test_apks_left=true`），红线全绿 |
| P04a.06 | Armada Store · 批量更新 | 通过 | [P04a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy028（aurora.wave96 `e2c4670b…` + `host.js` `d63aaffe…` + `bridge.py` `3aa2d0f9…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy028\p03a_p04a\agy-qa-p03p04-20261225-092426\`，独立核验 `ssot-agy028-verified.md`）原装进入 `Armada Store → Updates4`，实跑 `Check for Updates` 并触发 `Update All (4)`（`p04a06-05-batch-running.png` 实显 `Armada Emulation 正在查找版本`、`Prism Launcher/ProtonPlus/Vela 等待中`），随即通过 `×` `Cancel All` 洁净中止（`p04a06-06-after-cancel-all.png`，0 Vela/Flatpak/Emul 改动）；同步经原装 UI `Turnip Drivers → Banners Turnip → 卸载` 洁净移除残留 4096 B 占位桩（`p04a06-07-after-turnip-uninstall.png`，`banners_turnip_exists=false`，0 原生 FS 旁路删除），达成 `P04a` 8/8 全部通过，红线全绿 |
| P04a.07 | Armada Store · 任务取消 | 通过 | [P04a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy010（aurora.wave89a `926c9db3…` PID `1846794`，`report_agy010.json` + `work13/shots/p04a07-01..04.png`）PASS：原装 QAM→Decky→Armada Store→`Turnip Drivers`→`Banners Turnip` 启动真实下载进行中（`p04a07-02-downloading.png` 行尾显示 `...`）→ 重开任务菜单点击「取消」（`p04a07-03-cancel-menu.png`）→ 干净中止回退未安装态（`p04a07-04-after-cancel.png` 清除 `...` 且复开菜单 `still_uninstalled_in_ui=true` 聚焦 `安装`），实盘 `artifact_absent_after_cancel=true`、零 staging 残留；终检 100% 还原与红线全绿 |
| P04a.08 | Armada Store · 失败重试不重复安装 | 通过 | [P04a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy010（aurora.wave89a `926c9db3…` PID `1846794`，`report_agy010.json` + `work13/shots/p04a08-01..03*.png`）PASS：原装 QAM→Decky→Armada Store→`Android Apps`→`+ 添加本地 .apk` 选坏非 ZIP 包 `agy-test-p04a08-bad.apk` 触发后端拒收 `Choose a valid standalone APK`（`bad_apk_rejected=true`、`bad_apk_vdf_unchanged=true`、`p04a08-01-bad-result.png` 停原页零虚假成功）→ 重试合法离线 AOSP AXML+DEX `agy-test-p04a08-good.apk` 成功入 `已安装应用` 显单条 `A agy test p04a08 good ✓`（`p04a08-02-good1-result.png`）→ 二次重复导入同一 APK 经目视核验仍仅单条零重复（`p04a08-03-good2-result.png`，`PluginLoader[2188]` 确定性入队 `android-local:0daa368b7299c64bb4ec4446`），并交叉验证同会话 `banners-turnip` 取消后重试安装单份落盘且 `staging_leftovers=[]`（注：`wave89a` 尚未落盘 `shortcuts.vdf`，快捷方式写盘去重随 `P04b.01` 于 Wave 90 单独复核）；终检 100% 还原与红线全绿 |
| P04b.01 | Armada Store · 创建应用快捷方式 | 通过 | [P04b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-26 [W124 实机复核](#2026-12-26-w124--p04b01-创建应用快捷方式)，原装 Armada Store 为本地测试 APK 创建了唯一快捷方式 `3600668699`，非 Steam 库显示对应卡片，原有四条记录不变。 |
| P04b.02 | Armada Store · 启动指定应用 | 通过 | [P04b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · [W128 实机复核](#2026-12-26-w128--p04b-指定应用启动)，从非 Steam 库启动 TestA。默认环境仅 Android 内报告显示，使用隔离的新版显示组件后，TestA 在掌机前台获焦。 |
| P04b.03 | Armada Store · 应用退出 | 通过 | [P04b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · [W128 隔离复测](#2026-12-26-w128--p04b-前台复测)，按返回键离开 Android 前台，再关闭 TestA 窗口回到库页。该轮只验证用户层退出，包进程及容器仍在运行。[W130 补测](#2026-12-26-w130--p04b-切换应用) 在库页点击原生“停止”，确认两个应用分别退出，未重复计分。 |
| P04b.04 | Armada Store · 移除后保留用户条目 | 通过 | [P04b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-26 [W124 实机复核](#2026-12-26-w124--p04b04-移除后保留用户条目)，移除 TestA 快捷方式及商店记录后，原四条插件记录和一条用户自建记录保持不变。 |
| P04b.05 | Armada Store · 重载应用 | 通过 | [P04b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 `QA-AGY067`（`aurora.wave105` SHA `4dd6e1e7…`、`online=true`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy067\agy-qa-067\{report.json (1879dff0…), plugin_loader_p2.log (aba48525…), p04b05-01-reloaded.png (6277ba5f…), p04b05-02-panel-live.png (9fb7605c…)}` 经 `#1` 目检确认）实机通过：于 `Decky → 管理插件 → Armada Store → 重新加载插件` 触发真实重载（`p04b05-01-reloaded.png`「正在应用已确认的更改...」），`PluginLoader[1976]` 日志实证 `Shutting down Armada Store (v0.2.0)` → `stopped in 5.1s` → `Loaded Armada Store (v0.2.0)`，`p04b05-02-panel-live.png` 确认活面板洁净重开（`decky_plugin="Armada Store"`、`focused_label="Applications"`）；测后还原 `aurora.wave42g`（PID `2482548` `Tab/Home`），红线全绿（`exact_match=true`、DPU/LUT/enc35 `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / boot 10 / `app.ron` `26020efd…` 零变动） |
| P04b.06 | Armada Store · 切换应用 | 通过 | [P04b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · [W130 实机复核](#2026-12-26-w130--p04b-切换应用) 在同一 Aurora 会话中停止 TestA，确认运行环境退出，再从库页启动 TestB 并停止。 |
| P05a.01 | Wine Cellar · WineCellar原界面显示 | 通过 | [P05a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P05a.02 | Wine Cellar · 工具管理服务连接 | 通过 | [Wave 21/22](odin3-game-mode.zh-CN.md#wave-2122-块-a--插件大考实机回填) · `aurora.wave22` 实机 `NotLoaderOwned` 彻底消除，`aurora-decky-bridge: declared local bridge prepared/open/verify_backend declaration="wine-cellar-0.1.7-local-read" outcome="verified"`，`127.0.0.1:8887` WebSocket 实连成功 |
| P05a.03 | Wine Cellar · 读取设置 | 通过 | [Wave 21/22](odin3-game-mode.zh-CN.md#wave-2122-块-a--插件大考实机回填) · `aurora.wave22` 实机放行「允许本次打开期间」后经 `127.0.0.1:8887` WebSocket 实收 4 次 `UpdateState`，`< Wine Cellar` 管理页展示真实状态与 `Dashboard / ProtonGE / Luxtorp / Installed` 无红字报错 |
| P05a.04 | Wine Cellar · 保存设置 | 通过 | [Wave 30 QA-v9](odin3-game-mode.zh-CN.md#wave-30-实机回填qa-v9) · `aurora.wave30 + host.js.wave30` 实机经 `wine-cellar-0.1.7-local-read` 校验彻底突破 `Preparing...`，完整渲染 Dashboard 5 个已装兼容工具与 `Runner Actions`，持久化授权落盘重启回读无重复弹窗 |
| P05a.05 | Wine Cellar · 可用版本列表 | 通过 | [Wave 21/22](odin3-game-mode.zh-CN.md#wave-2122-块-a--插件大考实机回填) · `aurora.wave22` 实机 `127.0.0.1:8887` 实收 10 个 `available_compat_tools`（`Proton 10.0/11.0/ARM64/Experimental/GE-Proton/Armada Proton/CachyOS`），`< Wine Cellar` 管理页 `Dashboard / ProtonGE / Luxtorp / Installed` 真实展示工具列表且无红字报错 |
| P05a.06 | Wine Cellar · 后端恢复 | 通过 | [第二十四轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十四轮实体屏稳态补测) · `df03993` 拒绝只读连接后优雅提示重开再询并稳定落回 `Manage`，零永久授权 |
| P05b.01 | Wine Cellar · 指定Wine版本 | 通过 | [P05b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · [W127 实机复核](#2026-12-26-w127--p05b01-指定-wine-版本)，《暴走大鹅》保存 Wine 11.0 后，游戏进程实际加载匹配版本的 ARM64 `ntdll.so`。清除 Wine 选择后，原 Proton 宿主仍在。 |
| P05b.02 | Wine Cellar · 指定Proton版本 | 通过 | [P05b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-26 [W124 实机复核](#2026-12-26-w124--p05b02-指定-proton-版本)，《暴走大鹅》1299360 的实际游戏进程使用 `GE-Proton11-7-aarch64`，标题画面和进程映射一致。2026-12-25 `QA-AGY065` 的启动弹窗仍不计为证据。 |
| P05b.03 | Wine Cellar · 安装工具 | 通过 | [P05b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy016（aurora.wave92 PID `1963946`，`evidence_full.tgz`，独立审计 `ssot-agy016-verified.md`）真实原装 UI 闭环通过：点击 Luxtorpeda `v76.2.0` `Install`（`install_clicked=true`），突破历史 17% RateGate 断连（`p05b03-luxtorp-downloading.png` 进过 ~50% 且 `rategate_protocol_errors=0`），完成安装后移入 `Installed` 区并弹 Toast `Installation Completed: v76.2.0`（`p05b03-luxtorp-installed.png`），磁盘实证 `installed_new=["Luxtorpedav76.2.0"]`、`compat_vdf_present=true`，红线全绿（DPU `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / boot 10 零改动，回 `wave42g` PID `1967151`） |
| P05b.04 | Wine Cellar · 移除工具 | 通过 | [P05b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy016（aurora.wave92 PID `1968072`，`p05b04_v2.tgz`，独立审计 `ssot-agy016-verified.md`）Run 2 真 UI 卸载闭环通过：`compat_before` 含 6 项（含 `Luxtorpedav76.2.0`），经原装 `Wine Cellar -> Manage -> Luxtorpeda` 打开菜单聚焦 `Uninstall` 并以真实 uinput `BTN_SOUTH` 卸载（`clicked_uninstall=true`，零 `rmtree` 旁路），独立回读 `compat_after` 精确还原 5 项原装工具且零误伤在用工具、零错误横幅（`p05b04-luxtorp-uninstalled-v2.png`，附注：0ms 即刻截屏早于 WebView `UpdateState` 重绘；Run 1 `Dashboard` 超限横幅留作观察项），红线全绿（VDF 704 零变动，回 `wave42g` PID `1969940`） |
| P05b.05 | Wine Cellar · 使用中工具保护 | 通过 | [第二十轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十轮实体屏补测) |
| P05b.06 | Wine Cellar · 默认工具检测 | 通过 | [P05b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P05b.07 | Wine Cellar · 失效选择提示 | 通过 | [P05b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 `QA-AGY065`（`aurora.wave104` SHA `2189aee2…` PID `2451864`，Batch6 18:29 +08，证据 `D:\Aurora-Tools\qa-evidence\qa-agy065\report.json` `9b290677…` + 实拍 PNG 经 `#1` 目检确认）真实 UI 闭环通过：为 `Stone Story RPG`（`603390`）配置缺失兼容工具 `agy-missing-tool-test` 后，属性页渲染规范失效警告 `重置兼容工具偏好 · agy-missing-tool-test` 与 `Selected compatibility tool 'agy-missing-tool-test' is unavailable`（`06-p05b07-invalid-tool-prompt.png` `0c34d76f…`），点击 UI `重置兼容工具偏好`（`0xe61792eca0a6e9ba`）原生清除 `603390.json` 并恢复 `自动`（`cfg_exists_after_reset=false`，`07-p05b07-reset-ok.png` `20800f22…`），红线全绿（`wave42g` PID `2452701`、DPU/LUT/enc35 `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / `app.ron` 零变动） |
| P06a.01 | LSFG-VK + SGSR · 全局超分 | 通过 | [Wave 40A QA-v17](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v17) · `aurora.wave40a` LSFG 页全局档位查看，UI 与 `~/.config/lsfg-vk-sgsr/global.json`（`fg_enabled: true, multiplier: 2, flow_scale: 0.75`）一致 |
| P06a.02 | LSFG-VK + SGSR · 逐游戏超分 | 通过 | [Wave 40A QA-v17](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v17) · `aurora.wave40a` 纯手柄切换 `关闭补帧1× 原生画面` 并批准，UI 即时刷新 |
| P06a.03 | LSFG-VK + SGSR · 全局补帧 | 通过 | [Wave 40A QA-v17](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v17) · `~/.config/lsfg-vk-sgsr/global.json` 实时落盘 `fg_enabled: false` |
| P06a.04 | LSFG-VK + SGSR · 逐游戏补帧 | 通过 | [Wave 40A QA-v17](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v17) · 重启 `aurora.wave40a` 后 UI 与 `global.json` 持久化回读保持 `fg_enabled: false` |
| P06a.05 | LSFG-VK + SGSR · 帧数优化 | 通过 | [Wave 40A QA-v17](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v17) · 测后快照 100% 还原至初始值，`diff` 0 差异 |
| P06a.06 | LSFG-VK + SGSR · 分区覆盖 | 通过 | [第二十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十五轮实体屏稳态补测) · `df03993` 单次只读许可核验 `LSFG 全局默认`/`未选中游戏` 分区作用域与默认拒绝写入守卫 |
| P06a.07 | LSFG-VK + SGSR · 配置重置 | 通过 | [第二十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十五轮实体屏稳态补测) · `df03993` 核验全局视图隐藏 `reset_game_override` 防误清且写路径受默认拒绝守卫 |
| P06a.08 | LSFG-VK + SGSR · 界面语言 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 LSFG-VK + SGSR QAM 中文界面渲染清晰无乱码，零永久授权 |
| P06a.09 | LSFG-VK + SGSR · DLL重扫 | 通过 | [第二十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十五轮实体屏稳态补测) · `df03993` 信息页准确显示 `lsfg-vk.dll` 就绪并与磁盘一致，重扫受权限守卫保护 |
| P06d.01 | LSFG-VK + SGSR · 读取层最新上报 | 通过 | [第二十八轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十八轮实体屏历史失败复测) · `72bfdab` 实屏即刻渲染 Vela 待命 / 2× FP16 / SGSR 2.0 / 120Hz 实时上报，不再卡在“连接中” |
| P06d.02 | LSFG-VK + SGSR · 识别游戏目标 | 通过 | [Wave 21 块 D 实机回填](odin3-game-mode.zh-CN.md#wave-21-块-d-实机回填) · `aurora.wave21` 实机在活动游戏 `The Witness` 下打开 Tab 3 `Odin3`，准确识别单游戏目标 `The Witness`（跟随全局）。 |
| P06d.03 | LSFG-VK + SGSR · 全局状态 | 通过 | [Wave 18–19](odin3-game-mode.zh-CN.md#wave-1819-实机回填) · w19-01/02 实屏：SGSR 独立模式、补帧关闭、输出 1920 × 1080／原生直出，运行库等待 Vulkan 层。 |
| P06d.04 | LSFG-VK + SGSR · 逐游戏状态 | 通过 | [Wave 55 实机回填（qa-dsh42）](odin3-game-mode.zh-CN.md#wave-55-实机回填qa-dsh42-p06d04) · 2026-12-24 qa-dsh42 在 aurora.wave53 实测 TUNIC 553420 原装 QAM→Decky→LSFG-VK + SGSR：创建《TUNIC》独立配置 override_lsfg=true，光流采样比例 0.75→0.70（profiles/553420.json 仅 flow_scale 变），config digest 0b3826…→a9e262…（36→37 files）、global 007bfbf1… 不变、邻游 35 profile 全同；重开与 SIGTERM 退游重启（新 PID 808464）读回同为 70%；跟随全局后 profiles/553420.json 消失、config/live 回 0b3826…/67e4f1… 基线；Tweaks sha 519a6750… 不变；红线 0→0。限定：未验证 flow_scale 对实测帧率的量化影响，不宣称帧率。历史：Wave 42H qa-dsh13、Wave 50 qa-dsh31/qa-dsh33/qa-dsh34、qa-dsh36 FAIL、Wave 51 默认全量 Allow 纠偏、Wave 52 自动 disclosure 均见前文，均非当前状态。 |
| P06d.05 | LSFG-VK + SGSR · 原生与输出帧区分 | 通过 | [Wave 42A DSH QA](odin3-game-mode.zh-CN.md#wave-42a-实机回填dsh-qa) · TUNIC 运行中 `status-553420.json` 成对上报 `native_fps≈60.09` / `output_fps≈120.18`，`fg_active=true`、`multiplier=2`，`actual_gen_frames` 持续递增 |
| P06d.06 | LSFG-VK + SGSR · 过期上报处理 | 通过 | [第二十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十五轮实体屏稳态补测) · `df03993` 单次许可退出重开后立即失效重询且默认 `< 拒绝`，`decky-grants` 零持久记录 |
| P06d.07 | LSFG-VK + SGSR · 读取未改写Vela配置 | 通过 | [第八轮](odin3-game-mode.zh-CN.md#2026-12-17-第八轮实体屏补测) |
| P06e.01 | LSFG-VK + SGSR · 补帧编辑 | 通过 | [Wave 39B QA-v16](odin3-game-mode.zh-CN.md#wave-39b-实机回填qa-v16) · 原装 `LSFG-VK + SGSR` 中文面板手柄按 `A` 切补帧为 `关闭`（`LSFG 3× -> LSFG 关`），Wave 37A `ToggleField`/`focus.js` 焦点丝滑下移不再卡死 |
| P06e.02 | LSFG-VK + SGSR · 超分编辑 | 通过 | [Wave 40A QA-v17](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v17) · `aurora.wave40a` 纯手柄在 SGSR 页编辑 `边缘方向抗锯齿滤波` 并确认保存，`~/.config/lsfg-vk-sgsr/global.json` `sgsr_edge_dir: true -> false` |
| P06e.03 | LSFG-VK + SGSR · 取消改动 | 通过 | [Wave 40A QA-v17](odin3-game-mode.zh-CN.md#wave-40a-实机回填qa-v17) · 再次编辑后按 `< 拒绝`，`~/.config/lsfg-vk-sgsr/global.json` 保持 `false` 0 写入 |
| P06e.04 | LSFG-VK + SGSR · 确认保存 | 通过 | [Wave 39B QA-v16](odin3-game-mode.zh-CN.md#wave-39b-实机回填qa-v16) · 原装面板按 `A` 切 `关闭` 触发 `update_settings` 确认并写回配置，`LSFG 3× -> LSFG 关` 徽章实时更新 |
| P06e.05 | LSFG-VK + SGSR · 恢复原值 | 通过 | [Wave 39B QA-v16](odin3-game-mode.zh-CN.md#wave-39b-实机回填qa-v16) · 测后 100% 恢复原值并核对无残留 |
| P06b.01 | LSFG-VK + SGSR · 帧数优化页显示 | 通过 | [P06b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P06b.02 | LSFG-VK + SGSR · Turnip动态选择 | 通过 | [P06b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy013（aurora.wave90 `4616b69b…` PID `1883720`/`1886512`，`harvest/report.json` + `harvest2/report.json` + `harvest2/shots/p06b-02/05..09.png`）PASS：真进 TUNIC（`553420`）详情页→QAM→Decky→`LSFG-VK + SGSR`→`帧数优化` 页，原禁用 `Turnip 渲染路径` 行已解锁可聚焦；首跑由 `自动（由 Turnip 动态选择）` 切 `强制 SYSMEM（共享内存）`，跨进程重启新 `aurora.wave90` 后次跑 `p06b-05-turnip-row.png` 持久化回读 `强制 SYSMEM（共享内存）`（证实经 Armada Control `patch_tweaks` 跨插件写盘），随后展开三档下拉（`p06b-06`）依次实切 `SYSMEM`（`p06b-07`）→`GMEM`（`p06b-08`）→还原 `自动`（`p06b-09`）；测后 100% 还原与红线全绿（`aurora.wave42g` PID `1888234`，`redline.all_ok=true`） |
| P06b.03 | LSFG-VK + SGSR · sysmem生效 | 通过 | [P06b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy023（aurora.wave95 PID `2104097`，`p06b/agy-qa-agy023-p06b-20261225-081500/p06b-report.json`、`shots/01..03,06-*.png`，独立审计 `ssot-agy023-verified.md`）全链路实机通过：`Megabonk`（`3405340`）详情页→`LSFG-VK + SGSR`→`帧数优化` 真 UI 切换 `Turnip 渲染路径 = 强制 SYSMEM (共享内存)`，独立核验 `/etc/armada/game-tweaks.json` 落盘 `"3405340": {"env": {"TU_DEBUG": "sysmem"}}`（SHA `31400928…`）；真点开始游戏拉起 `S:\common\Megabonk\Megabonk.exe`（PID `2104856`），全进程树 **15/15 进程** `/proc/<pid>/environ` 精确验出 `TU_DEBUG=sysmem` 且 0 `noubwc`，洁净退出；测后 UI 还原「自动」并逐字节还原 `/etc/armada/game-tweaks.json`（SHA `f2ce50c1…`），红线全绿（`redline.all_ok=true`，回 `aurora.wave42g` PID `2106003`） |
| P06b.04 | LSFG-VK + SGSR · GMEM生效 | 通过 | [P06b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy023（aurora.wave95 PID `2104097`，`p06b/agy-qa-agy023-p06b-20261225-081500/p06b-report.json`、`shots/04..06-*.png`，独立审计 `ssot-agy023-verified.md`）全链路实机通过：`Megabonk`（`3405340`）详情页→`LSFG-VK + SGSR`→`帧数优化` 真 UI 切换 `Turnip 渲染路径 = 强制 GMEM (GPU 片上内存)`，独立核验 `/etc/armada/game-tweaks.json` 落盘 `"3405340": {"env": {"TU_DEBUG": "gmem"}}`（SHA `93482ece…`）；真点开始游戏拉起 `S:\common\Megabonk\Megabonk.exe`（PID `2105527`），全进程树 **15/15 进程** `/proc/<pid>/environ` 精确验出 `TU_DEBUG=gmem` 且 0 `noubwc`，洁净退出；测后 UI 还原「自动」并逐字节还原 `/etc/armada/game-tweaks.json`（SHA `f2ce50c1…`），红线全绿（`redline.all_ok=true`，回 `aurora.wave42g` PID `2106003`） |
| P06b.05 | LSFG-VK + SGSR · 刷新率联动 | 通过 | [P06b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy040（aurora.wave99 `411e1ad6…` + `host.js` `b9a3a963…` + `bridge.py` `3aa2d0f9…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy040\p02b05\shots\p06b05-lsfg-60hz-measure-3.png`，独立核验 `ssot-agy040-verified.md`）实机联动通过：经 QAM 性能页切换 `刷新率目标 60 Hz`（`DSI-1 = 60000 mHz`）后，在原装 `LSFG-VK + SGSR` 面板点击 `刷新实测频率`，`显示面板信息` 实屏实时由 `120.10 Hz` 刷新为 `60.05 Hz`（`DSI-1 ICNA3520 1920 × 1080 裸屏`）；测后还原 `aurora.wave42g`（PID `2247770` `Tab/Home`）且红线全绿（活 Sway PID `61791`、`DSI-1=120000 mHz`、DPU/LUT/enc35 `0/0/0/0`、VDF 704 / userdata 4085 / boot 10 / saves 421 / upscale 73 零改动） |
| P06b.06 | LSFG-VK + SGSR · 校准还原 | 通过 | [P06b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy040（aurora.wave99 `411e1ad6…` + `host.js` `b9a3a963…` + `bridge.py` `3aa2d0f9…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy040\p02b05\shots\p06b05-lsfg-120hz-measure-3.png`，独立核验 `ssot-agy040-verified.md`）实机还原通过：经 QAM 性能页恢复 `120 Hz`（`DSI-1 = 120000 mHz`、`panel_refresh.json` SHA `2d7fc4b1…` 精确还原）后，在原装 `LSFG-VK + SGSR` 面板点击 `刷新实测频率`，实屏读数实时恢复 `120.08 Hz`，`PanelCalibrationModal`（`120.08 Hz`）与全部 S0 LSFG 配置逐项还原一致；测后还原 `aurora.wave42g`（PID `2247770` `Tab/Home`）且红线全绿（活 Sway PID `61791`、DPU/LUT/enc35 `0/0/0/0`、VDF 704 / userdata 4085 / boot 10 / saves 421 / upscale 73 零改动） |
| P06c.01 | LSFG-VK + SGSR · 任务列表 | 通过 | [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14) · 实机精准列出隔离测试进程 `sleep 67`（PID `14161`） |
| P06c.02 | LSFG-VK + SGSR · 结束指定测试进程 | 通过 | [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14) · `end_task` 对隔离 `sleep 67`（PID `14161`）精准发送 `SIGTERM -15` 终止，`remaining=0` 零误杀 |
| P06c.03 | LSFG-VK + SGSR · 清理资源取消 | 通过 | [Wave 36B QA-v14](odin3-game-mode.zh-CN.md#wave-36b-实机回填qa-v14) · 隔离测试进程验证清理取消路径无副作用、零误杀 |
| P06c.04 | LSFG-VK + SGSR · 系统进程保护 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| P07.01 | Odin3 NPU Power · 只读标记 | 通过 | [P07](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P07.02 | Odin3 NPU Power · NPU活动状态 | 通过 | [P07](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P07.03 | Odin3 NPU Power · 温度传感器 | 通过 | [P07](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P07.04 | Odin3 NPU Power · 功耗状态 | 通过 | [P07](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · [Wave 26 QA-v7](odin3-game-mode.zh-CN.md#wave-26-实机回填qa-v7) `aurora.wave26` 实机经原生权限弹窗从 `Eco` 真切回 `✓ 智能动态能效（推荐）(Auto)`（`config.bin seq 1670->1674, preset_id=3, mode=2, power_mode=1`），关 QAM 重入 2 次零断连，`/run/vela-npu/power/` 0 写入 · 2026-12-24 qa-agy002（aurora.wave87b `a73dfde9…`）复验原装 NPU Power 切换 `auto -> eco`（`seq 1682->1684, preset_id 3->0, mode 2->1, pmode 0x1->0x8`，`/run/vela-npu/power/` 0 写入）并还原 |
| P07.05 | Odin3 NPU Power · 档位参数 | 通过 | [P07](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P07.06 | Odin3 NPU Power · 核心电压上限 | 通过 | [P07](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P07.07 | Odin3 NPU Power · 总线电压上限 | 通过 | [P07](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P07.08 | Odin3 NPU Power · 深眠设置显示 | 通过 | [P07](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P07.09 | Odin3 NPU Power · Vela服务状态 | 通过 | [P07](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P07.10 | Odin3 NPU Power · 无写入操作 | 通过 | [P07](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) |
| P08.01 | Tech Collections · 已登录账号预览匹配项 | 通过 | [第三十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十一轮实体屏-wave-30-31-验收) · `7fc87de` 在 `管理插件` 临时显露 `Tech Collections 0.1.3` 后实屏只读预览 12,295 项库匹配分类（`升频技术: 236`、`DLSS SR: 192`、`FSR 1–4`、`XeSS SR: 65`）并干净还原隐藏（零写 Steam VDF、`"records":[]`）；[Wave 26 QA-v7](odin3-game-mode.zh-CN.md#wave-26-实机回填qa-v7) 复验取消隐藏 + 授权 + 扫描 12,251 项本地库预览分类（`P08.04–.06` 离线态同步报错未标绿） |
| P08.02 | Tech Collections · 筛选匹配项 | 通过 | [P08](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy042（aurora.wave99 `411e1ad6…`，`qa_agy018` `c49ca627…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy042\p0802\shots\`，独立核验 `ssot-agy042-verified.md`）全三项筛选实机人工目检通过：类别筛选切出不同子集（`category_filter_distinct_subsets=True`，All / Compatibility / Steam Deck / All 依次 `3 → 1 → 2 → 3`）；最少游戏数筛选降零并还原（`min_game_count_filter_drops_to_zero_and_restores=True`，`p0802-min-09.png`：`最少游戏数 3902` → `显示 0/3` → 恢复 `3/3`）；隐藏已有收藏夹实屏验证（`p0802-dup-off.png`：`隐藏已有收藏夹 关闭`、`Deck Playable (已存在)` 可见、`显示 3/3` → `p0802-dup-on.png`：`隐藏已有收藏夹 开`、`显示 2/3` 隐藏已有项 → 恢复 `de92c29a5250` `显示 3/3`）；零顶栏重绘、`readonly_zero_shelf_write=True`，`local-collections` 与 `loader.json`（`5bceaa98…`）精确 S0 还原，全 3 阶段红线全绿（活 Sway PID `61791`、`DSI-1=120000 mHz`、DPU/LUT/enc35 `0/0/0/0`、VDF 704 / userdata 4085 / boot 10 / saves 421 零改动，回 `aurora.wave42g` PID `2258219` `Tab/Home`） |
| P08.03 | Tech Collections · 手选生成收藏 | 通过 | [Wave 42H DSH QA（qa-dsh12）](odin3-game-mode.zh-CN.md#wave-42h-qa-dsh12-回填) · `aurora.wave42h` 实机 PASS：候选分组级手选 2 组（Deck Playable 3900 + Deck Verified 2770 = 6670 union，overlap 0；仅分组级 toggle、无逐游戏手选），清选不写（sha e16a0927… gen5 不变）；p08-import → `dfafdaca…` gen7 ids[69,70]，refresh/重开一致；测后 shelf 回 e16a0927… gen5，loader/runner 回 wave42g |
| P08.04 | Tech Collections · 修改收藏 | 通过 | [Wave 42H DSH QA](odin3-game-mode.zh-CN.md#wave-42h-实机-qa-回填) · `aurora.wave42h`（sha 57fe4463…，commit 43ef928b / 0cebe792，CI 51184234764）实机 PASS：原生 OSK 从「收藏夹名称」「可见游戏 App ID」两行打开，VKeyboard 文字仅入草稿（未漏 QAM tab、视图未丢）；草稿期 shelf 不变，显式 p08-rename/p08-add/p08-remove 才落盘。混合改 gen6→7 rename `qa-dsh11-shelf`→8 +41900（2771）→9 −70（2770）= 原集 −70 +41900；重载后 sha `07642c52…` gen9 ids[69]、名字/成员/计数一致，70 未复活、41900 在、无部分写 |
| P08.05 | Tech Collections · 重复导入幂等 | 通过 | [Wave 42H DSH QA](odin3-game-mode.zh-CN.md#wave-42h-实机-qa-回填) · `aurora.wave42h` 实机 PASS：p08-refresh 后同一候选（Deck Verified，同 2770 appids）连续两次 p08-import，sha `1ba021e0…` / gen11 / ids[69,73] / mtime 均不变（无新棚、无重复成员、无 revision、无写）；重载一致；非成员 remove no-op 亦 sha `133110af…` gen7 不变 |
| P08.06 | Tech Collections · 删除测试收藏 | 通过 | [Wave 42H DSH QA](odin3-game-mode.zh-CN.md#wave-42h-实机-qa-回填) · `aurora.wave42h` 实机 PASS：当前视图 receipt id73 经一次确认删除，gen11 [69,73]→gen12 [69]，group 69 JSON 逐字节不变，重载后消失且无 receipt 行；子项「未签发/跨视图删除」未构造、BLOCKED（不算新场景、不增 PASS），按 QA 判定主场景 PASS |
| P08.07 | Tech Collections · 重开保留 | 通过 | [第十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第十五轮实体屏补测) |
| P08.08 | Tech Collections · 禁止写回Steam | 通过 | [第十五轮](odin3-game-mode.zh-CN.md#2026-12-17-第十五轮实体屏补测) |
| P09a.01 | Vela · 详情目标名称 | 通过 | [Wave 14–15](odin3-game-mode.zh-CN.md#wave-1415-实机回填) · [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测)已有目标名称依据；`w15-08` 补录 Vela 0.25.1 真实业务面板。 · [Wave 16–17](odin3-game-mode.zh-CN.md#wave-1617-实机回填)：新截图为无游戏状态，详情目标名称仍以前述历史实测为准。 |
| P09a.02 | Vela · 模型选项展示 | 通过 | [Wave 14–15](odin3-game-mode.zh-CN.md#wave-1415-实机回填) · [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测)已有模型选项依据；`w15-08` 补录业务面板，不等于模型已切换。 · [Wave 16–17](odin3-game-mode.zh-CN.md#wave-1617-实机回填)：超分／插帧页分别显示对应提示，不据此判定模型已切换。 |
| P09a.03 | Vela · 状态持续刷新 | 通过 | [Wave 14–15](odin3-game-mode.zh-CN.md#wave-1415-实机回填) · [第二十六轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十六轮实体屏硬骨头与修复验收)已有状态刷新依据；`w15-08` 补录 Vela 0.25.1 真实业务面板。 · [Wave 16–17](odin3-game-mode.zh-CN.md#wave-1617-实机回填)：手柄切页后可见内容变化；不是游戏中遥测持续刷新的新证明。 |
| P09a.04 | Vela · 实际切换模型 | 通过 | [Wave 56 实机回填（qa-dsh43）](odin3-game-mode.zh-CN.md#wave-56-实机回填qa-dsh43-vela-p09a040510) · 2026-12-24 qa-dsh43 在 aurora.wave53 TUNIC PID 820117 原装 Vela 实际切换 CuNNy→CuNNy HQ→CuNNy（UI 选中读回✓，live sr 与 telemetry graph cunny_4x32_540_d2s2→cunny_8x32_540_d2s2→cunny_4x32_540_d2s2 随切、npuMs≈2.8→4.26→2.81、daemon jobs 递增、LIVE SWITCH 日志），PASS。 |
| P09a.05 | Vela · 分辨率生效 | 通过 | [Wave 56 实机回填（qa-dsh43）](odin3-game-mode.zh-CN.md#wave-56-实机回填qa-dsh43-vela-p09a040510) · 2026-12-24 qa-dsh43 在 aurora.wave53 原装 Vela 选择「600p (2×)」：live in_res=600p、同 PID 820117 遥测 active / inW=960 inH=540 / outW=1920 outH=1080 / override=1 / graph=cunny_4x32_540_d2s2，active_clients=1、jobs 12146→12387，日志 ZERO-RESTART IN_RES OVERRIDE / ACTIVE!；PASS。 |
| P09a.06 | Vela · 快速网格 | 通过 | [第三十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十二轮实体屏-wave-32-与非破坏补测) · `8bbda04` 只读渲染快速网格（`关闭 原生 ✓`/`CuNNy 均衡`/`CuNNy HQ`）与自动目标 `Tunic.exe`，零写入 |
| P09a.07 | Vela · 精确模式 | 通过 | [P09a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy002（aurora.wave87b `a73dfde9…`）PASS：Sora `3447040`（《空之轨迹 the 1st》）真启动无 `launch_failure`（`screen=Game`）；原装 Vela 超分页「低延迟」（精确模式）手柄切换写回并读回 `/home/armada/homebrew/settings/upscale/live/3447040.json` `npuexact: 1->0->1`（`model="fsr4fast", npu=2, fastgrid=810`）；测后 100% 还原（`upscale_diff=[]`、回归 `aurora.wave42g`）且红线全绿（`all_redlines_ok=true`，kernel 0/0/0/0，VDF 704/userdata 4085/saves 421/boot 10 零变动）。历史：2026-12-23 qa-dsh23、2026-12-24 qa-dsh94（wave76 `vela-launch` 白名单阻断）均已由 Wave79+ 解除并被本轮实机覆盖 |
| P09a.08 | Vela · 实际NPU超分 | 通过 | [Wave 50 实机回填（qa-dsh32）](odin3-game-mode.zh-CN.md#wave-50-实机回填qa-dsh32-p09a08-pass) · 2026-12-23 qa-dsh32 在 aurora.wave49 上 PASS：TUNIC PID 650355 六键逐字读回 VELA_NPUSR=1 / MODEL=cunny / RES=game / SHARP=0 / EDGEAA=2 / IN_RES=720p；runner/父进程/未配置对照/他游 Megabonk 的 Vela env=0；Vela layer 非 bypass 实际 1280x720→1920x1080 @fsr4npud_cunny4x32_m15x_720_d2s3，NPU jobs 5163→9014、total_errors 0→0、loaded_graph 实际执行；退出恢复 localconfig 原 sha，runner 回 aurora.wave42g，红线 0/摘要全同。历史：2026-12-23 qa-dsh29 实机 FAIL（仅 marker 入游戏）；qa-dsh23 BLOCKED（WS 直调非产品入口） |
| P09a.09 | Vela · 实际补帧 | 通过 | [P09a](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy002（aurora.wave87b `a73dfde9…`）PASS：TUNIC `553420` 经原装 Vela 启用 CuNNy + FG 2×，以 15 词 `launch_set`（含 `VELA_NPUFG=1 VELA_NPUFG_ASYNC=1 VELA_FG_QUALITY=quality VELA_FG_HIGH_HTP=1` 等）真启动无 `launch_failure`；`/tmp/vela-live/npufg-553420.status.json` 由 `standby` 激活为 `state="active", fused=1, mult=2`（1920×1080），`/run/vela-npu/diag/status.json` 实测 `loaded_graphs=["rife415_lite_288x160_pyr_gs16_b23"], active_clients=1, total_jobs 25975->25976, total_errors=0`，`/run/vela-npu/power/` 0 写入；测后 100% 还原与红线全绿（`all_redlines_ok=true`）。历史：2026-12-23 qa-dsh23 仅只读 BLOCKED |
| P09a.10 | Vela · 全局暂停恢复 | 通过 | [Wave 56 实机回填（qa-dsh43）](odin3-game-mode.zh-CN.md#wave-56-实机回填qa-dsh43-vela-p09a040510) · 2026-12-24 qa-dsh43 在 aurora.wave53 原装 Vela 系统页「暂停所有游戏的 Vela」：ui_settings.json paused_all false→true→false，live sr=cunny,in_res=600p→off→cunny,in_res=600p，daemon active_clients 1→0→1，jobs 停增后复增；PASS。 |
| P09a.11 | Vela · 重置 | 通过 | [Wave 56 实机回填（qa-dsh47）](odin3-game-mode.zh-CN.md#wave-56-实机回填qa-dsh47-p09a11) · 2026-12-24 qa-dsh47 在 aurora.wave55 原装 Vela 超分页先启用 CuNNy（npu_extra/553420 sr=cunny）→系统页「重置此游戏」→「确认重置」：npu_extra/553420 消失、npusr.ini sr=off、npufg.ini fg=0，邻游 live/gamecfg/npu 根 digest 未变、localconfig 前后 4104b043…；仅实机行为 PASS，离线 v2 gate 未宣 PASS。 |
| P09a.12 | Vela · 仅修复目标窗口 | 通过 | [Wave 70 实机回填：qa-dsh80 P09a.12](odin3-game-mode.zh-CN.md#wave-70-实机回填qa-dsh80-p09a12) · 2026-12-24 lead 接受 qa-dsh80（aurora.wave70）：3447040 有 kit、appcfg resolution_override 1280x720→Default（0.66s）；210970/553420 阴性未变、六树全量还原；红线38/38 ALL_OK；P09a.12 仅实机行为 PASS。 |
| P09b.01 | Vela · NPU就绪状态 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| P09b.02 | Vela · 自动功耗模式显示 | 通过 | [第九轮](odin3-game-mode.zh-CN.md#2026-12-17-第九轮实体屏补测) |
| P09b.03 | Vela · 功耗切换联动 | 通过 | [Wave 20 块 C 实机大考](odin3-game-mode.zh-CN.md#wave-20-块-c-实机大考) · `aurora.wave20` 实机显式确认 Vela `set_npu_power_mode ["perf",null]` 切换性能档并还原 `["auto",null]`，全程 `/run/vela-npu/power/` 零写入 · 2026-12-24 qa-agy002（aurora.wave87b `a73dfde9…`）复验原装 Vela 切 `npu_power_mode: auto -> perf -> auto`，`/run/vela-npu/power/` 0 写入 |
| P09b.04 | Vela · 冲突提示 | 通过 | [第三十二轮](odin3-game-mode.zh-CN.md#2026-12-17-第三十二轮实体屏-wave-32-与非破坏补测) · `8bbda04` 实屏确认双帧生成冲突横幅（`LSFG-VK + SGSR / Vela`）与 NPU 只读保护提示 |
| P09b.05 | Vela · 更新准备 | 通过 | [Wave 57 实机回填（qa-dsh51）](odin3-game-mode.zh-CN.md#wave-57-实机回填qa-dsh51-p09b05) · 2026-12-24 qa-dsh51 在 aurora.wave57 原装 Vela 0.25.1 系统页「更新」单击一次：显示「正在校验下载…」→「请在 Decky 弹窗中确认更新」；journal PluginLoader 记录 update 0.32.1 zip checked sha256 46a062c5… == update.json.latest.digest；仅 bounded prepare-only，仍 0.25.1，package/main/index 与 update.json 字节未变，未确认安装。 |
| P09b.06 | Vela · 迁移 | 通过 | [P09b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 QA-AGY052（`aurora.wave101` `9741e7a9…` PID `2295147`/`2298052`，`PluginLoader v3.3.1` root WS RPC，独立核验 `ssot-agy052-verified.md`）原装 UI 闭环通过：在真实 `root:root 0755` `/var/home/armada/homebrew/plugins/` 下，经 Aurora `Install plugin (Local ZIP)` → `PluginLoader v3.3.1` root WS RPC 对隔离插件 `AGY Vela Iso`（`agy-test-vela-iso`）完成 v1（`0.25.1-iso`，`op_id=1`、`observed_import=true`）安装与 v1 → v2（`0.32.1-iso`，`op_id=2`、`observed_import=true`、`已验证包 #cf110288` 且自动生成回滚备份 `0.25.1-iso`，`found-iso-step-7.png` 目检核验）本地迁移升级，并拒收损坏 ZIP（`error_kind="corrupt_manifest"`，`p09b-06-iso-corrupt-rejected.png` 确认 `0.32.1-iso` 完好、线上 `upscale` 73 文件树 S0 `19d60a53…` 零变动）；测后洁净还原 `aurora.wave42g`（PID `2301227` `Tab/Home`）与 `Wine Cellar 0.1.7`（SHA `30569b3b…`），红线全绿（活 Sway `61791`、`DSI-1=120000 mHz`、DPU/LUT/enc35 `0/0/0`、VDF 704 / userdata 4085 / boot 10 / saves 421 零变动） |
| P09b.07 | Vela · 取消更新 | 通过 | [P09b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 qa-agy013（aurora.wave90 `4616b69b…` PID `1878501`，`vela-tb0c/report.json` + `vela-tb0c/logs/vela-p09b07-{host,loader}.log` + `vela-tb0c/shots/vela-03/04-no-prompt-timeout/05-after-b-cancel.png`）PASS：原装 QAM→Decky→Vela `0.25.1` 系统页跳过 `更新 NPU 到 v44` 精确触发 `更新`（`02:25:41` `PluginLoader[2125]` 校验 `0.32.1` zip SHA-256 `46a062c5…`），目视 `vela-04-no-prompt-timeout.png` 确认弹出原生确认模态 **`确认更新 Decky 插件？ / Vela · 0.32.1 / SHA 46a062c5b934d022`** 且默认高亮焦点在 **`< 取消`**（`focused_id` 切 `0xf56c693a1b68a706`）；单按 B（`14.229s < 30s` 截止）后目视 `vela-05-after-b-cancel.png` 显示 **`已取消`** 并留在 `< Vela`（对应源码 `runtime.rs:6329-6337` 唯一路径，实证 `utilities/cancel_plugin_install` 经活 WebSocket 获 Decky Loader 3.3.1 `Ok(null)` 单次 ACK），静置 `+5.2s` 核验 Vela 仍 `0.25.1`（73 文件目录摘要 `19d60a53…` 与 `update.json` `298c4c85…` 零变动、`zero_confirm_and_install=true`、`/etc`·固件·`/run/vela-npu/power` 零脏写，Sway `61791`/内核 `0/0/0/0`/清单 704·4085·10·421 零损；附注：本轮脚本因状态文件未导模态按钮文本误报 FAIL 且瞬态 unit 还原 `restart_rc=5`，随后 `harvest2` 终检 `aurora.wave42g` PID `1888234` 全红线通过） |
| P09b.08 | Vela · 回滚 | 通过 | [P09b](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-25 QA-AGY052（`aurora.wave101` `9741e7a9…` PID `2295147`/`2298052`，`PluginLoader v3.3.1` root WS RPC，独立核验 `ssot-agy052-verified.md`）原装 UI 闭环通过：于隔离插件 `AGY Vela Iso` 触发真实 UI `回滚插件 0.25.1-iso` → `PluginLoader v3.3.1` root WS RPC（`op_id=2`、`from_version=Some("0.32.1-iso") to_version=0.25.1-iso`、`observed_import=true`，`p09b-07-iso-rolled-back.png` 显示「插件已回滚到已验证的备份版本。」），继而经真实 UI `卸载插件`（`op_id=3`、`observed_unload=true`，`p09b-08-iso-uninstalled.png` 显示「插件已卸载，已保存的权限已清除。」、`agy-test-vela-iso` 彻底清除）；线上 `upscale` 73 文件树 S0 `19d60a53…` 与 `Wine Cellar 0.1.7`（SHA `30569b3b…`）精确完好，测后还原 `aurora.wave42g`（PID `2301227` `Tab/Home`）且红线全绿（活 Sway `61791`、`DSI-1=120000 mHz`、DPU/LUT/enc35 `0/0/0`、VDF 704 / userdata 4085 / boot 10 / saves 421 零变动） |
| P09b.09 | Vela · 报告脱敏预览 | 通过 | [Wave 57 实机回填（qa-dsh53）](odin3-game-mode.zh-CN.md#wave-57-实机回填qa-dsh53) · 2026-12-24 qa-dsh53：in-game TUNIC 553420 运行中 F2→Decky→Vela→系统→「反馈问题」→默认 reason「✓ 游戏崩溃」→收集日志→预览；未按发送。reports/553420-20261224-051701.zip 12,942 B/10 files，status=saved、report_id=null；解包审计 /home/armada 0、host 0、SteamID 0、LAN IP 0（armada 17 次全为产品/包名）。journal 仅 report saved，无 report sent。 |
| P09b.10 | Vela · 未确认不发送 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 Vela 默认< 拒绝且未显式确认零发送（NO_VELA_REPORTS_DIR） |
| P10.01 | 跨插件 · Steam游戏组合 | 通过 | [P10](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy004（aurora.wave88 `41e89e29…` PID `1736231`）PASS：在 Armada Control / LSFG-VK + SGSR（PID `2137`）/ Vela / Odin3 NPU Power 共存态下真启 Steam 游戏 TUNIC（`553420`，`shots/p10-p1001-game-a-running.png` 显示「TUNIC ✓ 运行中」）；实读 Proton 子进程树 `/proc/{1736390,1736470,1736492}/environ` 完整继承 `SteamAppId=553420` 及 13 个 `VELA_NPUSR_*`/`VELA_NPUFG_*` 变量，`single_injection_ok=true, framegen_conflict=false, duplicates={}`；退游干净（`game_a_retired_clean=true`），测后 100% 还原与红线全绿（`redline.all_ok=true`） |
| P10.02 | 跨插件 · 非Steam组合 | 通过 | [P10](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy007（aurora.wave88 `41e89e29…` PID `1772537`）PASS：在 `Library -> 非 STEAM 18`（`shots/a02e-nonsteam-card-focused.png` → `a02f-nonsteam-detail.png` → `a03-nonsteam-running.png`）由 `aurora.wave88` 实启非 Steam 快捷方式 `000-agy-test-nonsteam`（PID `1772932`，`ppid=1772537`），完整保留 `argv`（`["/tmp/agy-qa-agy007/agy-test-nonsteam.sh","--agy-test-flag","alpha","two words"]`，`args_ok=true`）、`env`（`AGY_TEST_PROFILE=agy-test-nonsteam-p1002`、`FEX_APP_CONFIG=/var/home/armada/.cache/armada-fex/2147484649.1772932.json`、`STEAM_COMPAT_APP_ID=2147484649`、`SteamAppId=0`、`SteamGameId=9223376336150593536`、`WAYLAND_DISPLAY=wayland-1`，`env_ok=true`）与 `armada-game-launch` 包装，退游干净并 100% 还原（`shortcuts_restored_mid=true, app_ron_restored_mid=true`，终检回归 `aurora.wave42g` PID `1784971` 且红线全绿） |
| P10.03 | 跨插件 · 跨游戏切换 | 通过 | [P10](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy004（aurora.wave88 `41e89e29…` PID `1736231`）PASS：紧接 TUNIC（`553420`，带 13 个 Vela env）干净退游后，同活会话切换真启另一 Steam 游戏 Megabonk（`3405340`，`shots/p10-p1003-game-b-running.png` 显示「Megabonk ✓ 运行中」）；实读 `/proc/{1736647,1736727,1736749}/environ` 仅含 `SteamAppId=3405340`，`zero_stale_game_a_bleed=true`（零 Game A Vela/AppID 串游泄露），`single_injection_ok=true`；退游干净（`game_b_retired_clean=true`），测后 100% 还原与红线全绿（`redline.all_ok=true`） |
| P10.04 | 跨插件 · 包装器只注入一次 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) · 2026-12-24 qa-agy004（aurora.wave88）复验 TUNIC（`553420`）/ Megabonk（`3405340`）及 `armada-game-launch` 样本均 `single_injection_ok=true, duplicates={}` |
| P10.05 | 跨插件 · 保留启动参数 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| P10.06 | 跨插件 · 环境变量继承 | 通过 | [第十九轮](odin3-game-mode.zh-CN.md#2026-12-17-第十九轮实体屏补测) |
| P10.07 | 跨插件 · 保留HDR | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 游戏启停全程 DSI-1 hdr:false 与 120Hz/transform 保持一致 |
| P10.08 | 跨插件 · 冲突提示 | 通过 | [P10](odin3-game-mode.zh-CN.md#decky-loader-与插件原装界面) · 2026-12-24 qa-agy007（aurora.wave88 `41e89e29…`）PASS：对 TUNIC（`553420`，`shots/a04a-tunic-focused.png` → `a04b-tunic-detail.png`）构造 LSFG+VELA 双帧生成冲突启动，实机弹出冲突阻断弹窗 `modal="launch_failure"`（`shots/a04-p1008-conflict-dialog.png`，`focused_label="关闭"`，`tunic_spawned=false`），未静默覆盖任何插件配置（`upscale_unchanged=true, lsfg_set_unchanged=true, lsfg_cfg_unchanged=true, app_config_unchanged=true`），按 B 取消干净关闭回详情页（`shots/a05-p1008-after-b-cancel.png`，`modal=null`）；终检 100% 还原与红线全绿 |
| P10.09 | 跨插件 · 退出还原 | 通过 | [第二十一轮](odin3-game-mode.zh-CN.md#2026-12-17-第二十一轮实体屏稳态补测) · df03993 VVVVVV/TUNIC 退出后首页焦点与 /etc/armada 哈希完全还原 |


## 2026-12-24 QA93–95 回填（0 新 PASS，SSoT 724/845）

- qa-dsh93（wave76，13:54–14:15）：S4-2 G11.01/.02 **PARTIAL，0 G11 PASS**。Megabonk 3405340 经 saved-library 窗口真启动到角色选择；未到 Chatbox/OSK、未输字。G11.01 缺可到达的命名字段；G11.02 仍 PARTIAL。下一步：在约 34s saved-library 窗口内完成角色确认后探 Chatbox/OSK；G11.01 另找有真实命名字段的游戏。回 wave42g PID1421096；DPU/LUT/enc35 0/0/0，VDF/userdata/saves 同 baseline。
- qa-dsh94（wave76，14:21–14:29）：S2-1 Vela，**0 新 PASS**。P09a.07 BLOCKED：重启后 `steam://rungameid/3447040` → Sora 详情 → A → `modal=launch_failure`「Aurora 无法确认启动程序。请检查启动选项中 %command% 前的命令，原设置已保留。」，无 Sora 进程；根因 `vela-launch` 不在 `canonical_safe_wrapper` 白名单。下一步：经审查解决 `vela-launch` wrapper 归属后真 uinput 重测并核窗口/进程。异常：Vela 系统页误点「更新 NPU 到 v44」→ 触发 root 更新脚本/curl（92.79MB），立即 kill 1430103、未安装、版本未变，6 棵树与 `upscale/npu-install.log` 已还原；**该更新按键不要再点**。其余 Vela 项未重测，旧 PASS/FAIL 不重计。回 wave42g PID1432495。
- qa-dsh95（wave76，14:31–14:40）：S2-2 P05b Wine Cellar 5 项只读复核，**0 新 PASS，5 项仍 BLOCKED**（P05b.01/.02/.03/.04/.07）。只读 Dashboard / RequestState / UpdateState 正常、无权限弹窗、未发 Task；当前 HEAD `83f54e45` 的 `manager.rs:300` 仍固定 `WritePolicy::ReadOnly`，无经审查的 scoped_verified 写通道。下一步：独立审查非 RO 写通道 + 隔离夹具 + Wine/VDF 可回滚后再测。终检 48/48 checks true；回 wave42g PID1437366；DPU/LUT/enc35 0/0/0，VDF/userdata/saves/boot/prod/Sway 同 baseline。
- 以上仅追加实机证据与下一步，不改任何行的验收状态/通过率：**SSoT 724/845**（5 失败 / 108 受阻 / 8 未测，场景 79/118）。QA96 结果待回填。

## 2026-12-24 QA101–102 回填（0 新 PASS，SSoT 724/845）

- qa-dsh101（wave79，16:39–16:57）：S0-PICS **短窗 60s PASS**（+6.9s saved 21073，+61.08s 仍 21073、零写、guard=false）；**+360s 无 wipe/guard PASS**（+26.47s 19684 licenses→21467 apps，gap retry 30s 超时；16:42:09 `35 apps in 81.0 s (full refresh), complete=false` → guard 保旧 library/checkpoint，cache 字节不变）→ **full refresh 仍 incomplete/PARTIAL，不冒称 PASS**。+77.5s 真 uinput 启动 TUNIC（云冲突→跳过同步）→ +216.95s running_game 553420，无 Library still loading/launch_failure；43.4s 后 Unity/D3D11 自身 crash（非 launch failure），G11.01/.02 仍受阻。Wine Cellar 真 UI Dashboard 可达（5 项已装工具、「已允许本次打开期间的本机连接。」）；未发 Task/未写；P05b.01/.02/.03/.04/.07 仍 BLOCKED（0 新 PASS）。终检 57/57 all_ok；回 wave42g PID 1518807。
- qa-dsh102（wave79，17:03–17:20）：S2-3 P04a.02 真 uinput 到 Store→Android Apps→搜索框并唤起 OSK；**OSK 存活回归子证据 PASS**（t=1.124s/2.18s open=true；B 取消成功，A 重开 >1.05s 仍开）；**P04a.02 整体仍 BLOCKED**：uinput 物理打 `firefox` 输入框仍空，Enter 后仅显示拼音预编辑 g 1/2（候选 过/给/高/国）且 OSK 未关，无 query/结果/DOM 回读；源码线索 `web_input.frame()` 只吃 pad Press、不消费 `egui::Event::Text`。终检 39 checks/38 true、failed=[]、all_ok=true（唯一 false 为非门禁 observation）；回 wave42g PID 1531389。
- 以上仅追加实机证据与下一步，不改任何行的验收状态/通过率：**SSoT 724/845**（5 失败 / 108 受阻 / 8 未测，场景 79/118）。QA96–100 仍待回填。

## 2026-12-24 QA103–104 回填（0 新 PASS，SSoT 724/845）

- qa-dsh103（wave80，17:24–17:37）：TB-0c **PARTIAL / parity FAIL**。子证据 PASS：Home/Library/Settings 顶栏无瓦数/蓝牙/100%、扇形 Wi-Fi/active Xbox glyph；Home 首焦 Hero/TopGradient；Library 搜索占位、顶行 6/6 真竖版彩图。QAM 顶栏仍 4 格信号条、整体变暗、左下无菜单；QAM 左 blur luma 梯度 1.256/1.272 vs 官 0.202/0.218；Settings rail x449 vs 官 x384、首 4 行文字高 31/27/28/28 vs 23/20/21/19。0-mask：Home newsinfo 28.1864%、topbar 29.6254%、Library 21.0087%、QAM 5.9032%、Settings 5.9053%，全 >1 → 未通过。S0 60s 守库 PASS、60s 后真 uinput 启动 Megabonk 1.952s；full refresh `35 apps / 142.5s complete=false` → guard 保旧 21073；终检 42/42 all_ok，回 wave42g PID1542361。证据 `qa-evidence\qa-dsh103\SUMMARY.md`。
- qa-dsh104（wave81，17:47–17:56）：S0-PICS full **仍 FAIL/INCOMPLETE**：`52 apps / 70.4s complete=false`（batch `requested=21467 response_rows=44 failed_batches=0`；gap retry `missing_apps=21423 response_rows=17 failed_batches=0`；非超时/非 batch 失败，是按 ID 的 app-info 回包近全空）→ guard 保旧 library 21073、pics202 零持久写；重启后第二轮 `67 apps / 178.7s complete=false` 同 guard。N07.08 **仍 FAIL**：真 UI 选「Little Nightmares 补充包」仅「重试」chip，无费用确认/上架入口；17:55:22、17:55:54 均 `market fee rules rejected ... reason_code="wallet.assignment_unavailable"`（listing + market_home 均 NoKnownObject，script_tags 10/9），332442ad 不解决钱包对象缺失；未出售/未下单。因 PICS 未完成未启动游戏核验。终检 53/53 all_ok，回 wave42g PID1554822 Tab/Home。证据 `qa-evidence\qa-dsh104\SUMMARY.md`。
- 以上仅追加实机证据与下一步，不改任何行状态/通过率：**SSoT 724/845**（5 失败 / 108 受阻 / 8 未测，场景 79/118）。

## 2026-12-24 QA106 回填（0 新 PASS，SSoT 724/845）

- qa-dsh106（wave82，18:23–18:36）：TB-0c 同态重拍仍 **PARTIAL / parity FAIL**。QAM 左 blur luma 梯度 **1.2559/1.2719**（同 wave80；官 0.2019/0.2181）；顶栏仍 4 根信号条（非扇形）且无 Guide 菜单；Settings rail 三点边界 **x449 vs 官 x384**（pitch79.0 vs60.5、ink28 vs21、focus fill79 vs59、首行中心116.5 vs85.5）；0-mask Home newsinfo 28.1862%、topbar 29.6224%、Library 21.0119%、QAM 5.9037%、Settings 5.9052% 全 >1 → 0 新 PASS。**子证据 PASS**：OSK uinput 打 `firefox` 进输入框，随后独立 Enter 关 OSK 且 Store 搜索框值为 `firefox`，B 取消并把 `firefoxzzzz` 还原为 `firefox`；但页面仍 Android Apps 分类，无搜索结果/空态（未见 DOM 回读）→ **P04a.02 整体仍 BLOCKED，不升**。
- S0-PICS 60s **PASS（无 wipe）**：saved library 21073、guard 保 checkpoint、account/pics 同 S0；full refresh `21 apps in 36.1s (full refresh), complete=false` → 仍 incomplete/PARTIAL，不冒称 PASS。终检 **72/72 all_ok**，还原 wave42g PID1578110 Tab/Home；kernel 0/0/0/0、hostjs 不变、fast 42g/81/82。**以上仅追加子证，不改任何行状态：SSoT 724/845**（5 failed / 108 blocked / 8 untested，场景 79/118）。证据 `qa-evidence\qa-dsh106\SUMMARY.md`。

## 2026-12-24 QA107 回填（wave83；0 新 PASS，SSoT 724/845）

- qa-dsh107（wave83，18:45–18:57）：热切 `2be98299…` / 86,174,400B / 0755，runner rc0 → PID1585048；终检回 wave42g PID1590995 Tab/Home，`06-compare.json` 72/72 all_ok，kernel 0/0/0/0、VDF704/userdata4085/saves421/boot10/prod84/pics 全同 S0、hostjs 未变。**B1 `07637c93` Header>16 真机复现 BLOCKED**（现场最多仅 8 个 40hex hash 子目录，未遇 >16；源码删除截断+CI 4381 passed 为证）；PICS scalar 只读确认 `pics.json` schinese 258 apps、app730 `header_schinese.jpg`/`library_600x900_schinese.jpg`/`library_hero_schinese.jpg`/`logo_schinese.png` 与本地缓存实存（未做运行时选择归因）。
- **B4 `8a3e5606` 子证据**：Store OSK 切 EN/符号页显示数字/符号，选 7 可入框；Emoji 页多格真字形但 Smile/Think/Sad 等仍名称回退、无 tofu，未做 W82 同窗 A/B → 仅符号/数字页真机 PASS，Emoji 字体 fallback 部分观察，不升整项 PASS；中文候选未验。Store 输入 `firefox` 后独立物理 Enter 关闭 OSK 且搜索框值保留，5s 后仍 Android Apps 分类、无结果/空态（无 DOM 回读），B 可取消恢复原值；**P04a.02 仍 BLOCKED，不升**。S4-2 G11.01/.02 **仍 BLOCKED**（本轮未进真实游戏，未造 game-owned 字段，未用 Store 代替）。
- 以上仅追加实机证据，不改任何行状态：**SSoT 724/845**（5 failed / 108 blocked / 8 untested，场景 79/118）。证据 `qa-evidence\qa-dsh107\SUMMARY.md`。

## 2026-12-24 QA109–110 回填（wave84；0 新 SSoT PASS，SSoT 724/845）

- qa-dsh109（wave84，19:14–19:24）：热切 `6d2d3a4d…` / 83,815,288 B / 0755，CI 51571268924 @48fe185d → PID1603297；终检回 wave42g PID1606540 Tab/Home，`06-compare.json` **79/79 all_ok**；VDF704/userdata4085/saves421/boot10/prod84/hostjs 同，kernel 0/0/0/0。**TB-0c REGRESSION_REVIEW（无产品 PASS）**：QAM blur 真生效（crop (0,445,1240,835) **0.1446/0.1502%** vs wave82 1.2559/1.2719、官 0.2019/0.2181；左两窗约 0.14–0.16%，Hero r=0.934/0.960，顶栏扇形 WiFi、Guide「X 菜单」恢复），但 **|Δ|>0.05 vs 官图，严格窗 FAIL（虽大过门）**；downstream=not_observed。动态字形 PASS：PS5 pad→「PS 菜单」（提示 diff 4.394/6.013）、Xbox 360→X/A/B；Steam Deck pad 无响应未计。**Settings FAIL**：rail 边界 **x443/443/443**（w82 x449，官 x384±2）；pitch 79/76.5/78 vs 61.5/58.5/61，ink 31/27/28/28 vs 23/20/21/19，底行截断；trace user_scale1.3→css1.846→rail443.04。0-mask 全图 home28.2025/topbar29.602/library20.9262/QAM6.5517/settings5.795 均 >1%（官方 DPR/zoom 不同，仅历史对照）。FPS HC 开关与 C1 Decky/Embedded chrome 未测。
- qa-dsh110（wave84，19:36–19:44）：**C1 统一 chrome 真机子证据 PASS**：QAM other（Performance+Media）、QAM→Decky root、Embedded inventory 三页均为 search/bell/fan-WiFi/battery/clock/avatar 顶栏 + 底栏「X 菜单 / A 选择 / B 关闭/后退」，无旧 4 格/无 STEAM 胶囊；PS5 pad 帧底栏「X 选择 / O 关闭」动态切换。QAM blur 同 QA109（0.1446/0.1502 vs 官 0.2019/0.2181，严格窗 FAIL）；Embedded 社区/市场未找到安全入口，未测。终检回 wave42g PID1617206，`06-compare.json` **79/79 all_ok**，kernel 0/0/0/0，0 写入。0 新 SSoT PASS。
- 以上仅追加实机证据，不改任何行状态：**SSoT 724/845**（5 failed / 108 blocked / 8 untested，场景 79/118）。


## 2026-12-24 QA111–113 回填（wave85–86；0 新 SSoT PASS，SSoT 724/845）

- qa-dsh111（wave85，19:51–20:15）：热切 `9bb5a27a…` / 85,519,248 B / 0755（CI 51577508848 @48391945）→ PID1623395；S0-PICS 60s NO-WIPE **PASS**（21073 恒）；full refresh **INCOMPLETE**：`22 apps in 38.5 s complete=false`，`unexplained_previous=21051`，guard 保旧库 21073。**w85b confirm-focus FAIL/回归**：`manage/install.rs::retirement` 全宽行，初始「取消」id 0x84f7e835566559de；Right→0x6b7dfcf999d54da1、Left→0x3afff61e64672df5，均无高亮，confirm 不可达；未在 confirm 按 A，B 取消回 Gear→Home。误触「标记为私密」已同行逆操作+重启还原 `private:false`。终检回 wave42g PID1633735，`06-compare.json` **116/116 all_ok**；kernel 0/0/0/0。0 新 SSoT PASS。
- qa-dsh112（wave86，20:15:58–20:22:29）：热切 `1b878a2e…` / 83,618,704 B / 0755 → PID1639589（15.049s）；S0-PICS 60s NO-WIPE **PASS**（21073）；full refresh **INCOMPLETE**：`80 apps in 245.6 s complete=false`，`unexplained_previous=20993`（w85 21051，遥测改善），guard 保旧库 21073；S4-2 G11 **BLOCKED**（无 game-owned 字段）。终检回 wave42g PID1642312 Tab/Home，`06-compare.json` **218/218 all_ok**；kernel 0/0/0/0。0 新 SSoT PASS。
- qa-dsh113（wave86，20:29–20:36）：**QAM blur PASS** 0.1878/0.1911 vs 官 0.2019/0.2181（Δ −0.0141/−0.0270）+ Hero 保留 + 动态 glyph PASS；**Detail veil PASS（方向/反射）**：top MAE 10.0609→9.9141、y130–135 差 −3.6896→−2.2992、反射未退步（非像素等价）；**Settings 截图几何 PASS**：x=384/384/384、pitch 59.5/58.5/60.0、ink 23/22/21/21、下载/账号完整；但**首 INFO 残余 → Settings PARTIAL**：frame816 `rail_right_px=521.3338`/`view_settled=false`（稳定 frame827=384.8385）。终检回 wave42g PID1651334，`06-compare.json` **375/375 all_ok**；kernel 0/0/0/0。0 新 SSoT PASS。
- 以上仅追加实机证据，不改任何行状态：**SSoT 724/845**（5 failed / 108 blocked / 8 untested，场景 79/118）。


## 2026-12-24 QA-AGY002 回填（wave87b；+2 新 SSoT PASS：P09a.07 / P09a.09，SSoT 726/845）

- qa-agy002（aurora.wave87b `a73dfde9…`，22:10–22:47，证据 `D:\Aurora-Tools\qa-evidence\qa-agy002\`）：热切 `aurora.wave87b`（PID 1703592，Sway PID 61791 未变），终检 100% 还原回归 `aurora.wave42g`（PID 1726742，Tab/Home），`raw/05-final-audit.json` **`all_redlines_ok=true`**（kernel DPU/LUT/enc35 = 0/0/0/0，VDF 704 / userdata 4085 / saves 421 / boot 10 / app.ron / loader / host.js / upscale 675 全一致，compat 5 工具不变，`/run/vela-npu/power/` 空）。
- **`P09a.07` 升级通过**：Sora `3447040`（《空之轨迹 the 1st》）真启动无 `launch_failure`（`screen=Game`）；原装 Vela「低延迟」（精确模式）手柄切换写回读回 `live/3447040.json` `npuexact: 1->0->1`（`model="fsr4fast", npu=2, fastgrid=810`）。
- **`P09a.09` 升级通过**：TUNIC `553420` 经原装 Vela 启用 CuNNy + FG 2×，以 15 词 `launch_set` 真启动无 `launch_failure`；`/tmp/vela-live/npufg-553420.status.json` `state="active", fused=1, mult=2`（1920×1080），`/run/vela-npu/diag/status.json` `loaded_graphs=["rife415_lite_288x160_pyr_gs16_b23"], active_clients=1, total_jobs 25975->25976, total_errors=0`。
- **维持原状态项（绝不虚升）**：`P09b.07`（点击 Vela 0.32.1「更新」后 8s 停在「正在校验下载…」无确认/取消框，维持失败）、`P05b.03/.04`（定位 `local_bridge/protocol.rs:158` `project_release` 裁剪 `release.assets` 致 Wine Cask 丢弃安装任务，维持受阻）、`N07.08`（`http_status=200, shape=NoKnownObject, reason_code=wallet.assignment_unavailable`，维持失败）；另复验 OSK 彩色 Emoji（`N04.08`）与 NPU Power/Vela 功耗档切换（`P07.04` / `P09b.03`）。
- 本轮 SSoT 正式推进：**724/845 → 726/845（85.9%）**（5 failed / 108 blocked / 6 untested，完整场景保持 79/118）。


## 2026-12-24 QA-AGY003 回填（wave88；+1 新 SSoT PASS：P01a.03，SSoT 727/845）

- qa-agy003（aurora.wave88 `41e89e29…`，22:57–22:59，证据 `D:\Aurora-Tools\qa-evidence\qa-agy003\`）：热切 `aurora.wave88`（PID `1730959`，Sway PID `61791` 未变，`keys_sent=111`），终检 100% 还原回归 `aurora.wave42g`（PID `1732107`，Tab/Home），`report.json` `redline.all_ok=true`（kernel DPU/LUT/enc35 = 0/0/0/0，VDF 704 / userdata 4085 / saves 421 / boot 10 / prod 84 / host.js / loader / TUNIC acf / real Clash·Store·Emu·user_dirs 全一致，`agy_test_leftovers=[]`）。
- **Wave 88 回归真机验证（2 项代码修复 PASS + 6 页 1080p 扫拍完成）**：
  - `confirm-focus`（`aa47be31`/`9f29ba41`）**真机行为 PASS**：TUNIC `553420` `GameManage` 卸载确认页初始聚焦「取消」（`0x84f7e835566559de`，白高亮 `y315..409`），Right/Left 零逃逸；Down 稳定切至确认行「注销此副本并保留文件」（`0xee55f0f8252d7373`，高亮 `y421..515`，`shots/confirm-06-after-down.png` 核实），Right/Left 零逃逸；Up 返回「取消」，B 安全退回齿轮菜单，`zero_mutation_in_place=true`（脚本因确认行 `focused_label=null` 误报 FAIL，人工核图确认 PASS）。
  - `Settings` 首帧遥测（`2261ee09`/`88c32fb3`）**真机 PASS**：`logs/wave88-host-journal.txt` 实证转场帧 `1596..1602` 仅打 `settings_launcher_rail_motion`（0 条 unsettled geometry INFO），首条 `tb0c_launcher_gates scope="settings"` 与 `settings_launcher_rail_geometry` 均于 `frame=1606` `view_settled=true` 发射且 **`rail_right_px=384.43` / `rail_width_px=384.0` / `reference_frame_candidate=true`**（脚本因 ANSI 转义与 `y735` 命中右卡边误报 FAIL，人工核日志与 `shots/settings.png` 确认 PASS）。
  - 6 页 1080p 扫拍（`home`/`qam`/`left-menu`/`left-menu-settings`/`library`/`detail`/`settings`）全部原生 `1920×1080`；确认 Left Menu 顶栏 4 格信号+无右侧模糊与 5 页单一 `1.42×` 标尺仍待 Wave 89 收口。
- **`P01a.03` 升级通过（+1）**：原装 QAM→Decky→Decky Clash ARM64 0 弹窗只读实屏读通全部真实配置项（`30/31-clash-panel-*.png`，零凭据泄露、`real_clash_unchanged=true`）。
- **严守 0 虚升维持原态**：`P01a.02`（未做宿主机真实 `mihomo` 进程对照）、`P01a.04`（底缘仅见上传速率未完整截连接态）、`P01a.05–.07` 与 `P01b.01–.07/.09/.10`（`loopback_checks` 仅脚本自测 HTTP mock，未走 Aurora 或 Decky Clash 插件代码）、`P03a.03–.08` 与 `P03b.01–.05`（实机 QAM UI 4s 内仍停在「加载中」，仅隔离 Python 沙盒后端 11/11 通过且清零，不冒充 UI PASS）。
- 本轮 SSoT 正式推进：**726/845 → 727/845（86.0%）**（5 failed / 107 blocked / 6 untested，完整场景保持 79/118）。


## 2026-12-24 QA-AGY004 回填（wave88；+2 新 SSoT PASS：P10.01 / P10.03，SSoT 729/845）

- qa-agy004（aurora.wave88 `41e89e29…`，23:08–23:10，证据 `D:\Aurora-Tools\qa-evidence\qa-agy004\`）：热切 `aurora.wave88`（PID `1736231`，Sway PID `61791` `libwlroots-0.20.so` 未变，`keys_sent=56`），终检 100% 还原回归 `aurora.wave42g`（PID `1737483`，Tab/Home），`report.json` `redline.all_ok=true`（kernel DPU/LUT/enc35 = 0/0/0/0，VDF 704 / userdata 4085 / saves 421 / boot 10 / prod 84 / app.ron / localconfig / 7 棵配置树全一致，`/run/vela-npu/power/` 0 写入，sshd 全程在线）。
- **`P10.01` 升级通过（+1）**：多插件共存态下由 `aurora.wave88` 真启 TUNIC（`553420`，`p10-p1001-game-a-running.png`），`/proc/{1736390,1736470,1736492}/environ` 完整继承 `SteamAppId=553420` + 13 个 `VELA_NPUSR_*`/`VELA_NPUFG_*`，`single_injection_ok=true, framegen_conflict=false`，干净退游。
- **`P10.03` 升级通过（+1）**：TUNIC 退游后同活会话切换真启 Megabonk（`3405340`，`p10-p1003-game-b-running.png`），`/proc/{1736647,1736727,1736749}/environ` 仅含 `SteamAppId=3405340`（`zero_stale_game_a_bleed=true`），干净退游；同期复验原已 PASS 的 **`P10.04`**（包装器单次注入）。
- **严守 0 虚升维持原态**：
  - `P10.02`（受阻）：脚本直接经 `/usr/libexec/armada/armada-game-launch` 拉起 `agy-test-nonsteam.sh`（PID `1736592`），未由 Aurora 非 Steam 快捷方式入口实启（`p10-02-library-nonsteam.png` 停在「收藏夹 40」）；`P10.08`（受阻）：`p10-04-qam-decky-coexistence.png` 复验 3 条实机共存横幅，但未测冲突启动交用户决定流程；
  - `L08.11` / `L11.08` / `G01c.06`（受阻）：`scoped_loopback_fault` 仅 Python 脚本自测 `127.0.0.1` HTTP 断连沙盒（未走真实 Aurora 下载/工坊/云客户端），不计产品 PASS；
  - `W05.05`（受阻，软件基线 `state p50=30.363ms / next_vblank p50=36.248ms`，缺 ≥240fps 外部相机）、`W09.01`（受阻，活 Sway `61791` 1201 帧 `mean=8.328ms / p99=8.373ms / drop=0.00%`, `sway 0.1% CPU`，缺同负载 KWin 对照）、`W09.04`（受阻，电池 Full 100% 缺放电态/独立功耗计）均补记基线并转《主人真手点检表》物理候选。
- **附记发现**：`emulation-15s-probe.png` 实证 `Armada Emulation` 在 `aurora.wave88` 等待 ~14s 后可完整加载真实主菜单（`模拟器` / `前端` / `工具` / `Updates (2)`），解除 `qa-agy003` 4s 卡加载疑点。
- 本轮 SSoT 正式推进：**727/845 → 729/845（86.3%）**（5 failed / 105 blocked / 6 untested，完整场景保持 79/118）。


## 2026-12-24 QA-AGY005 回填（wave88；+5 新 SSoT PASS：P01a.02/.04 + P03a.03/.06/.07，SSoT 734/845）

- qa-agy005（aurora.wave88 `41e89e29…`，23:16–23:23，证据 `D:\Aurora-Tools\qa-evidence\qa-agy005\`）：全程 100% 真实 Aurora QAM 插件 UI 实操验证，终检回归 `aurora.wave42g`（PID `1747102`，Tab/Home），`raw/restore_and_bug.json` 全红线通过（Sway PID `61791` 未变，`kernel_delta=0/0/0/0`，`app_ron_match_s0=true`, `localconfig_match_s0=true`, `shortcuts_match_s0=true`，VDF 704 / userdata 4085 / saves 421 / boot 10 全零变动，`apps_match=true`, `desktop_match=true`, `melonds_cfg_gone=true`）。
- **Decky Clash ARM64 升级通过（+2）**：
  - **`P01a.02` 升级通过**：原装面板 `a01-clash-top.png` / `a02-clash-step4.png` 显示「Mihomo 正在运行」、内存 `41.8 MB`、出站模式「规则」，与宿主机真实进程 `PID 2291` / **`Mihomo Meta v1.19.31`** 独立对照一致；
  - **`P01a.04` 升级通过**：原装面板「状态」区由 `加载中` 实时刷新出 `上传 11.3 KB/s (67.7 MB)`、`下载 1006 KB/s (3.6 GB)`、`内存 41.8 MB`（`a02-clash-step4.png`），零凭据泄露。
- **Armada Emulation 升级通过（+3）**：
  - **`P03a.06` 升级通过**：原装 QAM 对 `melonDS` 发起真实下载进行中（`b06-melonds-downloading.png`）打开菜单点击「取消」（`b07-melonds-cancel-menu.png`）干净中止回未装态（`b08-melonds-after-cancel.png`）；
  - **`P03a.03` 升级通过**：再次经原装 QAM 完成 `melonDS` 下载与安装（`b09` → `b10-melonds-installed.png`「melonDS · 已安装」✓、`b11-melonds-installed-menu.png`「已安装（drm-leasing 9月5日）」），实盘落盘 `melonDS.AppImage` `34,626,056 B`；
  - **`P03a.07` 升级通过**：经原装已安装菜单点击「卸载」干净移除 `melonDS.AppImage` 与配置/桌面项（`b18-melonds-uninstalled.png`、`apps_match/desktop_match/melonds_cfg_gone=true`）。
- **严守 0 虚升维持原态与实锤根因 Bug**：
  - `P01a.05`（受阻，已验模式切换 `规则→全局→规则` 但未切隔离订阅）、`P01a.06`（受阻，点击 `yacd` 按钮触发 Toast「Aurora 暂不支持」— `NavigateToExternalWeb` 尚未支持，`a07b-clash-yacd-btn-clicked.png`）；
  - `P03a.04/.05/.08`（受阻，未执行实机替换/更新，`b12` 误触首项「添加到 Steam」未成重置实证）；
  - `P03b.01/.02/.03`（受阻）与 `P03b.04/.05`（未测）：实机点击「添加到 Steam」（`b12`/`b17`）**实锤产品 Bug**：`Armada Emulation · TypeError: Invalid shortcut launch options`，根因锁定 **`host.js` `br()/aE(e)` 硬拒 `%command%`**，待修复后即可解锁 `P03b`/`P04b`。
- 本轮 SSoT 正式推进：**729/845 → 734/845（86.9%）**（5 failed / 100 blocked / 6 untested，完整场景保持 79/118）。


## 2026-12-25 QA-AGY007 回填（wave88；+3 新 SSoT PASS：P10.02 / P10.08 / P03a.08，P10 9/9 全通，SSoT 737/845）

- qa-agy007（aurora.wave88 `41e89e29…`，2026-12-24 23:51–2026-12-25 00:09，证据 `D:\Aurora-Tools\qa-evidence\qa-agy007\`）：全程 100% 真实 Aurora UI 手柄实操验证，终检回归 `aurora.wave42g`（PID `1784971`，Tab/Home），`raw/mod_c2_report.json` 全红线通过（Sway PID `61791` 未变，`kernel_after=0/0/0/0`，`shortcuts_match=true`, `localconfig_match=true`, `app_ron_match=true`，VDF 704 / userdata 4085 / saves 421 / boot 10 零变动，`tmp_pct=8%`）。
- **跨插件 `P10` 升级通过（+2，达 9/9 全通过，`S2-6` 闭环 ✅）**：
  - **`P10.02` 升级通过**：`Library -> 非 STEAM 18`（`shots/a02e-nonsteam-card-focused.png` / `a03-nonsteam-running.png`）由 `aurora.wave88`（PID `1772537`）实启 `000-agy-test-nonsteam`（PID `1772932`），完整保留 argv / env / `FEX_APP_CONFIG` / `armada-game-launch` 包装（`args_ok=true, env_ok=true`）并退净还原；
  - **`P10.08` 升级通过**：TUNIC（`553420`）构造 LSFG+VELA 冲突启动触发 `modal="launch_failure"`（`shots/a04-p1008-conflict-dialog.png`，`tunic_spawned=false`），零静默覆盖插件配置（`upscale/lsfg_set/lsfg_cfg/app_config_unchanged=true`），按 B 取消干净关闭（`a05-p1008-after-b-cancel.png`）。
- **Armada Emulation `P03a` 升级通过（+1，达 6/8）**：
  - **`P03a.08` 升级通过**：原装 QAM 实机安装 `melonDS`（`b01a..b01c`）→ 修改 `melonDS.toml`（`28c42e54…` → `45c5c285…`）→ 聚焦点「重置配置」（`b02`/`b03`）实盘验证 SHA 还原至 `28c42e54…`（`reset_restored_orig=true`）且 `.bak` 匹配改后值 `45c5c285…` → 原装 UI 卸载还原（`b04a`/`b04b`）。
- **Armada Store `P04a` 复验与严守 0 虚升**：
  - `P04a.01` 原已通过（`c01..c03` 复验主菜单 5 大分类、Applications 详情与 Android Apps 页面加载正常）；
  - `P04a.02`（受阻）：`c04-store-osk-typed.png` → `c05-store-after-enter.png` 复核 OSK Enter 未触发真实搜索提交阻断；
  - `P04a.03`（受阻）：`c06a..c06d2` 验证 `c6c0d168` APK 文件选择器可打开并回调 `import_android`（非真实独立 APK 样本返回 `Choose a valid standalone APK`），未导入真实 APK，维持受阻。
- 本轮 SSoT 正式推进：**734/845 → 737/845（87.2%）**（5 failed / 97 blocked / 6 untested，完整场景保持 79/118）。


## 2026-12-25 QA-AGY016 回填（wave92；独立审计零虚升 +2 新 SSoT PASS：P05b.03 / P05b.04，SSoT 747/845）

- qa-agy016（aurora.wave92 PID `1963946` / `1968072`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy016\`，独立审计 `D:\Aurora-Tools\waves\ssot-agy016-verified.md`）：全 6 份归档红线通过（活 Sway PID `61791` 未变，`dpu_delta=0/0/0/0`，VDF 704 / userdata 4085 / saves 421 / boot 10 / prod 84 零失配，还原回归 `aurora.wave42g`）。
- **Wine Cellar `P05b` 升级通过（+2）**：
  - **`P05b.03` 升级通过**：原装 UI 点击安装 Luxtorpeda `v76.2.0` 突破历史 17% RateGate 断连（`rategate_protocol_errors=0`），实屏进过 ~50% 后移入 `Installed` 区并弹 `Installation Completed: v76.2.0` Toast，磁盘落盘 `Luxtorpedav76.2.0/compatibilitytool.vdf`；
  - **`P05b.04` 升级通过**：`p05b04_v2.tgz` 经原装 `Manage -> Luxtorpeda -> Uninstall` 真实 uinput `BTN_SOUTH` 卸载（零 `rmtree` 旁路），独立回读精确还原 5 项原装工具且零误伤在用工具、零错误横幅（附注 0ms 截屏早于 WebView `UpdateState` 重绘及 Run 1 `Dashboard` 超限横幅观察项）。
- **严守 0 虚升驳回维持原态（6 项）**：`P04a.05/.06`、`P03a.04/.05`（仅只读主菜单未执行替换/更新）、`P06b.03/.04`（`553420` 触发 `Conflicting frame-generation or launch wrappers` 冲突弹窗、0 游戏进程且未验 `/proc/<pid>/environ` `TU_DEBUG`）；同期实证 Decky `bridge.py` 8ms 峰值突破 120Hz（Wine Cellar `120.486 FPS` / Armada Control `109.569 FPS`）。
- 本轮 SSoT 正式推进：**745/845 → 747/845（88.4%）**（3 failed / 90 blocked / 5 untested，完整场景保持 79/118）。


## 2026-12-25 QA-AGY018 回填（wave92；独立审计零虚升 +1 新 SSoT PASS：P01a.06，SSoT 748/845）

- qa-agy018（aurora.wave92 PID `1998084` / `2003585`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy018\`，独立审计 `D:\Aurora-Tools\waves\ssot-agy018-verified.md`）：全部红线通过（活 Sway PID `61791` 未变，`dpu_delta=0/0/0/0`，VDF 704 / userdata 4085 / saves 421 / boot 10 / prod 84 零失配，还原回归 `aurora.wave42g`）。
- **Decky Clash ARM64 `P01a` 升级通过（+1）**：
  - **`P01a.06` 升级通过**：原装 QAM 点击 `管理面板 / yacd` 内嵌拉起 loopback `bwrap` 沙箱（零外部浏览器/不支持 Toast），`03-p01a06-yacd-overview.png` 实屏渲染原生手柄顶栏与实时流量曲线，`03c-p01a06-yacd-interactive.png` 手柄交互零崩溃且读数推进，`04-p01a06-after-b-qam.png` 单按 `B` 销毁沙箱并回到 QAM 保活焦点；真实 Clash 订阅/配置 SHA 精确不变且零凭据泄露。
- **严守 0 虚升驳回维持原态（6 项）**：`P05b.01`、`P05b.02`、`P05b.07`、`P08.02`、`P09b.06`、`P09b.08` 维持受阻（`part3` 均为 `PARTIAL`，未闭环真实详情页 / Decky WS 取消隐藏 / `loader/manage.rs` 管理界面）。
- 本轮 SSoT 正式推进：**747/845 → 748/845（88.5%）**（3 failed / 89 blocked / 5 untested，完整场景保持 79/118）。


## 2026-12-25 QA-AGY020 回填（wave92；独立审计零虚升 +2 新 SSoT PASS：P01b.01 / P01b.09，SSoT 750/845）

- qa-agy020-clash（aurora.wave92 Run 1 PID `2065032` / Run 2 PID `2067563`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy020-clash\`，独立审计 `D:\Aurora-Tools\waves\ssot-agy020-verified.md`）：Run 1 `redline.all_ok=true`；Run 2 `webdav/report.json` `redline.all_ok=false` 唯一失败项为 `hostjs_same=false`（对照 `w94-DEPLOY-RECEIPT.md` 确证系 `07:30:22–07:31:48` 并发 Wave 94 原子部署更新 `.aurora-qa-fast/.../libexec/decky/host.js`，晚于 `07:29` `P01b.09` 全 4 步完成，其余 16/16 项设备/生产/Clash/清单/内核/还原红线全部通过）。
- **Decky Clash ARM64 `P01b` 升级通过（+2）**：
  - **`P01b.01` 升级通过**：原装 UI + 真 OSK 双样本导入 `agy-test-sub-1` / `agy-test-sub-2`（`server_hits=2`），独立落盘回读一致并经真插件 `remove_subscription` RPC 洁净清理，真实订阅/配置 SHA 精确不变；
  - **`P01b.09` 升级通过**：原装 `备份` 页实证非法 URL `ftp://` 拒收（0 请求）、隔离本地 WebDAV `PROPFIND → 207` 测试成功与 `PUT → 201` 上传 `144,764 B` 合法 ZIP，密码掩码 `• • •` 零泄露。
- **严守 0 虚升驳回维持原态（8 项）**：`P01a.05`、`P01b.02`、`P01b.03`、`P01b.04`、`P01b.05`、`P01b.06`、`P01b.10` 维持受阻，`P01b.07` 维持未测；附记 `shots/03-clash-switch-sub1.png` 存在脱敏缺口（露 3 条本地订阅名，零 URL/凭据，严禁外发）。
- 本轮 SSoT 正式推进：**748/845 → 750/845（88.8%）**（3 failed / 87 blocked / 5 untested，完整场景保持 79/118）。


## 2026-12-25 QA-AGY023 回填（wave95；独立审计零虚升 +3 新 SSoT PASS：N07.08 / P06b.03 / P06b.04，SSoT 753/845）

- qa-agy023（aurora.wave95 SHA `398075a1…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy023\{perf,n0708,p06b,g11_s43}\`，独立审计 `D:\Aurora-Tools\waves\ssot-agy023-verified.md`）：各阶段全量红线通过（`redline.all_ok=true`，活 Sway PID `61791` 未变，DPU `0/0/0/0`，VDF 704 / userdata 4085 / saves 421 / boot 10 零改动，终态均还原 `aurora.wave42g`）。
- **商店社区 `N07` 达成 10/10 全通（+1；完整场景 79/118 → 80/118）**：
  - **`N07.08` 升级通过（失败 → 通过，终结全表最后 1 条可自动化 `失败` 项）**：真实 Steam 会话与钱包规则验通（`validation_code="wallet.validated"`、`parsed_fee_events=2`、`has_wallet_assignment_unavailable=false`），两件真实可售物品精确算费并解锁「上架出售」，真手柄实开 SteamOS D01 费用确认预览弹窗并洁净 `B` 取消，零挂单提交（透明附注：`Embedded` 库存页 `focused_label=null` 致脚本假阴性，空白定价入口打开弹窗时占位符为 `—`）；
- **插件跨插件生效 `P06b` 升级通过（+2）**：
  - **`P06b.03` / `P06b.04` 升级通过**：`Megabonk`（`3405340`）真 UI 分别切换 Turnip `SYSMEM` / `GMEM` 并落盘 `/etc/armada/game-tweaks.json`，实启 `Megabonk.exe`（PID `2104856` / `2105527`）全进程树 **15/15 进程** `/proc/<pid>/environ` 精确验出 `TU_DEBUG=sysmem` / `TU_DEBUG=gmem` 且 0 `noubwc`，测后 UI 还原「自动」且 `/etc/armada/game-tweaks.json` 逐字节 SHA 精确还原；
- **工程性能门禁同步验证（不改 845 项计数）**：`W95-A6` Armada Control 120Hz 实机峰值 `120.506 FPS`（稳态均 `120.496 FPS`、`p95=8.581–8.647 ms`、0 `ProtocolError`、0 空白帧），主面板空闲 `0.953–1.957 FPS`，设置页稳态空闲 `0.949–0.976 FPS`。
- **严守 0 虚升驳回维持原态（5 项）**：`G11.01`、`G11.02`（`tModLoader 1281930` 未安装）及 `S4-3` 三项 `L08.11`、`L11.08`、`G01c.06`（`dropped_count=0`、未注入真实断连恢复）均维持受阻。
- 本轮 SSoT 正式推进：**750/845 → 753/845（89.1%）**（2 failed / 85 blocked / 5 untested，完整场景 **79/118 → 80/118，67.8%**）。

## 2026-12-25 QA-AGY027 回填（wave96；零虚升核验 +2 新 SSoT PASS：P01a.05 / P01b.10，SSoT 755/845）

- qa-agy027（aurora.wave96 SHA `e2c4670b…` + `host.js` `d63aaffe…` + `bridge.py` `3aa2d0f9…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy027\{clash,clash-webdav,g11}\`，核验报告 `D:\Aurora-Tools\waves\ssot-agy027-verified.md`）：全部阶段红线全绿（`redline.all_ok=true`，活 Sway PID `61791` 未变，`DSI-1=120.0Hz`，DPU/LUT/enc35 `0/0/0/0`，VDF 704 / userdata 4085 / saves 421 / boot 10 零改动，Clash 真实配置/订阅/Geo SHA 精确不变且 `agy-test-*` 清零，终态还原 `aurora.wave42g` `Tab/Home`）。
- **Decky Clash ARM64 升级通过（+2）**：
  - **`P01a.05` 升级通过**：原装 UI 导入本地隔离订阅 `agy-test-sub-1` / `agy-test-sub-2` 并在根面板订阅下拉双向实切生效且落盘回读确证（`switched_sub1=true`、`switched_sub2=true`、`running_config_exists=true`、`mihomo_alive=true`），截图 `qam_sub_row` 严密脱敏，测后 RPC 清理清零；
  - **`P01b.10` 升级通过**：原装 `备份` 页本地 WebDAV 全链路实拍通过，依次验出损坏包拒收（`Downloaded file is not a zip archive`）、ZipSlip 越权拒收（`Unsafe path in backup: ../agy-test-escape.txt`）及真实弹窗确认完整恢复（`恢复完成`），零凭据泄露。
- **严守 0 虚升驳回维持原态**：`P01b.02–.06`（`P01b.05` 触达 fail-closed `RealSubTouchBlocked` 保护性中止，0 真实订阅触碰）、`P01b.07`（`更新` 页未点中 `重新安装`）与 `G11.01/.02`（隔离窗口内 `Guide+X` 未呼出 OSK）均维持原态；另附 `QA-AGY025`（`ssot-agy025-verified.md`）与 `QA-AGY026` 均严格保持 0 虚升。
- 本轮 SSoT 正式推进：**753/845 → 755/845（89.3%）**（2 failed / 83 blocked / 5 untested，完整场景保持 **80/118，67.8%**）。

## 2026-12-25 QA-AGY028 / QA-AGY030 / QA-AGY031 回填（wave96；零虚升核验 +7 新 SSoT PASS：P03a.04 / P04a.05–.06 / P03b.01–.03 / P01b.07，SSoT 762/845，P04a 8/8 → 81/118 场景）

- **qa-agy028**（aurora.wave96 `e2c4670b…` + `host.js` `d63aaffe…` + `bridge.py` `3aa2d0f9…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy028\p03a_p04a\agy-qa-p03p04-20261225-092426\`，独立核验 `ssot-agy028-verified.md`，`redline.all_ok=true`）：
  - **`P03a.04` 升级通过**：隔离 `Azahar` 4096 B 桩经原装 UI `卸载 → 安装` 替换为 `84,838,974 B` 正品二进制（`sha_changed=true`），测后经 UI 卸载洁净移除，`melonDS` 零触碰；
  - **`P04a.05` / `P04a.06` 升级通过（达成 `P04a` 8/8 全通，完整场景 80/118 → 81/118）**：`P04a.05` 实证 `v1 → v2` 同 ID 就地替换（0 重复）与坏包拒收保留有效单条；`P04a.06` 实证 `Updates4` `Check for Updates → Update All (4) → Cancel All` 洁净中止与 UI 卸载残留 Turnip 桩；
  - **`P03a.05` 严守 0 虚升维持受阻**：已验证 `Updates2` `Check for Updates` 与 `Update All (2) → Cancel All`，但未在 `state.json` 写入旧版本戳完成隔离更新写盘。
- **qa-agy030**（aurora.wave96 `e2c4670b` PID `2158498`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy030\agy-qa-030\`，独立核验 `ssot-agy030-verified.md`，`redline.all_ok=true`）：
  - **`P03b.01` / `P03b.02` / `P03b.03` 升级通过（+3）**：原装 UI 安装 `Azahar` 经真实 `host.js` `AddShortcut` 落盘 `decky-shortcuts/*.json` 投影入 `非 STEAM 23`（Steam `shortcuts.vdf` 零改动），`BTN_SOUTH` 实启 `Azahar-Enhanced.AppImage` 全屏 1080p Vulkan UI 并洁净退回，最后经原装 UI `从 Steam 移除` + `卸载` 精确还原 `非 STEAM 22` 与 `decky-shortcuts/*.json` S0 SHA。
- **qa-agy031**（aurora.wave96 `e2c4670b` PID `2162103`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy031\{clash,s43}\`，独立核验 `ssot-agy031-verified.md`，`redline.all_ok=true`）：
  - **`P01b.07` 升级通过（未测 → 通过，+1）**：原装 `更新 → 杂项 → Geo 文件 → 重新安装` 实盘下载替换全部 5 份 Geo 数据库（合并摘要 `3aa1f926bcc2… → 0b2a554dc55b…`）并精确还原 S0；`P01b.02–.06`、`L08.11`、`G01c.06`、`L11.08` 严守 0 虚升维持受阻。
- 本轮 SSoT 正式推进：**755/845 → 762/845（90.2%）**（2 failed / 77 blocked / 4 untested，完整场景 **80/118 → 81/118，68.6%**）。

## 2026-12-25 QA-AGY037 / QA-AGY038 / QA-AGY040 回填（wave99；零虚升核验 +4 新 SSoT PASS：P02b.05 / P01b.05 / P06b.05–.06，SSoT 766/845，P06b 6/6 → 82/118 场景）

- **qa-agy037**（aurora.wave99 `411e1ad6…` + `host.js` `b9a3a963…` + `bridge.py` `3aa2d0f9…`，独立核验 `ssot-agy037-verified.md`，全 4 阶段 `redline.all_ok=true`）：
  - **`P02b.05` 升级通过（+1）**：实屏打开 `Armada Control` `PanelCalibrationModal`（`120.07 Hz`，0 不可用提示），QAM 性能页实切 `60 Hz → 120 Hz` 并独立核验 `DSI-1` `120000 → 60000 → 120000 mHz` 与 `panel_refresh.json` SHA `2d7fc4b1…` 精确还原；
  - **严守 0 虚升维持原态**：`P08.02`、`P05b.01/.02/.07` 与 `P09b.06/.08`（捕获实机 `homebrew/plugins/` 权限缺陷）均维持原态。
- **qa-agy038**（aurora.wave99 `411e1ad6…` + RE-5 `host.js` `b9a3a963…` + `bridge.py` `3aa2d0f9…`，独立核验 `ssot-agy038-verified.md`，红线全绿）：
  - **`P01b.05` 升级通过（+1）**：RE-5 `serde_json preserve_order` + `focus.js` 行级 SpatialNav/`qaLabel` 首次实机验通，四步聚焦/点击精确锁定 `focused_label="agy-test-sub-1 · 更新"`（0 真实用户订阅触碰），实证 v2 更新成功及 HTTP 500 降级保留 v2；`P01b.02/.03/.04/.06`、`P03b.04`、`P04b.05`、`L08.11`、`G01c.06` 严守 0 虚升维持原态。
- **qa-agy040**（aurora.wave99 `411e1ad6…` + `host.js` `b9a3a963…` + `bridge.py` `3aa2d0f9…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy040\p02b05\shots\`，独立核验 `ssot-agy040-verified.md`，红线全绿）：
  - **`P06b.05` / `P06b.06` 升级通过（+2；达成 `P06b` 6/6 全通，完整场景 81/118 → 82/118）**：QAM 性能页切换 `60 Hz`（`DSI-1 = 60000 mHz`）后于原装 `LSFG-VK + SGSR` 点击 `刷新实测频率` 实屏实时更新为 `60.05 Hz`；恢复 `120 Hz`（`DSI-1 = 120000 mHz`、`panel_refresh.json` S0 SHA 还原）后再次点击 `刷新实测频率` 恢复 `120.08 Hz` 且全部 S0 LSFG 配置还原一致；`P08.02`、`P03b.04`、`P04b.05`、`P01b.02/.03/.04/.06` 维持原态。
- 本轮 SSoT 正式推进：**762/845 → 766/845（90.7%）**（2 failed / 73 blocked / 4 untested，完整场景 **81/118 → 82/118，69.5%**）。

## 2026-12-25 QA-AGY042 / QA-AGY043 回填（wave99；零虚升核验 +2 新 SSoT PASS：P08.02 / P01b.03，SSoT 768/845，P08 8/8 → 83/118 场景）

- **qa-agy042**（aurora.wave99 `411e1ad6…`，`qa_agy018` `c49ca627…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy042\p0802\shots\`，独立核验 `ssot-agy042-verified.md`，全 3 阶段 `redline_all_ok=true`）：
  - **`P08.02` 升级通过（+1；达成 `P08` 8/8 全通，完整场景 82/118 → 83/118）**：目检实证类别筛选不同子集（`3 → 1 → 2 → 3`）、最少游戏数降零还原（`p0802-min-09.png` `最少游戏数 3902` → `显示 0/3` → `3/3`）及隐藏已有收藏夹切换（`p0802-dup-off.png` `显示 3/3` → `p0802-dup-on.png` `显示 2/3` → 恢复 `3/3`），`readonly_zero_shelf_write=True`、`local-collections` 与 `loader.json`（`5bceaa98…`）精确 S0 还原；
  - **严守 0 虚升维持原态**：`L08.11`、`G01c.06`、`L11.08`、`G11.01` 均维持原态。
- **qa-agy043**（aurora.wave99 `411e1ad6…` + RE-5 `host.js` `b9a3a963…`，`qa_agy009` `7942ed20…`，独立核验 `ssot-agy043-verified.md`，红线全绿）：
  - **`P01b.03` 升级通过（+1）**：原装管理页焦点链 `agy-test-sub-1 · #2` → `guarded_detached_portal` `复制` 实盘生成 `agy-test-sub-1_0`（`P01b03_duplicate.ok=true`、`agy_order=["agy-test-sub-1", "agy-test-sub-2", "agy-test-sub-1_0"]`，脱敏截图 `09-clash-after-duplicate.png` 人工目检核验），0 真实用户订阅触碰，测后 `synthetic_purged=true`、`agy_subs_leftovers=[]` 精确还原。
- 本轮 SSoT 正式推进：**766/845 → 768/845（90.9%）**（2 failed / 71 blocked / 4 untested，完整场景 **82/118 → 83/118，70.3%**）。

## 2026-12-25 QA-AGY045 回填（wave99；零虚升核验 +2 新 SSoT PASS：P01b.02 / P01b.04，SSoT 770/845，83/118 场景）

- **QA-AGY045**（`aurora.wave99` `411e1ad6…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy045\clash\report.json` + `10-clash-edit-modal.png` / `11-clash-after-edit.png` / `12-clash-reorder-mode.png` / `13-clash-after-reorder.png` 四图人工目检，独立核验 `ssot-agy045-verified.md`，`all_ok=true`）：
  - **`P01b.02` 升级通过（+1）**：受保护上下文菜单打开隔离订阅 `agy-test-sub-1`（`row 7`）编辑弹窗（`10-clash-edit-modal.png`）并经原生 OSK 改名保存（`11-clash-after-edit.png`），磁盘 `agy_order` 更新为 `['agy-test-sub-2', 'agy-test-sub-1_0', 'agy-test-sub-1-ed']`，`normal_mode_verified=true`、`real_subs_unchanged=true`；
  - **`P01b.04` 升级通过（+1）**：进入真实 `快速编辑` 排序模式（`12-clash-reorder-mode.png`）完成 `agy-test-sub-2` 与 `agy-test-sub-1_0` 实盘互换并洁净退出（`13-clash-after-reorder.png`），`persisted_exact_swap=true`、`real_subs_unchanged=true`，测后精准还原 `aurora.wave42g`（PID `2275335`）与 S0；
  - **严守 0 虚升维持原态**：`P01b` 推进至 `9/10`，仅余 `P01b.06` 维持受阻（完整场景维持 `83/118`）；`P03b.04` 与 `P04b.05` 维持原态。
- 本轮 SSoT 正式推进：**768/845 → 770/845（91.1%）**（2 failed / 69 blocked / 4 untested，完整场景 **83/118，70.3%**）。

## 2026-12-25 QA-AGY050 回填（wave100；零虚升核验 +1 新 SSoT PASS：P01b.06，达成 P01b 10/10 全通，SSoT 771/845，84/118 场景）

- **QA-AGY050**（`aurora.wave100` `75d2f27b…` PID `2283784`、`keys=767`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy050\clash\report.json` + `shots\14-clash-after-delete-agy.png` 人工目检，独立核验 `ssot-agy050-verified.md`，`all_ok=true`）：
  - **`P01b.06` 升级通过（+1；达成 `P01b` 10/10 全通，完整场景 83/118 → 84/118）**：单轮连贯跑通全部 7 项订阅/管理子项（`phases.subs.verdict=PASS`），受保护上下文菜单逐项点击 `删除` 并经原生横向 ConfirmModal 删除全部 3 个隔离测试订阅（`deleted_via_ui=["agy-test-sub-1-ed", "agy-test-sub-2", "agy-test-sub-1_0"]`），验证 `remaining_agy_order=[]`、`remaining_agy_files=[]`、`real_subs_unchanged=true` 与 S0 摘要精确不变，测后还原 `aurora.wave42g`（PID `2287046` `Tab/Home`）与红线全绿；
  - **严守 0 虚升维持原态**：`G01c.06`（`journalctl _PID=2286451` 直连 `ext1-fra2/ext2-ams1.steamserver.net` 报 `TlsWebSocket outcome=TlsFailure` 转离线，`421` 存档零改动，确证需外部可用代理节点）维持受阻。
- 本轮 SSoT 正式推进：**770/845 → 771/845（91.2%）**（2 failed / 68 blocked / 4 untested，完整场景 **83/118 → 84/118，71.2%**）。

## 2026-12-25 QA-AGY052 回填（wave101；零虚升核验 +2 新 SSoT PASS：P09b.06 / P09b.08，达成 P09b 10/10 全通，SSoT 773/845，85/118 场景）

- **QA-AGY052**（`aurora.wave101` `9741e7a9…` PID `2295147`/`2298052`，`PluginLoader v3.3.1` root WS RPC，证据 `D:\Aurora-Tools\qa-evidence\qa-agy052\p09b\` 全 5 张 PNG `found-iso-step-7.png` / `p09b-06-iso-corrupt-rejected.png` / `p09b-07-iso-rolled-back.png` / `p09b-08-iso-uninstalled.png` / `w42g-decky-restored.png` 人工目检 + `final_audit.json` + `aurora_decky_journal.log`，独立核验 `ssot-agy052-verified.md`，红线全绿）：
  - **`P09b.06` 升级通过（+1）**：在真实 `root:root 0755` `/var/home/armada/homebrew/plugins/` 下经 Aurora `Install plugin (Local ZIP)` → `PluginLoader v3.3.1` root WS RPC 安装隔离插件 `AGY Vela Iso`（`agy-test-vela-iso`）v1（`0.25.1-iso`，`op_id=1`、`observed_import=true`）、升级 v1 → v2（`0.32.1-iso`，`op_id=2`、`observed_import=true`、`已验证包 #cf110288` 自动保留回滚备份 `0.25.1-iso`，`found-iso-step-7.png`），并拒收损坏 ZIP（`error_kind="corrupt_manifest"`，`p09b-06-iso-corrupt-rejected.png` 确认 `0.32.1-iso` 与线上 `upscale` 73 文件 S0 `19d60a53…` 零变动）；
  - **`P09b.08` 升级通过（+1；达成 `P09b` 10/10 全通，完整场景 84/118 → 85/118）**：经真实 UI `回滚插件 0.25.1-iso` → `PluginLoader v3.3.1` root WS RPC（`op_id=2`、`from_version=Some("0.32.1-iso") to_version=0.25.1-iso`、`observed_import=true`，`p09b-07-iso-rolled-back.png`「插件已回滚到已验证的备份版本。」）与真实 UI `卸载插件`（`op_id=3`、`observed_unload=true`，`p09b-08-iso-uninstalled.png`「插件已卸载，已保存的权限已清除。」、`agy-test-vela-iso` 彻底移除），测后 `aurora.wave42g`（PID `2301227` `Tab/Home`）与 `Wine Cellar 0.1.7`（SHA `30569b3b…`）及全部 9/9 基线插件精确还原，活 Sway `61791` / `DSI-1=120000 mHz` / DPU·LUT·enc35 `0/0/0` / VDF 704·userdata 4085·boot 10·saves 421 全零变动。
- 本轮 SSoT 正式推进：**771/845 → 773/845（91.5%）**（2 failed / 66 blocked / 4 untested，完整场景 **84/118 → 85/118，72.0%**）。

## 2026-12-25 QA-AGY065 回填与 18:44 监工台纠偏（wave104；零虚升核验 +1 新 SSoT PASS：P05b.07，P05b.02 假阳性已撤回受阻，P05b 推进至 5/7，SSoT 774/845，90/118 场景）

- **QA-AGY065**（`aurora.wave104` SHA `2189aee2…`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy065\report.json` `9b290677…` + 实拍 PNG 经监工台复核，终检红线全绿）：
  - **`P05b.07` 升级通过（+1）**：Batch6（18:29 +08，`wave104` PID `2451864`）为 `Stone Story RPG`（`603390`）配置缺失兼容工具 `agy-missing-tool-test`，属性页渲染规范失效警告 `重置兼容工具偏好 · agy-missing-tool-test` 与 `Selected compatibility tool 'agy-missing-tool-test' is unavailable`（`06-p05b07-invalid-tool-prompt.png` `0c34d76f…`），点击 UI `重置兼容工具偏好` 原生清除 `603390.json` 并恢复 `自动`（`07-p05b07-reset-ok.png` `20800f22…`）；
  - **`P05b.02` 假阳性撤回受阻（18:44 监工台驳回）**：`02-p05b02-running.png` 仅停在 `launch_dialog`「正在准备启动…」转圈弹窗且 `running_game=null`，28s 后日志报 `launcher closed before a game window was verified app_id=460950`；严格撤回为 `受阻`，须换用 `GE-Proton11-7-aarch64` / `armada-proton` 实证真实游戏窗口画面 + `running_game != null` 后再测；
  - **严守 0 虚升维持原态**：`P05b.01`、`P05b.02`（故 `P05b` 实为 `5/7`，完整场景维持 `90/118`）及 `P04b.01/.02/.03/.04/.06` 均维持原态；测后还原 `aurora.wave42g`（PID `2452701` `Tab/Home`）与 `app.ron`（`6be0698c…`），活 Sway `61791` / `DSI-1=120000 mHz` / DPU·LUT·enc35 `0/0/0/0` / VDF 704·userdata 4085·saves 421·5 项兼容工具全零变动。
- 本轮 SSoT 正式推进：**773/845 → 774/845（91.6%）**（2 failed / 65 blocked / 4 untested，完整场景维持 **90/118，76.3%**）。

## 2026-12-25 QA-AGY066 回填（wave104；零虚升核验 +1 新 SSoT PASS：L11.08，达成 L11 9/9 满贯，SSoT 775/845，91/118 场景）

- **QA-AGY066**（`aurora.wave104` SHA `2189aee2…` PID `2456488`，Mihomo TUN `🇭🇰 香港W01` 在线，证据 `D:\Aurora-Tools\qa-evidence\qa-agy066\l1108_result.json` `eb1e465b…` + `report.json` `2bfed50f…` + `00-l1108-workshop-browse.png` `5561c7a6…` / `01-l1108-mod-installed.png` `e84445f9…` / `02-l1108-mod-updated.png` `e84445f9…` / `03-l1108-mod-cleaned.png` `18398fdb…` 4 图均经 `#1` 目检确认，终检红线全绿）：
  - **`L11.08` 升级通过（+1；达成 `L11` 9/9 全通，完整场景 90/118 → 91/118）**：在 `The Talos Principle (257510)` 原生 `Page::Workshop`（`RB×2 → 社区 → 创意工坊`）经 Aurora UI 订阅下载真实 Steam Workshop Mod `#3787098668`（`FraiseLove`，`135,631 B`，`manifest=4137961987111704219`）并核验 `up_to_date`；仅回拨 Aurora 私有 `workshop-records/.../appworkshop_257510.acf` 的 `timeupdated` `-60s`（`1787259886 → 1787259826`，`steam_workshop_untouched=true` 零触碰官方 `steamapps/workshop/`）后，真 Steam CDN 同步 #1 检出 `reason="timestamp_newer"` 原位重下 `135,631 B` 并写回最新 `timeupdated`（`downloaded=1 up_to_date=0 failed=0`），同步 #2 核验 `downloaded=0 up_to_date=1 failed=0`，随后 UI 退订清净（`post_cleanup=true`）；
  - **严守 0 虚升维持原态**：同轮 `P03a.05`（`clicked_update=false`，`verdict="FAIL"`）及 `P05b.01` 均维持原态不加票；测后无损还原 `aurora.wave42g`（PID `2475293` `Tab/Home`、`home_ok=true`），活 Sway `61791` / `DSI-1=120000 mHz` / VDF 704·userdata 4085·saves 421·boot 10·5 项兼容工具·`app.ron` `2ebee5de…`·`FS_GUARD=0` 全零变动。
- 本轮 SSoT 正式推进：**774/845 → 775/845（91.7%）**（2 failed / 64 blocked / 4 untested，完整场景 **90/118 → 91/118，77.1%**）。

## 2026-12-25 QA-AGY067 回填（wave105；零虚升核验 +2 新 SSoT PASS：P03b.04 / P04b.05，SSoT 777/845，91/118 场景）

- **QA-AGY067**（`aurora.wave105` SHA `4dd6e1e7…`、`online=true`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy067\agy-qa-067\{report.json (1879dff0…), plugin_loader_p2.log (aba48525…), npu-locked.png (306a5301…), p03b04-02-reloaded.png (b4bbaf29…), p03b04-03-panel-live.png (70a10bac…), p04b05-01-reloaded.png (6277ba5f…), p04b05-02-panel-live.png (9fb7605c…)}` 全图与日志均经 `#1` 核验确认，终检红线全绿）：
  - **`P03b.04` 升级通过（+1；`P03b` 推进至 `4/5`）**：经原装 `Decky → 管理插件 → Armada Emulation → 重新加载插件` 实机重载（`p03b04-02-reloaded.png`「Decky Loader 已确认更改。」），`PluginLoader[1976]` 日志完整记录 `Shutting down Armada Emulation (v0.1.2)` → `stopped in 0.1s` → `Loaded Armada Emulation (v0.1.2)`，`p03b04-03-panel-live.png` 核验活面板洁净重开（`decky_plugin="Armada Emulation"`、`focused_label="模拟器"`），同步 `npu-locked.png` 核验 `Odin3 NPU Power` 保持只读锁定（仅 `返回` / `刷新插件列表`）；
  - **`P04b.05` 升级通过（+1；`P04b` 推进至 `1/6`）**：经原装 `Decky → 管理插件 → Armada Store → 重新加载插件` 实机重载（`p04b05-01-reloaded.png`「正在应用已确认的更改...」），`PluginLoader[1976]` 日志完整记录 `Shutting down Armada Store (v0.2.0)` → `stopped in 5.1s` → `Loaded Armada Store (v0.2.0)`，`p04b05-02-panel-live.png` 核验活面板洁净重开（`decky_plugin="Armada Store"`、`focused_label="Applications"`）；
  - **严守 0 虚升维持原态**：`P03b.05`（桌面入口）仍为 `未测`，故 `P03b` 维持 `缺口`（`4/5`）、完整场景维持 `91/118`（不虚升至 `92/118`）；`P04b` 仍待 `.01/.02/.03/.04/.06` 维持 `缺口`；同轮 `phase3` 兼容工具下拉框超时（`status="ERROR"`），`P05b.02` 维持 `受阻`；测后无损还原 `aurora.wave42g`（PID `2482548` `Tab/Home`、`app_ron_sha_match=true`），`exact_match=true`、DPU/LUT/enc35 `0/0/0/0`、VDF 704 / userdata 4085 / saves 421 / boot 10 / `loader.json` `5bceaa98…` / `Aurora` 221 / `PeanutsNative*` 全零变动。
- 本轮 SSoT 正式推进：**775/845 → 777/845（92.0%）**（2 failed / 64 blocked / 2 untested，完整场景维持 **91/118，77.1%**）。

## 2026-12-25 QA-AGY068 回填（wave106；零虚升核验 +1 新 SSoT PASS：G01c.06，达成 G01c 7/7 满贯，SSoT 778/845，92/118 场景）

- **QA-AGY068**（`aurora.wave106` SHA `86b40e4d…` PID `2513724`，证据 `D:\Aurora-Tools\qa-evidence\qa-agy068\agy-qa-068\{report.json (d8e74bea…), 03-g01c06-online.png (ce70dbe0…), 04-g01c06-offline.png (2ad71da4…), 05-g01c06-recovered.png (f0115944…), 99-restored-wave42g-home.png}` 全部 3 张实拍 PNG 与日志均经 `#1` 目检复核，终检红线全绿）：
  - **`G01c.06` 升级通过（+1；达成 `G01c` 7/7 全通，完整场景 91/118 → 92/118）**：在 `Baba Is You (736260)` `GameManage → 通用 → 刷新云文件列表` 实机跑通在线云同步（`online=true`、`03-g01c06-online.png`）→ 断网触发明确提示「与 Steam 的连接已断开 / Steam 云出现错误 / 离线时无法查看云文件」并写入 `WARN aurora::builtin::library: Steam Cloud sync error app_id=736260 error=Steam Cloud sync was interrupted.`（`online=false`、`04-g01c06-offline.png`）→ 恢复联网后写入 `INFO client::session: reconnected to Steam` 且云同步洁净恢复（`online=true`、`05-g01c06-recovered.png`）；
  - **严守 0 虚升维持原态**：同轮未达标的 `P05b.02`、`G11.01`、`G11.02`、`L08.11` 与 `P04b.01/.02/.03/.04/.06` 均维持原态不加票；测后无损还原 `aurora.wave42g` `Tab/Home`（`app_ron_sha_match=true`、`saves_ok=true`、`manifests_ok=true`、`trees_ok=true`、`kernel_delta_zero=true`，VDF 704 / userdata 4085 / saves 421 / boot 10 / DPU 0 / `FS_GUARD=0`）。
- 本轮 SSoT 正式推进：**777/845 → 778/845（92.1%）**（2 failed / 63 blocked / 2 untested，完整场景 **91/118 → 92/118，78.0%**）。

<a id="w124-p05b02"></a>
## 2026-12-26 W124 · P05b.02 指定 Proton 版本

独立副脑与 #3b 联审 `qa-evidence/qa-w124-p05b/` 原件，仅通过 `P05b.02`。依据 P05b 的“实际进程使用目标版本”判据，本次用前台游戏 PID、作用域及加载路径直接核对版本，单独追踪 Aurora 的运行状态漏报。总计 **781/845（92.4%）**，失败 2、受阻 60、未测 2。P05b 达到 6/7，`.01` 独立 Wine 仍受阻，完整场景保持 **94/118（79.7%）**。

- **版本选择**　W124 `47ace874`，中文界面《暴走大鹅》（1299360）。`07-compat`、`11-focus-ge`、`12-bind-ge` 显示手柄从 CachyOS ARM64 切换到 `GE-Proton11-7-aarch64`，单游戏配置落盘。`22-WC-dashboard` 显示 Wine Cellar 已安装该版本。
- **进程与画面**　`30-exit-screen.png` 是 V169 标题画面，Sway 中 `mighty goose.exe` PID 3074620 聚焦可见，1920×1080。`31-native-close.out` 将该 PID 关联到 `app-aurora-game1299360-3048907.scope`，可执行文件 `wine-preloader` 和映射的 `libwow64fex.so` 都来自选定版本的 `aarch64-unix` 目录。`08-preserve.out` 核实预加载器为 AArch64 ELF。
- **退出与保护**　原生关闭后游戏作用域退出，`32-auto` 显示“自动”，单游戏覆盖项恢复到测试前的缺省状态。`33-preserved.out` 对比 704 份 VDF、4085 项 userdata、421 项存档、10 项开机配置，差异均为 0。真实 `app.ron`、队列及另存的游戏文件逐字节一致，私有 `qa-app.ron` 有变化。

**未通过的部分**　`25-play` 因日志轮转丢失内核锚点，`26-cancel` 取消后游戏窗口才出现，`29-natural` 预期窗口标识为 `steam_app_1299360`，实际标识为 `mighty goose.exe`，窗口断言失败。`30` 拍到标题时 Aurora 仍显示 `running=null`。启动全程、运行状态和游戏内 Guide、QAM、OSK 均未签收。留存的 211 条内核记录中 DPU、LUT、enc35 错误均为 0，无法证明整轮连续无错。

<a id="w124-p04b01"></a>
## 2026-12-26 W124 · P04b.01 创建应用快捷方式

独立副脑与 #3b 联审 `qa-evidence/qa-w124-store-create/` 原件，仅通过 `P04b.01`。总计 **782/845（92.5%）**，失败 2、受阻 59、未测 2。P04b 达到 2/6，完整场景保持 **94/118（79.7%）**。

- **创建与入库**　W124 `47ace874` 原装 Armada Store 中文界面选中 `AuroraQA-TestA.apk`，`f07–f09` 显示原生选择器、添加提示和已安装项。`10.out` 对比原生快捷方式记录，原四条完全一致，唯一新增 `AuroraQA TestA`（AppID `3600668699`），归属 Armada Store，源文件与工作目录匹配，启动参数为 `/usr/libexec/armada/armada-game-launch %command%`。`13.out` 与 `f13.png` 显示非 Steam 库首排第五张对应卡片。
- **兼容工具**　`10.out` 的 `pin=false` 仅表示没有独立的单游戏配置文件。`14.out` 和 `17.out` 证实私有 `qa-app.ron` 的 `proton_per_app` 映射仅新增 `3600668699 → lepton_armada`。未据此判定 Android 启动、退出、移除或切换成功。
- **收尾**　`16.out` 确认 Store 记录与新 AppID 一致，目标已离开待办，活动任务为 0。旧待办只核对匿名汇总（5 项、已安装 1 项、已关联 0 项），未逐项核对。`17.out`（SHA-256 `c53e5162…d1f2`）显示回到 Home，保留测试 APK、快捷方式和私有映射。真实 `app.ron`、下载队列均未变，704 份 VDF、4085 项 userdata、421 项存档、10 项开机配置均无差异，尾窗 DPU、LUT、enc35 错误为 0。

同轮 W124 在线 13/13 屏实图与已执行导航经独立 Codex 副脑和 Dot E 双签通过，不另计分，下载进行与暂停、游戏内叠层及完整动态终审仍待验收。

## 2026-12-26 W124 · P04b.04 移除后保留用户条目

独立副脑与 #3b 联审 `qa-evidence/qa-w124-store-remove/` 原件，仅通过 `P04b.04`。总计 **783/845（92.7%）**，失败 2、受阻 58、未测 2。P04b 达到 3/6，完整场景保持 **94/118（79.7%）**。

- **移除过程**　原装 Armada Store 中文界面选中 `AuroraQA TestA`（AppID `3600668699`），先选“从 Steam 移除”，再打开菜单确认已变为“添加到 Steam”，随后选“从商店移除”（`f09–f14`）。`16.out` 显示目标快捷方式和商店记录均已消失。与创建时的 `f13` 相比，`f17` 的非 Steam 库从 23 项减至 22 项，TestA 卡片消失。
- **保留项**　`11.out`、`14.out`、`20.out` 核实原四条插件记录所在文件恢复为创建前的原始字节（SHA-256 `2238cf13…`），一条用户自建记录的内容摘要保持 `ee670332…`。五项旧待办的标识集合摘要与创建完成时相同（`33a4881b…`），源 APK 保留。
- **收尾与残留**　`20.out`（SHA-256 `60d5d8da…e7fd`）显示已回到 Home，真实 `app.ron` 和下载队列未变，704 份 VDF、4085 项 userdata、421 项存档、10 项开机配置均无差异，尾窗 DPU、LUT、enc35 错误为 0。私有 `qa-app.ron` 的 `proton_per_app` 仍留有 `3600668699 → lepton_armada`，对应快捷方式已不存在。本次未验证应用启动、退出或切换。

## 2026-12-26 W126 · G11 Luanti 游戏输入

Odin 3 上的 W126（`9905f756`，ELF `f411cf20…`）从 Aurora 启动原生 Luanti。两次操作的前台都是同一 Luanti 窗口（PID 3172234，Sway 窗口 1232，1920×1080）。独立副脑与 #3b 复核原始画面、操作和窗口记录，新增 `G11.01`、`G11.02` 两项。总计 **785/845（92.9%）**，失败 2、受阻 56、未测 2。G11 合计 6/6，完整场景 **95/118（80.5%）**。

- **命名框**　`qa-evidence/qa-w126-g11-package/14–17.out` 与五张截图显示，单机新世界的 `World name` 空框已有焦点。Guide+X 打开游戏键盘，依次点击 d、a 后出现首选字“打”。仍在预编辑时按 B，键盘关闭，原框保持高亮且为空。
- **聊天框**　`qa-evidence/qa-w126-g11-chat/00–07.out` 与十一张截图显示，Luanti 使用独立网络命名空间，未勾选 `Host Server`。进入本地世界后按 T，再用 Guide+X 调起简体拼音键盘。选择“打”后，`f05` 仅显示键盘草稿。点击键盘 Enter 后，`f06`、`f06top` 显示键盘已关闭，Luanti 聊天框内可见 `]打_`。`f07back` 与 `f07` 记录退格清空和 Esc 退出，没有发送消息。
- **验收边界**　组合键由虚拟手柄输入，经 `input.rs` 的 `ToggleOsk` 手动唤起，`game_keyboard.rs` 按语言偏好启用 `ZhCnPinyin`。本次未验证实体按键、游戏自动调用 `ShowGamepadTextInput` 或完成回调。`.03–.06` 沿用既有隔离回环证据。退出 Luanti 后，`09.out`、`10.out` 记录 Aurora 单窗从库页回到 Home 时仍位于 `y=54`，尺寸为 1920×1026，`11.out` 中仅对 Aurora 窗口手动恢复一次全屏，位置回到 `y=0`、尺寸为 1920×1080。退游后自动恢复全屏仍有缺陷，未签 UI 通过。
- **收尾**　`11.out`（SHA-256 `5b972a26…c45f`）确认 W126 保持在线，Home 单窗有焦点。真实 `app.ron`、下载队列、704 份 VDF、4085 项 userdata、421 项存档和 10 项开机配置均与基线相同。QA 私有库保留 LuantiQA 快捷方式，原条目未变。两组输入与收尾观察窗内 DPU、LUT、enc35 错误增量均为 0。

## 2026-12-26 W127 · P05b.01 指定 Wine 版本

独立副脑与 #3b 联审 `qa-evidence/qa-w127-wine-clean/` 原件。W127（`13e5d152`）仅新增 `P05b.01`，P05b 达到 7/7。总计 **786/845（93.0%）**，失败 2、受阻 55、未测 2，完整场景 **96/118（81.4%）**。

- **版本选择**　《暴走大鹅》（1299360）使用 `GE-Proton11-7-aarch64` 宿主。通过原生界面暂时清空 QA 私有副本里的自定义启动参数，在 Wine Cellar 单独指定 Wine 11.0。`18-selected.png` 显示“已保存”。下一步焦点断言失败，`19.out` 确认已保存的版本与配置摘要不变。`runtime_config.rs` 分开保存 Wine 和 Proton 选择。
- **实际运行**　`wine_version.rs` 交叉核对 `wineserver`、`ntdll.so` 和 `wine.inf` 的版本。`20.out`（SHA-256 `784f3a9c…cfea`）中三者均匹配 11.0。游戏作用域内 PID 3207291 实际执行 ARM64 `wine-preloader`，同一进程映射了该文件和 ARM64 `ntdll.so`。`20-title.png` 显示中文标题，窗口 1242 获焦且可见，尺寸 1920×1080。
- **清除与还原**　`25–29.out` 记录清除 Wine 后 GE 仍在，再将兼容工具恢复为“自动”。游戏作用域已退出，原生界面清除了测试配置，启动参数精确还原。QA 私有配置整体摘要有变化。末检 `29.out`（SHA-256 `fe4fb5d3…7130`）确认 W127 在线，Home 全屏获焦，真实 `app.ron`、队列及其余备份不变。10 项开机配置、421 项存档、4085 项 userdata 和 704 份 VDF 均无差异。
- **单独跟踪**　Wayland 游戏内打开 Guide 时游戏窗口高仅 999 像素，退出后曾人工复焦，未签叠层与自动回焦。已覆盖的内核窗口中 DPU、LUT、enc35 错误增量均为 0。退游后日志轮转，`28.out` 记录约 20.578 毫秒未覆盖。

## 2026-12-26 W128 · P04b 指定应用启动

- **入口**　W128（`66c62280`）在独立 QA 目录运行。Lepton 原安装缺少 463 个包内链接，本次按清单补齐，复查缺失 0 个。`qa-w128-store/12.f12.png`、`13.out`、`17.out` 表明原装 Armada Store 新增 TestA（`3600668699`）和 TestB（`2230284222`），原四条记录未变。两项均选用 `lepton_armada`。`17.launchA.png` 中焦点位于非 Steam 库的 TestA。
- **启动**　`20.out`（SHA-256 `7161376b…2ee7`）记录 UID 1000 的 Lepton、rootless Podman 和 pasta。宿主 PID 3236081 的命令行含目标包名，进程名截短为 `om.agy.testapp1`。该进程不在启动器的 systemd 作用域内。`re-status.out`（`0e4d9d29…c8fc`）第 10–11、1523、1527、1533、1679 行确认目标为 `com.agy.testapp1.MainActivity`，Android 发起启动，创建进程 1164，Lepton 识别同一进程，随后 Android 报告 `Displayed`。`re-actual.out` 的 `NSpid` 确认宿主 PID 3236081 对应容器 PID 1164。
- **边界**　此次只验证 `.02` 指定应用在 Android 内启动。`re-title.out`、`re-title.png` 记录 Sway 仍显示 Aurora 库页，两层标题栏各占 27 像素。窗口位置为 `y=54`，尺寸为 1920×1026，用户确认顶部标题栏复现。未在主机侧看到应用画面，也未验证可操作性。不能凭截短进程名的精确匹配计数为 0 判定应用已退出。
- **收尾**　`23–24.out` 记录对 Lepton 发送了一次 `SIGINT`，由其信号处理程序回收运行环境，随后恢复临时调整的 `RLIMIT_NICE`。这次维护操作不计 `.03`，也未执行 `.06` 切换应用。`25.out`（`809f5bfc…78bf`）确认只保留两个新增 QA 条目供复测，旧四条记录、真实 `app.ron`、队列不变，10 项开机配置、421 项存档、4085 项 userdata 和 704 份 VDF 均无差异。`26.out`（`5ed5823b…c2d5`）记录对 Aurora 单窗手动恢复全屏，Home 回到 1920×1080。实测内核窗口 DPU、LUT 和 enc35 错误增量均为 0。

## 2026-12-26 W128 · P04b 前台复测

- **限定条件**　仅两条 QA 快捷方式临时使用私有 `XDG_DATA_HOME`。`qa-w128-store/30–34.out` 记录私有副本换用新版 `hwcomposer.waydroid.so`（SHA-256 `5fa9a756…92f9`）并调整 `liblepton.sh`。这项复测不代表默认环境的问题已解决。
- **TestA**　`40.out`（`3d8b344f…2653`）与 `40.guest-3600668699.png`（`4fff0454…f92f`）确认应用窗口 1255 获焦，位于原点，尺寸为 1920×1080。中央白色测试画面显示 `com.agy.testapp1`，两侧留黑。窗口进程 3250815 与包进程 3252535 属同一会话。Podman 启动参数指向该私有显示组件，未共享真实主目录或 SD 卡。此项补足 `.02` 的前台证据，不重复计分。
- **退出过程**　`41.out` 记录向 TestA 输入 `KEY_BACK`。`45.out` 第 21–31 行显示约 0.3 秒后 Android 将进程 1165 的前台状态改为否。应用窗口仍在掌机显示。`42.out` 和 `42.after.png` 记录通过 Sway 关闭窗口后才回到库页，顶部两层标题栏仍在。`43.out` 和 `45.out` 确认包进程仍在，`46.out` 记录随后通过维护信号 `SIGINT` 回收 Lepton。`47.out` 记录资源限制复原。
- **范围**　`.03` 只确认退出应用前台并返回库页。未验证一次按键自动回库或后台进程自动结束。日志中的任务 6 无法与 TestA 可靠关联。`47.out`（`b2bcd063…de17`）确认真实配置与队列摘要不变，10 项开机配置、421 项存档、4085 项 userdata 和 704 份 VDF 无差异。`48–49.out` 确认快捷方式文件恢复原 inode 和摘要，原有四条记录不变，两个 QA 条目的临时参数已撤回。`50.out` 记录手动恢复 Home 全屏。

## 2026-12-26 W130 · P04b 切换应用

独立副脑与 #3b 联审 `qa-evidence/qa-w130-store/` 原件。W130（`06318a37`）在同一 Aurora 进程（PID 3292429）中，从非 Steam 库先后使用两款应用。此次只计 `P04b.06`，P04b 达到 6/6。

- **停止 TestA**　`04–05.out` 和 `05.a-outer.png` 显示 TestA（`3600668699`）已在掌机前台显示 `com.agy.testapp1`。通过 Sway 向窗口 6 发送标准关窗请求后，焦点回到库页。手柄选中红色“停止”并确认，`08.out`（`f8d59876…d9a9`）记录启动进程和对应作用域均已消失，Podman、pasta、Lepton 与两个测试包的进程计数均为零。
- **切到 TestB**　`09–11.out` 记录从 TestA 移动到 TestB（`2230284222`）并启动。`11.b-outer.png` 显示 `com.agy.testapp2`，窗口 7 获焦。两次启动使用相同的快捷方式文件，中间没有维护信号或手工回收。随后按相同步骤关窗、回库、选择“停止”，`14.out`（`4d254d9a…ea7b`）确认 TestB 的运行环境也已退出。
- **范围**　两项通过各自私有的 `XDG_DATA_HOME` 加载 [Armada 上游 PR 1163](https://github.com/armada-os/armada/pull/1163) 的 ARM64 显示 HAL（`hwcomposer.waydroid.so`，SHA-256 `5fa9a756…92f9`）。`05.out` 与 `11.out` 均核实实际挂载，未共享用户主目录或 SD 卡。测试使用独立签发的嵌套 Sway，未替换系统显示组件。关窗后 Aurora 在内层保持非全屏状态并自动获焦，窗口保持 1920×1080，标题栏高度为 0。此项验证经库页顺序切换，未验证同一 Android 容器内热切换。
- **收尾**　`15–17.out`（末件 `183bd184…18f1`）记录资源限制还原为 0/0、返回在线主页及快捷方式文件恢复。后者的 inode 仍为 2306795，SHA-256 恢复为 `3f00cc87…17b2`，原四条和两条测试项均保留。原 5 条待办没有自动处理，真实配置、下载队列、10 项开机配置、421 项存档、4085 项 userdata、704 份 VDF 均无差异。私有配置随运行保存。业务期间 29 个连续内核窗口内 DPU、LUT、enc35 错误增量均为 0。
