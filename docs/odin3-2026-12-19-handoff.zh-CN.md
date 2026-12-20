# Odin 3 / Aurora：2026-12-19 收尾交接

本轮截至 2026-12-19 晚（北京时间）。正式仓库以 `codex/linux-arm64` 为唯一主线；本页只记录实际证据和下一步条件，不改验收计数，不表示发布，也未把新构建部署到掌机。

## 已验结果与边界

| 验收 | 本轮可复查证据 | 没有验证 |
| --- | --- | --- |
| 正式 ARM64 | [`a4fc1a34` 正式运行](https://github.com/54pkp/Aurora-ARM64/actions/runs/50478438626)逐名通过 `g13_02_polled_snapshot_updates_only_selected_game_and_shows_one_unlock`。只增加一个匿名成就回归：通知不更新成就表、独立快照只更新对应游戏、拒绝陈旧或跨游戏通知。 | 真实 Steam 成就同步。 |
| 回归保留 | [`6ea4944f` 正式运行](https://github.com/54pkp/Aurora-ARM64/actions/runs/50470903962)逐名通过 L05.09 双匿名账号快捷方式读写隔离。L10.08 同 App 双库卸载用例在[此前 ARM64 运行](https://github.com/54pkp/Aurora-ARM64/actions/runs/50466210722)具名通过；现正式工作流只编译它，不自动选取。 | 真实账户资料、实际用户库卸载或桌面快捷方式删除。 |
| 实体屏 | 临时 `7e7edc56` 的 Home 菜单焦点回归和普通主题页返回已验，15:54 恢复原 `69c01a0d`、不重启。16:58，《VVVVVV》只进标题，用游戏自身 Quit，窗口关后约 0.27 秒原 Aurora 自动回前台全屏，未切官方 Steam。 | W11.02 历史 urgent 变体未触发；未测试存档或进入玩法。 |
| ARM64 离屏 | 匿名独立桌面窗口及「设置 → 界面」可达。18:42 同一隔离 Sway 中，目标窗真截图；同名诱饵自然夺焦后旧目标被拒。与真实座席分离，全程零输入、退出后已清理。 | 实体屏截图入口、实体 Guide/Guide+X、G06 半宽恢复、W15.03/.04 持续或跨页直出。 |
| G11、G14、G15 | 真实 x64 guest 在仅回环隔离中用匿名模拟宿主验证部分 API；G11 在 ARM64 另有输入到类型化回复的离屏证据。G14.04 可观察到模拟自离事件后 guest 仍保留部分大厅状态；已存旧反例。G15 真 guest 本地文件新建、覆盖、拒负长度、删除通过，没有写删网络请求。 | 正式游戏窗口/真实输入、真实 Steam 断线重进、真实云同步。G14 同大厅旧事件不能当作新一次加入的离开。 |
| L08.14 | Windows 私有离线构建在 `windows-sys` 因找不到 `dlltool.exe` 停止，无 Aurora 测试程序，两个指定测试未执行。 | 外层退出确认框的真实 Escape/B 取消。 |

## 恢复后的第一步

- **QA（唯一实机操作者）**：先复核原 Aurora/合成器身份和当前前台，仅在另获准恢复后，验证同一个真实 Wayland 连接能否唯一识别 DSI-1，并只观察是否广告截图协议。底层岗的探针已经过合成测试，已保存私有交接；尚未在真实座席执行。第一步不抓屏、不发输入、不打开 DRM，不沿用旧 socket、窗口或进程 ID。若同连接身份、输出或权限不匹配，停止，不碰普通用户画面。
- **底层**：离屏截图工具仍限 HEADLESS-1。历史真实座席截图脚本不能可靠确认同连接的输出和对端，依赖未固定的外部编码器，不沿用。输入须有能关联真实焦点窗、座席与生产输入的受审入口；全局 uinput、任意虚拟手柄或私域键盘不构成证据。W15 还需可信的同物理 CRTC/提交/翻页配对，单张图和一次平面快照不能代替。
- **门禁/UI**：仅重跑失效或变化的证据。G11 若要验真实 Server，需合格的仅回环工具链和 exact 测试入口；不得把合成回执或正式普通常规绿充当游戏窗口实机结果。L08.14 恢复时只处理实际工具链硬停，不重测已过内层菜单。
- **暂停范围**：本轮未验真 Wi-Fi；外接手柄测试暂停，有线是用户放行、不是实测通过，蓝牙发现仍待查。Steam 游戏模式 1:1 是第三阶段，本轮未推进；迁移护栏不恢复旧 Proton 存档。暂停后不启动新测试、实机操作或分支。原始私有回执、工具与判断顺序留在经授权的交接档，不把真实账号、配置、画面或宿主地址写入仓库。

## v3 恢复记录 · 19:56

在掌机原运行包 `69c01a0d` 上完成只读座席预检。已复核运行程序、进程启动时间、IPC 和 Wayland 连接对端。Aurora 是唯一可见全屏应用，仍有焦点。通过合成测试及独立审阅的新探针在同一个 Wayland 连接上只发现一个输出。以 `wl_output` v4 绑定后收到 `DSI-1` 和 `done`，同时观察到 `zwlr_screencopy_manager_v1` 广告版本 3。

未绑定截图管理器、抓屏、注入按键、打开 DRM 或切换启动入口。此记录只完成交接中的输出身份检查，不证明实际截图能力、组合键或持续直出。W11、W15 和 G10 仍按原有实测结果登记。下一次连接需重新检查座席与窗口身份。

## Aurora v3 首批集成与实体屏基线（北京时间 20:36）

[5964d823 的 ARM64 构建和测试](https://github.com/54pkp/Aurora-ARM64/actions/runs/50488072039)已提交。合并工作树离线交叉检查覆盖 aurora、client、depot、steamclient 的全部目标。Windows 上单独编译 gate 与 chord_bridge 的测试，使用同组断言时，原实现 30 项通过、2 项失败，修复后 32 项通过。覆盖 Guide 松开后 119、120、121 毫秒及定时器与按键两种先后顺序。Decky 的连接恢复测试检查旧句柄事件及后端实际版本列表。窗口测试检查仍有对话框时的两种 urgent 状态，没有更改焦点恢复逻辑。Linux 具名用例以该次 CI 日志为准。

20:33 在掌机原包 69c01a0d 的 DSI-1 上采样，首末相隔 1.904 秒。120 次均见单个稳定主平面，1080×1920、XR24，共两个帧缓冲 ID。采样前后 Aurora 全屏聚焦。每次间隔约 16 毫秒，长于 120 Hz 刷新周期，未采集应用缓冲归属和逐帧翻页配对。W08.04、W08.05 仍未测，W15.03、W15.04 保留历史失败。未启动游戏、换包或修改用户设置。

## v3.1 · 21:49 补充核验

逐项检索 ARM64 日志，每个下列检查都找到一次通过记录。

- [W02–03](https://github.com/54pkp/Aurora-ARM64/actions/runs/50489203561) 的八项包括排队下载退出时取消优先、拒绝矛盾帧缓冲标识、第二次启动成功、重试转为不可恢复错误、第七个封禁成员、同名论坛、媒体重叠分页及探索队列反馈。退出用例使用匿名下载状态与两帧 egui 输入，尚未覆盖实体弹窗。
- [W04](https://github.com/54pkp/Aurora-ARM64/actions/runs/50493746843) 的五项包括 Decky 无匹配账号时隐藏历史、缺失元数据时不伪造排序值、未安装游戏按账号历史排序、云空间饱和减法和不可信用量处理。
- 掌机已独立暂存 W02–03 的 6c3cc66f，校验包与关键文件，复用私有 Sway 及 WebKitGTK 4.1，动态依赖检查通过。原版 69c01a0d 在 DSI-1 保持全屏焦点。仍需确认新版前台和网页运行情况。

## v3.1 · 21:54 实体屏单次换包

在同一开机周期、同一 seat0 内，临时重启用户游戏会话单元，从 69c01a0d 进入 6c3cc66f。独立计时器于 21:53:32 触发，21:53:42 已完成原版三次核验。两个版本各连续三次通过唯一 DSI-1、独占全屏焦点、可执行文件和 wlroots 身份、IPC 对端检查。各自 Wayland 连接收到 wl_output v4 的 DSI-1 名称与 done。面板、DRM 和原子提交失败筛查均无新增。入口摘要未变，临时覆盖、定时单元及候选进程均无残留。出现 CM 连接超时警告，在线状态待核。

本次未注销、重启显示管理器、抓屏、发键或启动游戏。仅证明正常起窗与定时恢复路径，不覆盖无窗异常、实际画面流畅性、网页、游戏退出焦点或持续直出。A05.02 和 W11.02 保留原状态。

## 12 月 20 日 04:05（北京时间）· G13.04 与 Steam 皮肤三补丁集成

[`315172ef`](https://github.com/54pkp/Aurora-ARM64/commit/315172ef21fd317361c22dd916fcc353b65ac95a) 将排行榜下载失败与合法空结果分开。Host 把服务拒绝、断连或解码失败明确转为 `Reply::Err`，成功空榜、成功空页与成功非空分别保留；Guest 在失败时保留上次总数与已取得结果，错误无有效 entries handle，正常空结果仍有独立有效句柄；公开 `SteamUtils010` 的 `IsAPICallCompleted`、`GetAPICallResult` 路径区分失败、空页与排名页，旧结果在失败、空页及新结果之后仍可读出原条目。Windows MSVC x64 本地实跑 host、guest 2/2 与公开 API 1/1；ARM64 具名用例 client lib 1/1、steamclient lib 2/2，均退出 0；aarch64 check 退出 0，i18n 8/8，33 项 Python 守卫通过。仅匿名内存回执与本地模拟，未连接真实 Steam 排行，未验证写分回读、实体游戏内刷新或通用 API failure reason。G13.04 保持未测；旧 Host 若继续误报成功空榜，新 Guest 也无法从旧协议回执反推失败。

[`20d85eb6`](https://github.com/54pkp/Aurora-ARM64/commit/20d85eb681f0e88de9212a8d5bcbbe0412339462) 修正 Steam 皮肤三处细节。详情页内联元数据在剩余宽度低于最小列宽时不再发生 clamp 反转 panic，仍走单行省略与父裁剪交集；属性左轨以固定 44px 为命中下界，紧凑缩放下保持 44px 命中高度，补齐尾项命中后选中第 11 项，未改短屏滚动；Steam QAM 不再绘制或登记专用 Close 按钮，标题使用两侧正常内边距，旧位置只属于面板，点外侧遮罩以及 B、Quick Access 仍可关闭，`AuroraDefault` 的 × 绘制、焦点与点击与基线逐字相同。ARM64 具名用例 7/7（含 4 条既有 QAM 回归），aarch64 check 退出 0，i18n 8/8，33 项 Python 守卫通过。以上为本地/ARM64 测试与合并门禁结果，不是实体屏像素或实体按键验收；W11.02、G06.03、W08.04、W08.05、W15.03、W15.04 与 Steam 游戏模式 1:1 对照均未销项，掌机未更新。

## 12 月 20 日 04:10（北京时间）· G10/G11 组集成

[`2391b390`](https://github.com/54pkp/Aurora-ARM64/commit/2391b3909fef25e3804591b8a31af0fd3f622330) 修正 G10 与 G11。G10：左菜单已开时 Guide+X 不再被吞掉，退场后只交接一次并回到游戏逻辑焦点；捕获释放会撤销已交付与排队按键，迟到的 Hidden/Closed 不会重新打开键盘；替代层首帧前失败改为先 RETIRE 再 RESYNC；回焦拒绝另一 Aurora 实例的同 App scope，同时保留外部精确匹配。G11：Steamworks 浮动键盘请求携带 pid/request_id 几何，仅对已验证的同一游戏窗口、单一 1× 活动输出和真实缩放放置；150% 缩放避让字段与草稿栏，过期或未匹配的旧几何在层内失效。ARM64 具名用例 19/19（QA `/tmp/g10g11-gate-v2`，二进制 `e4740bb8…`，`--list` 19/19，`--test-threads=1` 19 passed / 0 failed，退出 0；G10 16 条，其中含 3 条受改动的既有 bridge 回归；G11 3 条）；合并预演 aarch64 check 退出 0（0 warning / 0 error）；i18n 8/8；Python 33/33。19 条在掌机上只运行独立测试二进制，未换包、未启动游戏、未验证实体 Guide+X、真实 InputPlumber/D-Bus 时序、真实 Wayland 游戏窗口或实体手柄；G10.01、G10.04 保持失败，G11.01/.02 保持受阻，G11.03–.06 保持未测，实机 1:1 不签。

## 回补：4c845f02 与 5e44f113 证据

- [`4c845f02`](https://github.com/54pkp/Aurora-ARM64/commit/4c845f02ca75647afc80668147b90b95a7583e0d)（部分窗口恢复与歧义直出证据）：`odin_sway/ipc.rs` 要求同一独占原生窗口两次确认后才移动，移动后核验工作区 1 与最终焦点/全屏，不重复已返回的移动；`odin_sway/ab_report.rs` 仅把唯一可解释的客户翻页计入逐帧对齐，并要求每轮 `consistent_runs` 主平面一致后才计物理直出。CI run [50523835489](https://github.com/54pkp/Aurora-ARM64/actions/runs/50523835489) 绿：`odin_sway::` 144 条全过，aurora 套件 2442 passed / 0 failed / 2 ignored；ARM64 设备上 13 条具名回归 13/13（`--test-threads=1`，退出 0），aarch64 check 退出 0，i18n 8/8，Python 33/33。只在掌机运行测试二进制，未部署该包，未取得 W11.02、G06.03、W08.04/.05、W15.03/.04 或 W17.09 的实体屏新证据，全部保持原状态。
- [`5e44f113`](https://github.com/54pkp/Aurora-ARM64/commit/5e44f1132979b454ae91ea70c90a87b5b63b1438)（CM 错峰握手）：CI run 50496215080 成功；01:13–01:21 在掌机以一次性 seat A/B 临时运行两次并自动回退 A。第 1 次 8 个错峰握手均 TLS 失败（4×10s Interrupted 后 4×5s TlsFailure，界面显示连接错误）；第 2 次 TLS 138ms、21072 应用库 0.9s、正常 Home；回退后的 A 也出现一次 10s TLS 超时后重试成功。不能据此判定 5e44f113 回归或 CM 稳定通过；未改账号、网络、存档或默认入口，9 份 VDF 前后一致。CM 验收仍未销项。

## 12 月 20 日 05:15（北京时间）· W05 集成与 A/B 烟测

[`8115a7ab`](https://github.com/54pkp/Aurora-ARM64/commit/8115a7ab54b69133ec96375ea63c068d4a5e14e3) 集成 W05（30 文件 +3781/−1499）：Home（轮播、页脚、Options 焦点）、弹窗与电源（Power/卸载/handoff 共用壳、B 逐层回到原行）、左菜单二级（运行中菜单与确认层）、设置（扁平行、左轨淡出、下拉选择）、详情与控制器（模糊头图、兼容徽标、控制器总览、录制/自定义尾项）及 OSK。ARM64 具名用例 **62/62**（QA `/tmp/w05-gate`，二进制 `224d83c4890a814782cf0e909127916d6776aaccd09fec1cb1d79b8a8cf2f32a`，298,701,896 B；`--list` 62/62，`--test-threads=1` → `running 62 tests` → 62 passed / 0 failed / 0 ignored，退出 0；05:04:01）。v1 56/62 → v3 61/62 → v4 62/62 的修复链：7 处 `TexturesDelta` clear（menu/chrome/detail/modals 测试帧）、i18n 四个 locale 各补 22 个缺键（共 88 条）、handoff 弹窗测试时钟（`dt = f64::from(egui::RawInput::default().predicted_dt)`、`settled = f64::from(ctx.global_style().animation_time) + 2.0 * dt`、`for time in [0.0, dt, settled, settled + dt]`）。gate-runner：主仓 aarch64 check 退出 0（首轮 2 个 test-only 编译错由 lead 修复后重跑 68.8 s，0 error）、aarch64 测试二进制构建退出 0（50.4 s）、i18n 8/8、Python 33/33、静态 62/62。

A/B 实机烟测（候选 `31133c11`，04:20–04:27，QA）：切换成功 → B 起窗（verify-B 0）→ 125 s watchdog 于 04:24:18 触发 → 04:24:20 自动回 A → verify-A 0；VDF 9/9、`/run/vela-npu/power/` 与 runtime drop-in 空、默认入口 4/4 前后一致，**整体 PASS**。观察项：回 A 后 04:24:26 出现 1 次 DSI-1 `Atomic commit failed: Device or resource busy` + `Page-flip failed`（此后无复发，verify-A 与截图正常，OBS-001 待复看）；Home 左菜单 Guide+X →「退出大屏幕模式？」确认与 A 基线一致（OBS-003，非回归）；视觉 audit：A-01 正向（QAM × 已移除、rail 已到左侧），**A-02** QAM 设置页顶部「刷新设备」首行半截裁切（新异常，待修）、**A-03** 多出「单应用音量 · pw-play 100%」行（新观察，待核）——两项均**不计入通过项**。未换默认包；**仍不签实机 1:1**；G11 请求身份隔离（app/launch token/PID/request_id 全量传递校验）未做，仍只有静态审阅。

## 12 月 20 日 05:15（北京时间）· early5 集成

[`5c163ab5`](https://github.com/54pkp/Aurora-ARM64/commit/5c163ab571cbaed93ecb55c4ee3955ecf36ec285) 集成 early5（5 文件 +707/−172）：`w01-01` 的 `odin_sway/ipc.rs` 重连增量（超时替换陈旧 command socket、部分 home 恢复、move ack 非迁移等）、`w01-03` 的 `ab_report.rs` 直出归档判定及 `tools/odin3-scanout-test.py`/`tools/test_odin3_scanout.py` 镜像、`w02-04` 的 A05.02 重入测试。ARM64 具名用例 **14/14**（QA `/tmp/early5-gate`，二进制 `095cae94724af262fddace02aa09c29b41aac6c474274c8316a6df3143f94fa7`，299,053,664 B；`--list` 14/14，`--test-threads=1` → `running 14 tests` → 14 passed / 0 failed / 0 ignored，退出 0；05:10:11；ab_report 6 + ipc 7 + odin_sway 1）。gate-runner：aarch64 check 退出 0（首轮 3 个 E0631 / 4 处 `.map(Vec::as_slice)` 已由 lead 删除；重跑 23.9 s）、aarch64 测试二进制构建退出 0（59.2 s）、i18n 8/8、Python 33/33、静态 14/14。仍不签实机 1:1；G11 身份隔离未做。

## 12 月 20 日 06:02–13:00（北京时间）· W07 / W08 / W09 集成门禁

三批在主仓 `22abae3b` 之上集成，随后以 `5cb02734` 合并提交。以下只记 gate-runner 本地门禁与 QA 的 ARM64 具名实跑结果，**不是视觉或 1:1 验收**；1:1 表 27 项数字等 Lane 08 正式 overlay 结果，暂不改。

- **W07**（06:02–06:14；30 文件 +2144/−625）：W06 五件（OSK geometry、G11 identity、QAM 六页、settings polish、detail/controller）+ W07 五补丁（OSK/G11 接线、库排序菜单、Launcher Guide、Power/SystemPower、官方差异 detail-controller-settings）。gate-runner：aarch64 check 退出 0（54.2 s；首轮 3 个编译错由 lead 修：`osk.rs` `row`→`emoji_row`、`odin.rs` `.key.request_id`）；aurora 测试二进制构建退出 0（127.2 s，0 warn/err）、client lib 构建退出 0（51.0 s）；期望 **108 条 = aurora 102 + client 6**，静态 102/102 + 6/6；i18n 8/8、Python 33/33、overlay 自测 12/12。QA `/tmp/w07-gate`（06:12:10–06:12:55）：aurora 102 条 **100 passed / 2 failed（exit 101）** + client 6 条 6 passed，合计 106 passed / 2 failed；失败为 `w06_steam_osk_inset_uses_only_visible_preedit_and_keeps_targets_disjoint`（OSK inset 命中）与 `w07_sort_draws_six_options_moves_focus_without_mutation_and_confirms`（库排序小屏 `small.contains_rect`），稳定复现；其余 100 条 passed。跑后 A active、verify-A 0、VDF 9/9、默认入口 4/4、power/drop-in 空，无新 ERROR/WARN/panic。
- **W08**（12:34–12:44；32 文件 +2695/−706）：W08 五补丁 — `W08-osk-followup`（OSK 词候选固定 28 面）、`W08-library-sort-disabled`（库排序禁用行/指针/导航）、`W08-leftmenu-modals`、`W08-settings-width`（窄宽/缩放下拉标签不越选择器）、`W08-detail-controller-followup`（属性左轨可见行/滚轮边界/短轨尾部可达）。gate-runner：aarch64 check 退出 0（56.3 s）；aurora 构建退出 0（108.0 s）、client 复用 `630629ae…`；期望 **120 条 = aurora 114 + client 6**，静态 114/114 + 6/6；i18n 8/8、Python 33/33、overlay 12/12。QA `/tmp/w08-gate`（12:40:40–12:41:17）：aurora 114 条 **112 passed / 2 failed（exit 101）** + client 6 passed，合计 118 passed / 2 failed；W07 的 2 条已转 ok；新 2 条失败为 `w08_steam_ime_paints_words_in_their_fixed_face_and_no_empty_hint`（epaint `TexturesDelta` Drop panic：1 个未 clear 的 delta）与 `w08_short_properties_rail_reveals_dpad_tail_with_a_full_click_target`（属性轨短屏测试时钟：`left: None` / `right: Some(Customization)`），稳定复现。跑后 A active、verify-A 0、VDF 9/9、默认入口 4/4、power/drop-in 空。
- **W09**（12:55–13:00；34 文件 +3082/−775）：lead 的 osk clear 1 行 + W09 五补丁 — `W09-osk`（Shift 副标 14pt 右上、动作提示在左）、`W09-library-official`（官图五列/位置与状态、capsule 密度）、`W09-qam-official`（QAM 暗色底面、亮度/音量图标与可移动轨命中）、`W09-verified-modals`（四级评级归属 Steam Deck、Playable 琥珀色）、`W09-properties-rail-fix`（属性轨测试时钟，仅测试）。gate-runner：aarch64 check 退出 0（58.2 s）；aurora 构建退出 0（98.2 s）、client 复用 `630629ae…`；期望 **130 条 = aurora 124 + client 6**，静态 124/124 + 6/6；i18n 8/8、Python 33/33、overlay 12/12。**QA 130 条（aurora 124 + client 6）全绿**（`w09-gate-result.md`：aurora 124/124 + client 6/6，exit 0）。
- 边界：以上均为本地/ARM64 测试二进制结果与 gate，不是实体视觉或 1:1 验收；未换包、未部署、未改默认入口/账号/存档；W07–W09 已于 `5cb02734` 提交。官方 Steam 客户端实拍已采（`qa-4c845f02/official-steam-shots-1248/`，首批 34 张 1920×1080 zh-CN，截至 13:02 已 68 张）；overlay 首轮进行中（Lane 08）。
