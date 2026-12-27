# Odin 3 上的 Aurora 游戏模式验收清单

目标是在 Armada Linux 的 Odin 3 上用 Aurora 完成日常游戏模式操作，包括开机进入、选游戏、游玩、调节、休眠、恢复和退出。只有明确证实不支持且已向用户说明的项目才可列为例外。按现有偏好自主处理技术判断，记录依据和回退办法。涉及实体会话切换、重启和真实数据的操作保留单独授权。

以 [Steam Deck 软件功能](https://www.steamdeck.com/en/software)和这台掌机现有的 Steam 游戏模式为对照。[上游功能清单](parity.md)主要记录桌面客户端，[游戏兼容说明](steam-compatibility.md)描述不同启动方式，[会话探测说明](deck-game-mode-probe.md)给出输入和焦点核对方法。上游的完成标记、Windows 上的测试、标准 Steam Deck 硬件和 CI 结果都不能直接作为 Odin 3 通过的证据。

## 两套验收指标

[小功能明细](odin3-features.zh-CN.md)按独立结果计数，[完整场景](#如何记录)沿用本页 118 项。场景编号同时是小功能编号的前缀。两者都排除 B01–B07，原场景的状态不会随细项统计自动变更。最新数字见[双指标进度表](../README.zh-CN.md#整体进度)。

回填时以有记录的实际范围为准。即使场景已通过，也不推定扩展条件全部通过。遇到相反实测时记录版本、入口与复现条件，分别复核受影响的功能和原场景。更新两份清单后运行 `python tools/odin3-progress.py`，提交前用 `--check` 核对。

## W135hr2 内屏自动 HDR 实机输出

2026-12-27，按本轮明确的四步实屏口径，S03.05 记录内屏自动 HDR 的背光和色表联动。使用 [ARM64 实验构建 74d39ecd](https://github.com/54pkp/Aurora-ARM64/actions/runs/52098210987)，Odin 3 的 DSI-1、Sway、Vulkan 和《暴走大鹅》1299360，CachyOS ARM64、Wayland 全屏 1920×1080、LSFG 2×。仅此受管配置启用实验。上一版 392ec8a8 在约 15.7 秒时因一次 DRM EBUSY 停用。新构建只对经确认沿用同一色表的普通帧容许一次丢帧。

| 操作 | 已验证翻页序号 | KMS 类型 | 请求和实际背光（上限 4096） |
|---|---:|---:|---:|
| 进入游戏 | 827532 | 1 | 3123 |
| 打开左菜单并切至快捷菜单 | 834241 | 0 | 1041 |
| 返回同一游戏窗口 | 837780 | 1 | 3123 |
| 打开退出菜单并正常退游 | 840341 | 0 | 1041 |

两个游戏区间约 55.9 秒、21.3 秒。机主确认实屏提亮，同时反馈色彩偏淡和左右菜单亮度观感不同。两次游戏表摘要为 43cbac736fbf，撤销时恢复原表 3a50f281aa95、DATA 268/270、BYPASS 0/0。最后撤表后在退出菜单有三次普通提交繁忙，未触发实验锁。退回在线主页后，本轮冷态基线的 704 份 VDF、4085 项 userdata、421 项存档、10 项启动配置、正式配置及队列均无差异。DPU、LUT 与 enc35 错误增量为零。原生 Steam 自身启动及退出写入的配置另计。

核验材料见 w135-headroom2-qa/qam 的 launch.out、pre-menu.out、guide.out、qam.out、esc.out、return.out、confirm.out、gate.json 和 verify.out。当前为 SDR 游戏的自动映射。原生 PQ/BT.2020、实测 650 cd/m² 峰值亮度与原版色彩一致性均未签署，单列物理复核，不重复计分。旧 Plasma 直出不支持 HDR 的记录仍然有效。

## W135 HDR 图层兼容

2026 年 12 月 27 日，Odin 3 在 W135c `ba23a11e` 的受管 Sway 内屏上以 ARM64 Proton 运行《Mighty Goose》（1299360）。本局仅向游戏提供只读挂载的 ARM64 `VK_LAYER_hdr_wsi` 和 `ENABLE_HDR_WSI=1`，未全局安装。进程 151084 在启动和返回游戏时均实际映射 `libVkLayer_hdr_wsi.so` 的可执行段，所载文件与只读副本的设备号、inode 相同，摘要匹配实验包 17960777570，SHA-256 前缀 `6c6ea9088a80`。

Wayland 窗口 7 在游戏、Guide、快捷菜单及返回后均保持 1920×1080。主平面 47 翻页后依次读回 357626、360139、365488、367470，对应 SDR 自动映射启用、菜单撤回、同窗恢复、再次撤回（4 → 0 → 4 → 0）。退游后原管线头为 0，DATA 269/272、BYPASS 0/0、原表摘要 `3a50f281aa95`。返回在线主页后，704 份 VDF、4085 项 userdata、421 项存档、10 项启动配置、正式配置及队列与原件一致，内核 DPU、LUT、enc35 错误增量为 0。

可核对 `w135wsi-qa` 的 `launch.out`、`guide.out`、`qam.out`、`esc.out`、`return.out`、`gate.json` 和 `verify.out`。本次验证游戏加载图层后仍可运行、显示菜单、恢复和退出。SDR 映射由合成器执行，未验证图层接管每个交换链、原生 PQ 输出或面板亮度。

## W135 双接口自动映射

2026 年 12 月 27 日在同一台 Odin 3 的 Sway 物理内屏，用《Mighty Goose》（1299360）分别走两条显示路径。W17.10 记录 SDR 游戏自动 HDR 映射的启用、菜单撤回、原窗恢复和退出归还。两局均使用各自的私有启动项，未改正式游戏配置。

| 路径与构建 | 同窗及主平面证据 | 翻页后读回序号 |
|---|---|---|
| Wayland，W135b `bcdb45de` | `winewayland.drv`，原生 xdg_shell，进程 104315。详见[自动映射与补帧](#w135b-自动映射与补帧) | 234570 → 238924 → 243937 → 245198，依次为 4 → 0 → 4 → 0 |
| Xwayland，W135c `ba23a11e` | `winex11.drv`，进程 144018，XID 37748737。先直通，预览期后首个合格内容帧启用 uniform 表，摘要 `43cbac736fbf` | 325137 → 327392 → 328659 → 329921，依次为 1 → 0 → 1 → 0 |

两局在各自同一窗口中保持 1920×1080 全屏。快捷菜单出现时撤表，返回游戏后原窗口重新获得焦点并恢复映射。再次打开菜单退游，主平面 47 恢复原管线头 0、DATA 269/272、BYPASS 0/0，原摘要 `3a50f281aa95`，返回在线主页。两次退出后的 704 份 VDF、4085 项 userdata、421 项存档、10 项启动配置、正式配置和队列均通过原件核对，内核 DPU、LUT、enc35 增量均为 0。

**仍待修复的 X11 菜单画面。** W135c 的快捷菜单背景缩至左上，Guide 画面右侧出现黑区。窗口树尺寸未变，但原生菜单接管记录为 `game_role`、`compositor_denied`。本项不验收该菜单视觉效果或原生输入接管，也未验证原生 PQ 信号和面板光度。可对照 W135c 的 `b-uniform.out`、`qam-qam.png`、`esc.out`、`guide-guide.png`、`guide-guide-b.png` 和 `verify.out`。

## W135b 自动映射与补帧

2026 年 12 月 27 日在 Odin 3 内屏以实验构建 `bcdb45de` 实测《Mighty Goose》（1299360）。Aurora 与 Sway 使用同次构建的实验包，沿用 W134 未变的支持文件。原生 Wayland 窗口在 120 Hz 的 DSI-1 上全屏直出，游戏进程同时加载 `winewayland.drv`、LSFG 和 Freedreno。以下数据来自同一游戏进程，临时目录和缓存中的重复计数只取一次。

| 操作 | 主平面翻页后读回 | 同期实际补帧 |
|---|---|---|
| 启动并保持游戏前台 | CRTC 257、平面 47，序号 234570，`kind=4`，帧缓冲 274，色表摘要 `be36f3559dec` | LSFG 2×，累计生成帧 730 → 1242，原生约 60 FPS、输出约 120 FPS |
| 打开 Guide 和快捷菜单 | 序号 238924，`kind=0`，恢复原颜色管线 | 只核菜单切换 |
| 返回原游戏窗口 | 序号 243937，`kind=4`，帧缓冲 275，恢复同一色表 | 同进程累计生成帧达到 4799 |
| 再开 Guide 并退出游戏 | 序号 245198，`kind=0`，管线头为 0，原 DATA 269/272、BYPASS 0/0，摘要 `3a50f281aa95` | 回到在线主页，未再上表 |

W21.05 验证了 SDR 自动映射与实际补帧在同一游戏中同时工作。此处 `kind=4` 对应 Gamma 2.2 / BT.709 到原生面板的映射。现场观察未发现明显高光改善。本次没有原生 PQ 信号、峰值亮度测量或同负载功耗对照，也未加载独立 HDR WSI 层。

退出后核对 704 份 VDF、4085 项 userdata、421 项存档和 10 项启动配置，摘要均与测试前一致。正式配置与下载队列未变，内核 DPU、LUT、enc35 错误增量均为 0。复核依据为 W135b 的 `launch.out`、`active.out`、`guide.out`、`qam.out`、`esc.out`、`return.out`、`freeze.json` 和 `verify.out`。

## Wave 18–19 实机回填

以下记录来自 Odin 3 的两次 QA-v3 验收。构建提交已在 Git 中核对，包 SHA 前缀取自现场回执。表中列出复核过的原始截图；调用日志、手柄操作过程和审计数值另注明为现场回执，本次没有重新操作设备。

| 构建与项目 | 实机观察 | 验收结论 |
| --- | --- | --- |
| `aurora.wave18`（`97f1d320`，包 SHA `f3a55238`）· 存储与通知 | QA 用手柄进入「设置 → 存储空间」，`w18-10-storage-add-btn.jpg` 可见「添加 Aurora 游戏库」。在「设置 → 通知」展开位置下拉框，`w18-11-notif-corner-dropdown.jpg` 显示右下、右上、左下、左上（`ToastCorner::TopLeft`）；当时勾选的是右下。 | 通过的是入口和选项展示，不是已添加库、已向左上角投递通知或游戏内成就已同步。L10.04/.05/.08/.11 保持受阻，G13、N05 不追加通过项。 |
| Wave 18 · Wine Cellar / Armada Control | `w18-03-wc-compat-list.jpg` 显示 Wine Cellar 仍在 Preparing，Aurora 提示本机后端不可用。现场回执：Wine Cellar 0.1.7 的验证已越过 `NotLoaderOwned`，改为 `WrongOwner`。Armada Control 0.1.0 的 `w18-09-armada-ctrl-mid.jpg` 仍显示 `get_initial_config []` 单次权限提示。 | P05a.02 未取得可用的兼容工具列表；P02a/b 的会话信任未覆盖上述方法。未将权限提示当成调用成功。 |
| `aurora.wave19`（`ccd983db`，包 SHA `d974ea93`）· LSFG-VK + SGSR | `w19-01-lsfg-panel.jpg` 的原装面板可见「信息 / LSFG / Odin3 / SGSR / 帧数优化」五个页签。信息页明示「Vulkan 层未就绪」「SGSR 独立模式」、补帧关闭（Odin R44 H2.9）、输出 1920 × 1080／原生直出、运行库与超大核等待 Vulkan 层。`w19-02-lsfg-mid.jpg` 为向下滚动后的同页，含简体中文 / English 切换控件和逐游戏配置区；截图中仍选中简体中文。QA 回执记录纯手柄滚动正常，该次操作未出现 fatal JS error。 | **P06d.03 全局状态通过**：未运行游戏时，全局模式、关闭状态与等待条件均有实际画面。没有活动游戏、实时原生／补帧帧率对照或设置写入／回退证据；其余相关受阻项不转绿。 |
| Wave 19 · Vela 0.25.1 | 据现场回执，系统页的 `npu_update_status [false]` 已触发 `/var/lib/vela-npu/vela-npu-update.sh --check`；`w19-03-vela-sys-top.jpg` 显示后续阻塞是 `check_npu_update [3600]` 的授权提示。 | 该图不证明已批准调用、完成更新或切换模型；P09a.04 仍缺真实游戏中的模型切换与输出读回。 |

两次现场回执均记录 `ZERO_PANEL_DPU_ERRORS` 基线 15、增量 0，289 份 Steam VDF 为 `VDF_OK`，正式安装目录 0 改动。它们是验收期间的记录，不是本次文档核对新测的结果。本轮仅新增 P06d.03 一项：小功能 **634/845**，完整场景仍为 **58/118**。

## Wave 16–17 实机回填

以下按 Odin 3 QA-v3 的 Wave 16、17 回执归档。构建提交可在 Git 中核对；包和已部署 `host.js` 的 SHA 前缀取自现场回执。本次复核了表中列出的原始实屏，未重新操作设备。截图、现场日志摘要和仍缺的逐条读数分别标明。

| 项目 | 实机记录 | 验收边界 |
| --- | --- | --- |
| `S04.11 / S04` | `aurora.wave16`（`311e25b0`，包 SHA `3f5dd4ac`）。QA 记录依次启动并退出《Katana ZERO》（460950）和《The Witness》（210970），`journalctl --user` 中的 `aurora::bigpicture::system::armada_power: game power transition` 顺序为 `None → 460950 → None → 210970 → None`，退游有 `aurora-sway: restore-home`；`w16-06-home-final.jpg` 可见主页上的两款游戏。 | 现场摘要称未串档，但该轨迹只展示 AppID，主页图也不显示生效档位。此版本未配置覆盖时也会记录相同类型的切换（`reason=idle`）。尚缺两款游戏切换前后含 `reason/profile/baseline` 的原日志或等价读回，能区分已应用的逐游戏覆盖与退出后的还原。S04.11 保留受阻；S04.01–.10 已通过，S04 仍为开发中。 |
| `P05a.02` | Wave 16，Wine Cellar 0.1.7。现场回执称收藏访问权限不再卡住；日志已走到 `stage="prepare" outcome="ready"` 和 `stage="open"`，在 `stage="verify_backend" reason=NotLoaderOwned` 停止：非 root 进程读取 root 的 PluginLoader 祖先进程 `exe` 得到 `EACCES`。`w16-03-wc-manage-list.jpg` 的原装面板仍显示本机后端无法核实。 | 打开面板不是连通工具管理服务。P05a.02 仍受阻。 |
| `D03 / P09a.01–.04` | `aurora.wave17`（`639eed44`，包 SHA `ca1310dd`；`libexec/decky/host.js` 为 `4fbd1805`）。据 QA 回执，`flushSync` 提交离屏焦点后，Vela 0.25.1 可用纯手柄 `Right + A` 依次进入「超分 → 插帧 → 系统」。`w17-03-vela-tab0.jpg` 和 `w17-04-vela-tab1.jpg` 的提示分别要求打开游戏以配置超分、启用插帧；`w17-05-vela-tab2-sys.jpg` 显示系统入口触发 `npu_update_status [false]` 的授权提示。 | 手柄页签导航有实证；样本显示「未打开游戏」，没有验到真游戏模型切换、NPU 运算或实际插帧。授权提示不等于调用成功。原 D03、P09a.01–.03 通过项不重复计数；P09a.04 仍受阻。 |
| `P06a.01–.05` | Wave 17，LSFG-VK + SGSR：现场日志摘要称原 `vela.active_for_game` 报错未再出现，随后出现 `null is not an object (evaluating 't.output_fps.toFixed')`。`w17-02-lsfg-mid.jpg` 显示隔离的插件界面已停止。 | 已越过旧故障，不代表超分、补帧或帧数优化生效，五项维持受阻。 |
| `G13 / L10` | Wave 17，`w17-09-settings-notif.jpg` 确认设置的通知页（回执索引 13）；`w17-10-settings-idx2.jpg` 确认存储空间页（索引 2）。后者的库摘要显示 `/run/media/armada/EG8Y7`、108 款游戏、576.2 GB、可用 140.1 GB。 | 只核验页面及其当时显示的值，不代表通知送达、移动游戏或磁盘写入成功。 |

两轮现场回执均记录 `ZERO_PANEL_DPU_ERRORS` 基线 15、增量 0，289 份 Steam VDF 为 `VDF_OK`，正式安装目录未触碰。这些是现场检查结果，不是本次 Windows 复核重做的设备检查。可独立签认的新增通过项为 0：小功能 **633/845**，完整场景 **58/118**。

## Wave 14–15 实机回填

本节归档 #4 QA-v3 提交并经项目验收负责人复核的 Odin 3 实屏及日志摘要。Wave 14 包为 `aurora.wave14`（`4ccf31df`），Wave 15 包为 `aurora.wave15`（`ebc05a44`）。文件名是 QA 回执的样本索引，不是本次重新抓取的截图。以下判定仅适用于记录中的场景；此前各波的结论保留为历史记录。

| 归档项 | 构建／样本与 QA 观察 | 判定及边界 |
| --- | --- | --- |
| `G06.03 / G06` | Wave 15，《VVVVVV》（70300）。日志 `aurora-sway: park-split con=6`；`w15-01-vv-10s-park.jpg` 显示 10 秒时仍为 1920×1080 全屏；`w15-03-vv-exit.jpg` 对应退游立即 `restore-home`。 | 旧包约 5 秒退回 960×1080 分屏的复现窗口已覆盖。QA 将恢复记为零延迟，未提供毫秒级测量；不据此推断所有游戏的退出时延。G06.01–.05 共 5/5，场景通过。 |
| `W08.05 / W08` | [Wave 8 里程碑](odin3-2026-12-21-progress.zh-CN.md#wave-8-milestone)：`ce6f0e1b` 的 `odin3-scanout-test.py` 连跑 2/2 次无采集错误，连续 29/29 帧见 `xcb_present mode=flip` 及 `drm_wait_vblank` plane 47、FB 268↔264 翻页。另据[Wave 12–13 回填](#wave-1213-实机回填)，`d48f5db6` 的 `odin3-planes` 在 120 Hz 下记录单主平面 47 / CRTC 257 / FB 268，`stable=true`、`qcom_compressed=true`、DPU 错误增量 0。 | QA-v3 依两份互补实机记录验收 W08.05；W08.01–.06 共 6/6。Sway/Xwayland 的窗口 MSC 与内核 CRTC seq 各自计数，UST 约差 0.8 ms；无拟合对齐器仍报 `unconfirmed`，不声称序号逐值相等，也不把固定 FB 快照当作连续翻页证据。 |
| `G09.08` | Wave 14，`w14-04-ctrl-ds5-hot.jpg`：InputPlumber 切到 `ds5`，2 秒内热刷新，实屏三轴角速度 `X -0.31 / Y -0.55 / Z -0.12`。 | 该目标的陀螺仪输出通过；不扩展到其他虚拟手柄。 |
| `S05.07` | [Wave 12–13 回填](#wave-1213-实机回填)：Wave 12（`4e72b086`）7.3 W，Wave 13（`d48f5db6`）2.8 W；Wave 15 的 `w15-02-vv-qam-50-35.jpg` 显示 9.0 W。 | QA-v3 按「设备电池计／USB-PD 的实时整机功耗读数」验收分项；三次读数不是相同负载的外接仪表对照。S05 仍为开发中，GPU 与补帧等整场景对照未销项。 |
| `W12.01` | Wave 15，`w15-02-vv-qam-50-35.jpg`：游戏上方的 Layer-Shell QAM 显示非零音量 35% 和 9.0 W，顶部 40 px 遮罩衔接无缝。 | 补充已通过的游戏上方菜单证据；未复测实体快捷键。 |
| `G16.02` | Wave 15，`w15-09-baba-cloud-ts.jpg`：云冲突弹窗完整显示「2026年12月22日, 02:26」。 | 中文时间戳未截断；不推断冲突已解决或存档已写回。 |
| `P01a.01` | Wave 15，`w15b-03-clash-panel.jpg`：Decky Clash ARM64 面板中未见凭据或订阅泄露。 | 仅指该次面板观察，不等于全链路安全审计。 |
| `P09a.01–.03` | Wave 15，QA 样本 `w15-08` 首次在本组回执中记录进入 Vela 0.25.1 真实业务面板。 | 补充已有三项通过记录，不计为新增。P09a.04 仍受阻：待 Wave 17 修复 `get_settings []` 和横向焦点后在真游戏中切换模型复测。 |

本次状态差分：小功能 **630 → 633/845**（W08.05、G09.08、S05.07），完整场景 **56 → 58/118**（W08、G06）。其余条目仅补证或更新阻塞原因，不重复计数。

## Wave 12–13 实机回填

已对照下列奥丁 3 实屏截图与版本记录；日志数值、切片大小及停录清理另标为现场 QA 回执。本轮没有重新操作设备，Wave 14 的代码或 Windows 测试也不算作 Wave 12/13 的实机通过。

| 测试包及样本 | QA 记录 | 对应判定 |
| --- | --- | --- |
| `aurora.wave12` · `4e72b086` · `w12-01-perf-watt.jpg`；`aurora.wave13` · `d48f5db6` · `w13-06-mega-qam-fixed.jpg` | 满电插电时，界面分别显示「100% · 已充满 · 7.3 W · 28.0 °C」与「100% · 已充满 · 2.8 W · 29.0 °C」。 | 支持 QAM 能显示非零瓦数。S05.07 要求相同负载下的独立整机功耗测量；这两个界面读数不能替代仪表，保持受阻。 |
| `aurora.wave13` · `d48f5db6` · `odin3-planes` | QA 摘要记内屏 120 Hz、单主平面 47、CRTC 257、FB 268、`stable=true`、源矩形 0/0/1080/1920、XR24、modifier `0x0500000000000001`、`qcom_compressed=true`、`capture_error=null`，DPU 错误增量为 0。 | 这是平面状态旁证。未给出同一窗口每帧的呈现序号/时间、同源 vblank 和连续 FB 翻页的一一对应；不能据稳定 FB 将 W08.05 签为通过。其余五项已有记录，W08 仍为开发中。 |
| `aurora.wave13` · `d48f5db6` · `w13b-02-rec-bg-active.jpg` | 截图显示后台模式、「录制中 · 回放缓冲区已启用」和顶栏红点。现场 QA 回执另记：原生 `zwlr_screencopy` + `/usr/bin/ffmpeg` 写出 262,144 B 的 `.ts` 切片，关闭后无残留。 | G17.07 后台录制通过：该版本原生后端收到合成器画面、把首帧送进仍存活的编码器后才报告启动成功。本次未取得原始 TS，不据图判定内容可回放；G17.08/.09 待 Wave 14 真机回放、剪辑。 |
| `aurora.wave13` · `d48f5db6` · `w13-08-power-menu.jpg`、`w13-06-mega-qam-fixed.jpg` | 电源菜单可见「切换到桌面」；另一张截图的运行中游戏标为 TUNIC（不是文件名所暗示的 Megabonk），右侧 QAM 延伸至屏幕顶边，顶部 40 px 未见遮罩断层。 | 菜单入口不等于已进入 Plasma 或已返回；A04.06/.07 继续受阻。W12.01 仍通过；亮度和音量在图中均为 0%，不能证明非零值刷新。 |

**剩余复测。** 在 VVVVVV 自退全屏的原负载复测 960×1080 分屏；用已知非零的背光和音量复测 QAM 唤醒后的读数。DPU 增量 0 仅归于上表平面观测；派单未附同一窗口三条硬红线的逐条前后记录，不由本次台账改动补签。

## Wave 10–11 实机回填

**构建与来源。** 本节转录 Wave 13B QA 派单中两包的奥丁 3 实屏与日志摘要，不是对 Wave 12 的复测。两个提交可在版本史中核对；摘要没有逐样本的构建号、原始日志和截图索引，因此下面不把一次观察同时算成两包各通过一次。

| 测试包 | 可核对的代码基线 | 实机记录的归属边界 |
| --- | --- | --- |
| `aurora.wave10` · `3de1aaeb` | Wave 10 包含 Decky 列表与原生确认弹窗的修正。 | 列表防截断和弹窗滚动已有本轮 QA 正向记录；这不是所有插件的授权或写入验收。 |
| `aurora.wave11` · `816f504f` | Wave 11 加入 Sway 平铺窗口提全屏、`aurora-qam` 分派与隐藏主循环唤醒，以及 Decky 会话信任。 | 游戏内 QAM 的显隐和还焦与菜单实体键是不同路径；本轮仍报告平铺、会话 getter 和界面边界问题，不能凭此提交销项。 |

**六类真实游戏矩阵的本轮进展。** 摘要点名以下四款；不补推其余类别。表中的“退游恢复”不等于已验证所有退出入口、无残留或还原存档。

| 游戏（App ID） | 实际观察 | 不能据此签过 |
| --- | --- | --- |
| Katana ZERO（`460950`） | SD 卡上的 Win32 PE32 游戏全屏可玩，日志有 `Request::Hello`，退出回到 Aurora。 | 不代表全部 Win32 游戏或所有 Steam API。 |
| Baba Is You（`736260`） | SD 卡上的 Linux x86_64 `Chowdren` 经 FEX 全屏运行；云冲突弹窗初始焦点在“取消”；退游恢复。 | G15/G16 的弹窗观察不是已上传、下载、覆盖或恢复存档。 |
| Megabonk（`3405340`） | 内置存储的 3D Unity/Proton 游戏；`swaymsg -t send_tick aurora-qam` 唤出原生 Layer-Shell 并覆盖游戏，关闭后焦点还给游戏。随后用实体手柄 A 进入 3D 角色选择，退出回到 Aurora。 | A 键是实际玩法输入；QAM 打开是 Sway 注入，不能作为实体菜单键、Guide+X 或实体快捷键通过的证据。 |
| Into the Breach（`590380`） | 异常退出 `code=255` 时 Aurora 明确弹窗，没有静默吞错。 | 仅验 G05 相关错误呈现；不算游戏正常可玩或“指定工具缺失”。 |

**Wave 13 待复测，不标绿。**

- **窗口（G06.03/G01a/W08.04）**：VVVVVV（`70300`）首次提全屏约 5 秒后自行退出全屏，成为 960×1080 平铺。与 Wave 9 的“首次平铺”及别的负载的直出记录分开，须在该游戏观测重新提全屏及是否持续。
- **插件（P02a/b/c、D03.04）**：Armada Control 0.1.0 点选本次会话信任后，零参 `get_initial_config []` 仍出现红字。D03 列表文字不再截断、可滚动到弹窗下部的正向观察，不消除此阻塞，也不授予敏感写权限。
- **显示与读回（W12、S01.01/.04、G16.02）**：游戏内 QAM 顶部约 40 px 的遮罩断层；亮度/音量首帧显示 `0%`，未证明硬件值确为零；云冲突卡片的长中文时间戳被截成“2026年10月4日, 1…”。面板可用和取消默认焦点不等于这些问题已修，留给同状态实屏复测。

## Wave 9 实机回填

来源：Wave 11B 派单转述的 Odin 3 QA 记录，测试包 `aurora.wave9`（`f350dfc0`）。以下不是本次文档编辑重跑的结果；未随派单交付逐帧原始数据、日志或截图的项目按摘要列出，不推及未覆盖条件。

- **显示（W09.01）**：`DSI-1 @ 120 Hz`，《TUNIC》240 帧：平均 8.327 ms、P99 8.332 ms、最大 8.333 ms，超过 12.5 ms 为 0；空载 240 帧：平均 8.325 ms、掉帧 0。派单提到既有 KWin 基线，但未给出相同《TUNIC》负载、采样方式和帧间隔记录。[第二十二轮](#2026-12-17-第二十二轮实体屏稳态补测)所载是 `kwin_wayland` +《VVVVVV》的资源数据和零呈现帧；不能拿来作这一对照。本地同机对照归档 `bench-kwin-home.json` 与 `bench-kwin-vvvvvv.json` 也只采到 12 / 2 个 `planes_fb_changes` 间隔（首页 / VVVVVV 标题），不是 TUNIC 逐帧样本。W09.01 仍受阻；不从这些间隔推断端到端延迟、零拷贝或功耗。
- **窗口与退出（W11.01–.03、G01.01–.05、G06.03–.04）**：《The Witness》（210970，SD，Proton 11 CachyOS ARM64）出现 344×372 的 `floating_con`（`tag=proton-game`）；在 Aurora 全屏前台可见，主游戏随后全屏，退出数秒内返回 Aurora 全屏。《TUNIC》（553420，本机 Win64 DX11）可无边框全屏游玩，出现 `Request::Hello`，退出无残留。该摘要未区分首页与详情入口，也不复验每项库来源或详情页定位。《VVVVVV》仍出现 `type=con, fs=0`、960×1080 平铺分屏；由 Wave 11 slot-01 复测，不用其他两款的结果销项。
- **官方 Steam 交接（G03.01–.05）**：《Toukiden 2》（551730）命中 Steam DRM 确认，默认焦点在取消，没有私自启动官方 Steam。仅补充这条实际路径，迟到、重复和重试仍引原有证据。
- **输入与稳定性（G09.01–.06、G09.09、S06.01–.06）**：InputPlumber 切 `ds5` 后设备识别为 `DualSense Wireless Controller`（VID 054c、PID 0ce6），随后还原原目标。此条不等于重测死区、映射、长时内存或着色器负载。
- **单游戏覆盖（S04.11）**：QAM 性能页单游戏配置与 6 层 Vulkan implicit layer 有实机观察；缺两款游戏连续切换前后的有效配置和还原日志，保持受阻。
- **连续睡醒（S07.10）**：Wave 6（`2b4ea523`）由原生电源菜单连续两次睡眠、自动唤醒；[里程碑记录](odin3-2026-12-21-progress.zh-CN.md#wave-8-milestone)确认 `suspend_stats/success: 3 → 4 → 5`、`fail=0`。仅此细项通过，不推及下载、音频或所有唤醒条件。
- **Wave 11 复测边界**：G10.01/G10.04 仍需实体菜单键、Guide+X；G11.01/.02 缺真游戏输入样本，G11.03–.06 既有通过仅限隔离回环。P02a–c 的授权弹窗按 Wave 11A slot-04 的权限分层跟踪，缺附屏等行保留原条件。P07 的历史通过仅限只读面板与零写入；真实配置变更及 P09b.03 跟踪 Wave 11A slot-04、11B slot-05（后端）/06（审计），须显式批准、回读并恢复后再签。外部显示、缺失外设等无新实证的项不动；未提供的子工单号不猜测。

## 2026-12-19 收尾：普通退出和窗口归属

- 15:54（北京时间）：临时测试 `7e7edc56` 的 Home 菜单返回原焦点、普通主题页两级返回后，同一次开机恢复 `69c01a0d`。未改变主题或测试真 Wi-Fi。
- 16:58（北京时间）：在 `69c01a0d` 从 Aurora 首页选中《VVVVVV》，进入原生标题，用游戏自身确认退出。窗口消失约 0.27 秒后，原 Aurora 同一窗口自动回到前台全屏；未重启或切到官方 Steam。未见 urgent 标记，保留 W11.02 历史变体的复验要求。未进入玩法或存档操作。
- 18:42（北京时间）：在新建、仅回环的 ARM64 离屏 Sway 中，匿名目标窗稳定获焦后真实抓帧，同名的另一扇窗自然获焦后，守卫按窗口和进程身份拒绝旧目标。隔离环境已清理，原实体会话不变，未向实体发送按键。该结果不证明实际游戏输入、实体截图入口或持续直出。

完整范围、后续条件与 [12 月 19 日交接](archive/odin3-2026-12-19-handoff.zh-CN.md)相连；静置或跨页直出仍须同一物理输出、呈现与实际翻页逐帧对证，不能用一次截图或启动器平面快照替代。

## 先研究再实现

最终采用[独立 Wayland 会话](odin3-wayland.zh-CN.md)。[合成器对照](archive/odin3-compositors.zh-CN.md)以 KWin 为基线，优先考察 Sway，先比较功能与原生直出，再看帧时间和延迟，结果接近时选择功耗更低的方案。主界面由 Aurora 的 Rust 客户端绘制并检查原生 Wayland 句柄。可选 Xwayland 只为兼容应用服务。原 Gamescope 会话保留作比较和回退，不纳入最终依赖。

逐项对照[启动与 Steamworks](archive/odin3-launch-research.zh-CN.md)、[输入与动作层](archive/odin3-input-research.zh-CN.md)、[键盘与语言](archive/odin3-keyboard-research.zh-CN.md)、[快捷菜单与插件](archive/odin3-decky-research.zh-CN.md)。先记录公开约定和设备现状，再写实现、故障用例与实测结果。闭源内部行为和推断分开标记。

## 待测清单与执行顺序

先覆盖尚未执行的场景，再批量修复，随后只复测失败场景。所有失败项通过后再做整体回归。下表单独追踪已测出问题的场景，保留原始结果，不重复计算 118 项总数。某个步骤失败时，同一编号下的其他未测步骤仍可继续。

| 待复测场景 | 关联项目 | 批量修复后的验收条件 |
| --- | --- | --- |
| 退出游戏后空工作区 | W11 | 启动器带请求注意标记时仍自动全屏返回，不借助外部操作 |
| 主菜单失效与键盘组合键 | G10、W14 | 短暂全屏的原生游戏能被识别，菜单与按键回交正常，组合键打开键盘。自动发键接口异常另记，不替代实体键结果 |
| 直出丢失 | W15 | 分别核对静置与跨页返回后的零拷贝反馈和显示平面 |
| Xwayland 手动切焦后半屏（已闭环） | G06、W08 | [Wave 14–15 回填](#wave-1415-实机回填)：VVVVVV 稳态全屏与退游还原已验收；W08 已补同窗连续 flip/翻页记录。两项移出待复测范围，保留本行作历史索引。 |
| 卸载确认滚出视野 | L10 | 展开时确认范围与取消按钮均可见，默认焦点安全，取消不改动安装 |
| 愿望单详情与发现队列 | N01 | 逐项核对缺失详情、失败提示和队列响应 |
| 激活框和聊天表情 | N02、N04 | 检查返回键关闭及表情显示，保留取消和未发送草稿 |
| 市场挂单加载、费用不可用 | N07 | 核实服务可用性、重试与费用预览，费用未知时继续禁售 |
| 插件轮询与权限弹窗 | D03、P02c、P03a、P04a、P06d、P06e | 区分拒绝、单次许可和超时。检查面板退出、上报状态和设置回退，不默认授予长期权限 |
| 自定义快捷方式报错 | L05、G02a | 工作目录或文件丢失时提供中文修复提示，保持参数边界 |
| 性能配置未送达游戏 | S04 | 对照全局与逐游戏设置、实际启动变量、已加载图层、游戏帧率和输出模式 |
| 下载失败与暂停状态 | L08 | 在可用的下载环境检查传输、暂停中失败、详情与队列状态和恢复 |
| 游戏截图无回执 | G17、G12 | 核对 SDL/EGL 及 Vulkan 下快捷键、图层、文件与相册 |
| Tech Collections 无法预览 | P08 | 已登录时可获取正确的账号上下文并预览，不写回官方收藏 |
| Vela 状态刷新 | D03、P09a | 单次许可到期或被拒绝时准确说明状态，保留正确的游戏目标与恢复入口 |
| 预览副本异常退出残留 | A06 | 清理可确认归属的失效临时预览，不影响正在运行的实例 |

### 2026-12-17 首次回填的失败项索引

按[小功能编号](odin3-features.zh-CN.md)追溯结果。下表保留首版 30 条失败记录，包括先前待复测表未单列的历史异常。一个问题可能影响多条功能。修复后在明细和对应场景中补记结果，保留原始证据。

| 复测方向 | 首次回填失败编号 | 检查重点 |
| --- | --- | --- |
| 会话与资源 | A05.02、A06.03、W11.02、G06.03 | 独立会话重进亮屏、临时副本清理、自动聚焦、切回全屏 |
| 呈现与输入 | W15.03、W15.04、W17.09、G10.01、G10.04 | 分开测跨页与静置直出、交换链清理、主菜单与键盘组合键 |
| 本地化与安装 | C05.05、C05.06、L08.02、L08.03、L08.06、L10.06 | 错误翻译、双库传输、暂停失败后的状态、卸载确认可见性 |
| 游戏运行 | G01.05、G17.01、S04.03、S04.04 | Steamworks 初始化、截图回执、性能变量、帧率浮层 |
| 商店和社交 | N01.09、N02.04、N04.08、N07.06 | 愿望单详情、返回退出激活框、表情、挂单加载 |
| 插件 | D03.04、P02c.01、P04a.01、P05a.02、P06d.01、P08.01、P09a.03 | 许可轮询、服务连接、图层上报、收藏预览与状态刷新 |

## 2026-12-17 第三十二轮实体屏 Wave 32 与非破坏补测

按 A/B 流程将全绿 Wave 32 里程碑包 `8bbda04` 并行部署至 `.aurora-iso-r11-8bbda04/Aurora/`（完整保留 `.aurora-iso-r10-7fc87de/` 与 `.aurora-iso-r9-8806de2/`，通过 3 分钟冒烟与 `odin3-host-check` **5/5 通过**；并续期双 4 小时内存态 QA 保活锁 `187669`/`187670`），全轮实测新增 **6 项通过（`605 -> 611/842`，`72.6%`）** 并通过 Wave 32 全部验证；8/8 Steam VDF、29/29 云存档与 SDK、`perf_profiles.json`、`mihomo` 与 `running_config.yaml` 100% 一致，`/run/vela-npu/power/` 零写入，`decky-grants` 保持 `"records":[]`，`ZERO_RESIDUAL_435790`、`ZERO_PANEL_DPU_ERRORS`、`CLEAN_NO_TMP_R32`、`ZERO_RESIDUAL_TEST_PROCS`：

- **Wave 32 实机全通过（`W32-A`/`W32-C`/`W32-E`）**：大屏 `商店` 顶栏新增直达 `♡ 愿望单` 胶囊，6,548 项愿望单 `<= 1.00 s` 出首屏交互、`<= 2.00 s` 首屏名称与价格就绪（`正在加载... (49 / 6548)`），30 条有界分页（`1 / 219` ↔ `2 / 219`）与桌面端渐进加载正常（记 1 条非阻塞 P3 翻页首焦落回 `全部` 筛选芯片）；`SteamGameMode` 下 `支持`/`社区新闻`/`兼容性运行时` 与电源弹窗无双焦点框且 `#0e141b` 背景干净，随后无损切回 `极光默认`。
- **`L07.05` microSD 实装不回落到机身**：向 `2 · 附加游戏库 · EG8Y7` 实装《10 Second Ninja X》（`#435790`，307.3 MB）至 100%（`StateFlags "4"`），确认 manifest 与 308 MB 文件 100% 落于 `/run/media/armada/EG8Y7/steamapps`、机身零残留且未改写 `libraryfolders.vdf`，经 Aurora UI 卸载后双盘 `ZERO_RESIDUAL_435790`。
- **Decky 非破坏实机补测（`P01b.08`、`P03a.01`、`P03a.02`、`P09a.06`、`P09b.04`）**：`Decky Clash ARM64 1.3.4` 触发 `Geo 文件 -> 重新安装` 时被根权限门禁拦截（默认聚焦 `< 拒绝`），取消后 `mihomo` 与配置零变动（`P01b.08`）；`Armada Emulation 0.1.2` 单次只读放行 `check_updates`/`get_catalog` 后完整展示模拟器目录（`ARMSX2`/`Azahar`/`BigPEmu` 等）与已装状态（`Steam ROM Manager ✓`）（`P03a.01`/`P03a.02`）；`Vela 0.25.1` 只读核验双帧生成冲突横幅（`LSFG-VK + SGSR / Vela`）+ NPU 只读保护条（`P09b.04`）及快速网格（`关闭 原生 ✓`/`CuNNy 均衡`/`CuNNy HQ`）与自动目标识别 `Tunic.exe`（`P09a.06`），`/run/vela-npu/power/` 零写入。

## 2026-12-17 第三十一轮实体屏 Wave 30-31 验收

按 A/B 流程将合体全绿 Wave 30（`COLR` v0/v1 矢量彩色 Emoji）+ Wave 31（`W31-A` 单 `AtomicU8` `STEAM_API_SEEN` 锁存）里程碑包 `7fc87de` 并行部署至 `.aurora-iso-r10-7fc87de/Aurora/`（保留 `.aurora-iso-r9-8806de2/` 与 `.aurora-iso-r8-2ca7b01/`，带 `AURORA_ODIN_SESSION=1` 与 `XAUTHORITY` 启动），通过 3 分钟冒烟（终态运行 21m58s 零异常）与 `odin3-host-check` **5/5 通过**；一次性实屏转绿全部 **6 项剩余非 Sway 失败项（`599 -> 605/842`，`71.9%`，失败项 `15 -> 9`，非 Sway 代码失败项清零）**，并全部通过 Wave 30 抛光项；全轮 8/8 Steam VDF、15/15 `TUNIC`、4/4 `VVVVVV`、6/6 `Megabonk` 云存档与 2/2 `~/.steam/sdk64/` SHA-256 100% 一致（仅 `Megabonk` 自身本地 `config.json` 写入一次无害分辨率项），`/run/vela-npu/power/` 零写入，`decky-grants` 保持 `"records":[]`，`ZERO_PANEL_DPU_ERRORS`、`CLEAN_NO_TMP_R31`、`ZERO_RESIDUAL_TEST_PROCS`：

- **`N04.08` `COLR` v0/v1 + `CPAL` 矢量彩色 Emoji（`W30-A`）**：确认 `~/.cache/aurora/linux-fonts-v3.tsv` 命中 `/usr/share/fonts/google-noto-color-emoji-fonts/Noto-COLRv1.ttf`，实屏清晰渲染 Unicode 15.0/15.1 全彩矢量 Emoji（🦊🩷🩵🪿🪻🫨🪼），豆腐块清零。
- **`S04.04`、`G12.01`、`G12.05`、`G12.08`（`W31-A` `STEAM_API_SEEN` 锁存实机验证）**：《TUNIC》（`#553420`）与《Megabonk》（`#3405340`）均成功完成 `Request::Hello` 与 `libVkLayer_aurora_overlay.so` 挂接、标题屏稳定驻留且 **零 `carries Steam DRM` 误报**；在《TUNIC》120 FPS（8.4 ms）实屏完整验证 MangoHud GPU/CPU/帧时浮层（`S04.04`）、原生 Vulkan `Shift+Tab` 叠加层（`G12.01`）、游戏内 `成就`（`0/36` 及全球解锁率，`G12.05`）与 `好友` 面板（`群聊 · 25`、`游戏中 · 85–86`，`G12.08`）。
- **`P08.01` `Tech Collections 0.1.3` 只读预览与还原**：从 `管理插件` 第 1 行临时显露后，仅授一次性只读 `dataset []` 与临时收藏读取权限，实屏完整预览 12,295 项库匹配分类（`升频技术: 236`、`DLSS SR: 192`、`DX12: 153`、`FSR 1–4`、`XeSS SR: 65`），未触碰任何导入/写回并干净还原隐藏态（`已隐藏 : 1`，8/8 Steam VDF 零改动、`"records":[]`）。
- **Wave 30 抛光全通过（`W30-B`）**：`设置 -> 游戏录制` 2 行包裹提示留白充裕零顶裁；桌面愿望单侧栏 `您的排序` 与 `不限平台` 简中化零英文残留；干净退回 `极光默认` 大屏主页。

## 2026-12-17 第三十轮实体屏 Wave 29 验收与栈帧定位

先续期双 4 小时内存态 QA 保活锁（`systemd-inhibit` PID `96186` + `kde-inhibit` PID `96187`，零永久系统改动、全程不触发 `s2idle`），再按 A/B 流程将全绿 Wave 29 里程碑包 `8806de2` 并行部署至 `.aurora-iso-r9-8806de2/Aurora/`（完整保留 `.aurora-iso-r8-2ca7b01/` 与 `.aurora-iso-r7-72bfdab/`），通过 3 分钟冒烟（终态运行 21 分钟零异常）与 `odin3-host-check` **5/5 通过**；全轮 36/36 基线文件（7+ Steam VDF、15 份 `TUNIC`、2 份 `VVVVVV`、8 份 `Megabonk`、2 份 `~/.steam/sdk64/`）SHA-256 100% 一致，`/run/vela-npu/power/` 零写入，`decky-grants` 保持 `"records":[]`，`ZERO_PANEL_DPU_ERRORS`、`CLEAN_NO_TMP_R30`：

- **`W29-B` 长按 `Guide`（550ms）快捷键面板实机通过**：在 `SteamGameMode` 主页经 `/dev/uinput` 虚拟手柄长按 `BTN_MODE >= 550ms`，实体屏清晰弹出 8 组全简中 **`STEAM 快捷键`** 提示板，松开即消失且正确抑制误开左侧主菜单，随后干净还原 `极光默认`。
- **`W29-E` Decky 商店公网 DNS 防护实机通过**：`QAM -> Decky -> 管理插件 -> 安装插件（商店）` 在 fail-closed `PublicOnlyDnsResolver` 下正常只读拉取在线插件目录，零安装、零触碰 `Odin3 NPU Power 0.1.1`。
- **`P08.01` `Tech Collections` 管理行实机确认**：逐行下移确认 `插件顺序` 下方第 1 行即为 `Tech Collections 0.1.3`（`已启用并隐藏`）且完整暴露 `在插件列表中显示` 开关（零写 Steam VDF；待下轮临时显露完成只读匹配预览并还原）。
- **精确定位 `W29-F` 次级根因（阻塞 `S04.04`/`G12.01/05/08`）**：经 `STEAMINRUST_STEAMCLIENT_LOG` 实抓《TUNIC》（`553420`）真机栈帧证实：前两次 `CreateInterface(SteamClient017/020)` 均正常看到 `steam_api64.dll`（`drm=false`），51ms 后第 3 次因 Unity IL2CPP `GameAssembly.dll` 经 `steam_api64.dll` 尾调用 `SteamInternal_CreateInterface` 令 `steam_api64.dll` 脱离栈回溯而被误判 `offender=gameassembly.dll`。排入 Wave 31 增加 `STEAM_API_SEEN` 进程期锁存（真实 SteamStub 在游戏 OEP 与 `steam_api64.dll` 加载前执行，零绕过 DRM）。

## 2026-12-17 第二十九轮实体屏 Wave 26-28 验收

按 A/B 流程将全绿 Wave 26+27+28 里程碑包 `2ca7b01` 并行部署至 `.aurora-iso-r8-2ca7b01/Aurora/`（完整保留 `.aurora-iso-r7-72bfdab/Aurora/` 秒回退；全程不触发真实 `s2idle` 休眠），通过 3 分钟冒烟（`03:17`，`Adreno 830`，全程运行 45 分钟零崩溃）与 `odin3-host-check` **5/5 通过**；实机转绿 **2 项历史失败项（`597 -> 599/842`，`71.1%`，失败项 `17 -> 15`）** 并一次通过 Aurora 电源防休眠治本与 Wave 28 全部抛光项；全轮 34/34 基线文件（7 份 Steam VDF、15 份 `TUNIC`、2 份 `VVVVVV`、8 份 `Megabonk`、2 份 `~/.steam/sdk64/`）SHA-256 100% 一致，`/run/vela-npu/power/` 零写入，`decky-grants` 保持 `"records":[]`，`ZERO_PANEL_DPU_ERRORS`、`CLEAN_NO_TMP_R29`：

- **Aurora 自身电源防休眠治本（w26/w1 + w26/w6 + P1-01/P1-02/P2-1）**：`设置 -> 电源` 动态切换 `5 分钟 <-> 永不休眠` 实时写入 `power_sleep_policy.json`；`systemd-inhibit --list` 确认 Aurora 进程持有 `idle` `block` 与 `sleep` `delay` 抑制锁（Polkit 优雅回退），D-Bus `org.freedesktop.PowerManagement.Inhibit.HasInhibit == true`；同时验证 `主菜单 -> 电源 -> 系统电源` 中的 `睡眠` 按钮保持可用未被自锁（仅只读查验、`Esc` 退出）。
- **历史失败清零（N01.09、L08.03）**：`N01.09` 实测 6,548 项真实愿望单分批拉取 6,159 项封面/价格/标签与 499 款促销，零 HTTP 429 阻塞；`L08.03` 实测向 1 TB microSD（`/run/media/armada/EG8Y7`）下载《10 Second Ninja X》（`9.4 MB/s`，峰值 `10.1 MB/s`，零 403）并干净取消清理。
- **Wave 28 抛光与阶段三抽检全通过（W28-A/B/C）**：`QAM -> 系统` 与 `设置 -> 游戏录制` 均如实提示 `录制不可用：系统缺少 GStreamer pipewiresrc 插件`；`设置 -> 显示` 干净展示 `出厂默认 · 120Hz 56 / 60Hz 2006` 零原始 `{:?}`；`SteamGameMode` QAM 呈现单底栏、紧凑垂直居中 Wi-Fi 卡片（含 SSH 活跃防误开飞行模式提示）、高对比聚焦墨色与 `P1-04` 右栏垂直焦点（`Right -> Down×2 -> Left`），且 `设置 -> 互联网`、个人资料、Decky 商店目录只读巡检正常并干净还原 `极光默认`。
- **定位两项可落地根因（排入 Wave 30）**：① `N04.08` 实查奥丁 3 `/usr/share/fonts/` 仅预装 `Noto-COLRv1.ttf`（`COLR`/`CPAL` 矢量彩色字体，无 `CBDT`/`CBLC` 位图字体），需在 `crates/ui/src/theme.rs` 补齐 `COLR`/`CPAL` 渲染；② `P08.01` 逐行遍历 `管理插件` 末行仍止于 `Wine Cellar 0.1.7`，`已隐藏: 1` 的 `Tech Collections` 未露出取消隐藏行。

## 2026-12-17 第二十八轮实体屏历史失败复测

继续在 `72bfdab`（`kwin_wayland` 120 Hz `DSI-1`，双保活锁 `5988`/`7518` 稳定在线）上复验 15 项历史失败条目，实机转绿 **9 项（`588 -> 597/842`，`70.9%`，失败项 `26 -> 17`）**，并定位 1 处高价值 ARM64 Proton/FEX 实机根因；全轮 7/7 Steam VDF、15/15 `TUNIC`、2/2 `VVVVVV`、8/8 `Megabonk`、2/2 `~/.steam/sdk64/` SHA-256 100% 一致，`/run/vela-npu/power/` 零写入，`decky-grants` 保持 `"records":[]`，`perf_profiles.json` 已还原，`ZERO_PANEL_DPU_ERRORS`、`CLEAN_NO_TMP_R28`、`ZERO_RESIDUAL_TEST_PROCS`：

- **性能变量与单游戏覆盖（S04.10、S04.03）**：实屏切换 `TUNIC`/`VVVVVV` `使用单游戏配置` 并验证 `perf_profiles.json` 持久化与还原；实查 `VVVVVV` 进程 `/proc/<pid>/environ` 确认完整注入 `AURORA_PERF_OVERLAY=detailed`、`MANGOHUD=1`、`MANGOHUD_CONFIG` 与 `LD_PRELOAD`。
- **自定义封面与错误中文化（L05.08、C05.05、C05.06）**：在隔离 `--demo --separate`（零触碰真实 `shortcuts.vdf`）实屏验证添加/编辑非 Steam 快捷方式均暴露 `自定义封面` 入口、失效路径弹出纯简中 Toast；在 `unshare -Urn` 对挂起 `127.0.0.1:1337` 实屏验证 Decky 超时提示纯简中无英文泄漏。
- **真实 Decky 插件只读链路（D03.04、P02c.01、P04a.01、P06d.01）**：单次只读授权后，`Armada Control 0.1.0`（拒绝 setter、零轮询弹窗轰炸）、`Armada Store 0.2.0`（加载 5 大分类目录、零权限循环）、`LSFG-VK + SGSR`（即刻显示 Vela 待命 / 2× FP16 / SGSR 2.0 / 120Hz，不再卡“连接中”）均实屏通过；`Wine Cellar 0.1.7`（`P05a.02`）正常绘出 UI 并清晰提示独立端口后端受限；`Tech Collections`（`P08.01`）安全计入 `已隐藏: 1` 且零写 VDF。
- **定位 P0 实机根因（阻塞 S04.04、G12.01/05/08）**：`TUNIC`（`553420`）与 `Megabonk`（`3405340`）均成功挂接 `libVkLayer_aurora_overlay.so`（`1920x1080`）并完成 `Request::Hello`，但约 40 ms 后 `crates/steamclient/src/lib.rs:238-254`（`steam_drm_check`）在 ARM64 Proton/FEX 栈回溯中因仅查首帧并将无 PE 模块帧 `Some(None)` 判为 SteamStub DRM，误发 `Request::SteamDrm` 提前退出游戏。已立即置顶排入 Wave 29 `W29-F` 修复。

## 2026-12-17 第二十七轮实体屏 Wave 25 与 SteamGameMode 验收

在全绿 Wave 25 里程碑包 `72bfdab`（独立并行目录 `.aurora-iso-r7-72bfdab/Aurora/`，完整保留 `.aurora-iso-r5-df03993/` 与 `.aurora-iso-r6-605857d/` 双旧包；双保活锁 `5988`/`7518` 稳定在线零断连）上完成 3 分钟冒烟（`03:25`，`Adreno 830`）、`odin3-host-check` **5/5 通过**，实机转绿 **3 项历史失败项（`585 -> 588/842`，`69.8%`，失败项 `29 -> 26`）** 并完成 Linux 原生 `steamclient.so` 与阶段三 `ActiveSkin::SteamGameMode` 8 大页面真机验收；全轮 7/7 Steam VDF、15/15 `TUNIC`、2/2 `VVVVVV`、2/2 `~/.steam/sdk64/` 文件 SHA-256 100% 一致，`/run/vela-npu/power/` 零写入，`decky-grants` 保持 `"records":[]`，`ZERO_PANEL_DPU_ERRORS`：

- **`A1` Linux 原生 `steamclient.so` + `P02a.07` 退游还原**：`VVVVVV`（`70300`）经 `bwrap --ro-bind` 挂载 `linux-steamclient/x86_64/steamclient.so`（零改 `~/.steam/sdk64/`），实机日志确认 `game 70300 (pid 33961) connected to Aurora's steamclient` 与 `Request::Hello attached`；运行期 `/run/armada/perf-state.json` 精准绑定游戏子进程 PID 并在退游后干净清除 `override`（`P02a.07` 转绿）。
- **`G17.01` 非 Vulkan 截屏 + `N05.05` 通知 Toast + `B-01` 媒体库 `ffmpeg` 缩略图**：`Guide+RB` 成功保存 Wayland 截图并在实体屏弹出 `截图已保存 / 大屏幕` Toast（`G17.01`/`N05.05` 转绿，测试图已清理）；媒体库成功通过 `ffmpeg` 渲染录屏缩略图（验证 `B-01` 修复生效，临时片段已删）；同时实机定位 `A6` 录制后端缺少 GStreamer `pipewiresrc` 插件（留待下波探测与回退补齐）。
- **阶段二通用 Decky/系统面板 & 阶段三 `ActiveSkin::SteamGameMode` 8 页真机验收**：`odin3-planes --samples 3` 返回 3 组 `stable: true`；Decky 冲突提示、生命周期安装入口与系统设置页正常渲染；`SteamGameMode` 主页/左菜单/库/详情/QAM/设置/OSK/社区市场 8 页在 150% DPI 下清晰、单焦框、无裁切并干净还原至 `极光默认`（记录 3 处轻微 UI 抛光项待下波优化）。

## 2026-12-17 第二十六轮实体屏硬骨头与修复验收

在全绿 Hard-6 里程碑包 `605857d`（独立并行目录 `.aurora-iso-r6-605857d/Aurora/`，保留 `.aurora-iso-r5-df03993/` 秒回退；`kwin_wayland` 120 Hz `DSI-1`；启用内存态双保活锁 `systemd-inhibit` + `kde-inhibit` 零断连）上完成 3 分钟冒烟、`odin3-host-check` **5/5 通过**（含 `replayed_service`），并实机转绿 **18 项阶段一核心硬骨头与历史失败项（`567 -> 585/842`，`69.5%`）**；全轮 7/7 Steam VDF、10/10 `TUNIC`、2/2 `VVVVVV` 存档 SHA-256 100% 一致，`/run/vela-npu/power/` 零写入，`decky-grants` 保持 `"records":[]`，`ZERO_PANEL_DPU_ERRORS`、`CLEAN_NO_TMP_R26`、`ZERO_RESIDUAL_TEST_PROCS`：

- **Hard-① Steam CDN 403 修复（L08.02、L08.06）**：在 `Decky Clash ARM64`（UID-0 `mihomo`）在线状态下自动优选 `dl.steam.clngaa.com` / `st.dl.eccdnx.com`，实测速率最高 **`14.8 MB/s`**，零 403 循环、零 `PausedFailure`，队列与详情干净完成至 100%。
- **Hard-⑤ 《TUNIC》`SteamAPI_Init()` 与回环 `steamclient64.dll`（G01.05）**：Proton 11.0 ARM64 下进入 `LaunchMode::Aurora`，单层挂接 `libVkLayer_aurora_overlay.so`，宿主收到 `Request::Hello (app_id=553420, loopback-tcp)`，`Player.log` **零** `[Steamworks.NET] SteamAPI_Init() failed`，安全拦截 DRM 提示（默认聚焦`取消`），10/10 存档零改动。
- **Hard-⑥ 云存档冲突闭环（G16.01–G16.05）**：隔离 Mock-Cloud E2E（零真实账号/CM/VDF 触碰）下识别混合冲突 + 仅本地文件、默认聚焦 `Cancel`、启用“使用云端并先备份本地”、生成原子 `BackupReceipt`（`manifest.json` + SHA-1）并保留仅本地文件，一键回滚精准还原冲突前 SHA-1。
- **Decky 实机与历史修复（D02.04、P09a.03、N07.06/09/10、N01.07、N01.15、S02.07、N02.04、L03.09）**：`D02.04` 隔离 `unshare -Urn` 精准识别非 Decky 占用；`Odin3 NPU Power 0.1.1`（`只读`、零写入）、`Vela 0.25.1`（零权限/SteamUI 报错）、`Tech Collections 0.1.3`、`Decky Clash ARM64 1.3.4`（零策略拦截）实机正常；社区市场 3 页零 `404`、探索队列翻页、商店详情零解析错、蓝牙开关实屏一致并还原、CD-Key 弹窗 `Esc` 关闭、动态收藏只读筛选全部通过。
- **留待跟进观察（N04.08）**：好友昵称中部分 Unicode Emoji 在大屏字体回退栈中仍显示豆腐块 `□`，排入下一波字体回退修复。

## 2026-12-17 第二十五轮实体屏稳态补测

继续在 `df03993`（`armada-plasma-session` / `kwin_wayland` 120 Hz `DSI-1`）上稳态推进 15 项未测阶段一条目，**8 通过 / 1 失败 / 6 受阻（`559 -> 567/842`，`67.3%`，未测降至 `32` 项，几乎全部为 Hard-6 关联项）**；全轮 `ZERO_PANEL_DPU_ERRORS`、5 份 Steam VDF 与 `VVVVVV` 存档 SHA-256 100% 一致、`/run/vela-npu/power/` 零写入、`decky-grants` 零永久授权、`CLEAN_NO_TMP_R25`、`ZERO_RESIDUAL_TEST_PROCS`（另如实披露：`W17.08` 探针期间一次误触 `SPACE` 令 `TUNIC` 10 槽自动存档轮转新增 1 份 `251 B` 槽位，其余 9 份未动）：

- **8 项全部通过（W17.08、W06.01、W06.04、W21.06、P06a.06、P06a.07、P06a.09、P06d.06）**：原生 Wayland（Aurora）与 XWayland（`VVVVVV`/`TUNIC`）跨接口输入均正常无卡键；非 Gamescope 下 QAM `FSR` + 锐度 `3/5` 注入 `WINE_FULLSCREEN_FSR=1` / `STRENGTH=2` 实屏渲染清晰并还原；非 Gamescope 夜间模式 `3400K` SDR 暖色滤镜零 DPU 报错并还原；`TUNIC` 同开 `60 FPS` + 详细 HUD + `FSR` + 锐度时游戏/Vulkan 覆盖层/QAM 控制均 100% 响应并还原；`LSFG-VK + SGSR` 单次只读许可核验分区作用域、配置重置守卫、`lsfg-vk.dll` 就绪及退出重开单次许可立即失效重询（默认 `< 拒绝`、`decky-grants` 保持 `"records":[]`）。
- **1 项失败登记（P02a.07）**：`VVVVVV`（`70300`）与 `TUNIC`（`553420`）均复现 `/run/armada/perf-state.json` 将 `"override.pid"` 绑定为 Aurora 主进程 PID 而非游戏 PID，导致游戏干净退出后 `"override"` 持续残留直至 Aurora 自身退出（已排入 Wave 24 根因修复）。
- **6 项受阻登记（W17.10、G08.10、S07.09、W06.02、S05.09、W06.05）**：`DSI-1` 双接口硬件 `HDR: incapable` 且未安装 `VK_LAYER_HDR_wsi`（隔离 `ENABLE_HDR_WSI=1` 无崩溃）；`gpio-keys-paddles` 被 InputPlumber 屏蔽且未导出背键能力；PipeWire 实测 `VVVVVV` → 扬声器 `ERR=0` 零欠载，但主观人耳听感无法经 SSH 验收；启用实时 LSFG-VK 补帧与插帧计数需改写配置受非破坏红线约束。

## 2026-12-17 第二十四轮实体屏稳态补测

继续在 `df03993`（`armada-plasma-session` / `kwin_wayland` 120 Hz `DSI-1`）上稳态推进 15 项未测阶段一条目，**8 通过 / 1 失败 / 6 受阻（`551 -> 559/842`，`66.4%`，未测降至 `47` 项）**；全轮 `ZERO_PANEL_DPU_ERRORS`、5 份 Steam VDF 与 `TUNIC`/`VVVVVV` 存档 SHA-256 100% 一致、`/run/vela-npu/power/` 零写入、`decky-grants` 零永久授权、Steam 截图计数保持 `67`、`CLEAN_NO_TMP_R24`、`ZERO_RESIDUAL_TEST_PROCS`：

- **8 项全部通过（W06.03、S05.08、W06.06、G09.04、G13.05、G13.07、C02.06、P05a.06）**：`TUNIC` QAM `60 FPS` 限帧实测注入 `AURORA_PERF_FPS_LIMIT=60` / `fps_limit=60` 并稳定锁定 `DXVK 60 FPS / 16.7ms`，切回无限制立即恢复 `120 FPS / 8.3ms` 并还原；详细性能 HUD 实时输出帧时间与绿线曲线；旋转内屏 `1920x1002` `TUNIC` Vulkan 覆盖层 4/4 点击坐标精确命中（成就/笔记/截图/关闭）；`VVVVVV` ↔ QAM 及 `TUNIC` ↔ 覆盖层往返切焦输入持续响应；`管理 Toukiden 2` 只读准确列出 `DLC (13)` 体积与开关；好友页与覆盖层实时显示 `游戏中 (39)` 及 Rich Presence（如 `正在玩 Unturned · In Menu`）；100% 无网隔离 `--separate` 卡片 `×` 成功移除虚拟测试账号并清空 `accounts.json`；`Wine Cellar 0.1.7` 拒绝本机只读连接后优雅展示重开再询提示并稳定落回 `Manage`。
- **1 项失败登记（N05.05）**：通知全开且非免打扰时，`TUNIC` 按 `F12` 后台成功落盘截图并入队 Toast，但游戏画面上方 `+0.5s`/`+1.2s` 均未弹出可见通知浮窗，仅打开覆盖层「截图」页才见提示（待纳入游戏内 Toast/覆盖层通知修复）。
- **6 项受阻登记（S03.05、S03.07、G09.07、C02.05、N02.10、P10.08）**：`kscreen-doctor -o` 实证 `DSI-1` 硬件 `HDR: incapable` 与 `Vrr: incapable`，Aurora 如实呈报 SDR 未伪造开关；Plasma 会话未拉起 `xb360` 目标导致仅见 `deck-uhid` `/dev/hidraw0`（`SDL_GetGamepads()==0`，待独立 Sway 会话复测震动）；`C02.05` 需真实登录态且红线禁退真实账号；`N02.10` 受只读商店区域过滤约束；`P10.08` 触发多插件冲突需改写多插件实机配置超出只读红线。

## 2026-12-17 第二十三轮实体屏稳态补测

继续在 `df03993`（`kwin_wayland` 120 Hz `DSI-1`）上稳态推进 14 项未测阶段一条目，**14/14 全部通过（`537 -> 551/842`，`65.4%`，仅剩 `62` 项未测）**；全轮 `ZERO_PANEL_DPU_ERRORS`、5 份 Steam VDF 与 `TUNIC`/`VVVVVV` 存档 SHA-256 100% 一致、`/run/vela-npu/power/` 零写入、`decky-grants` 零永久授权、`CLEAN_NO_TMP_R23`、`ZERO_RESIDUAL_TEST_PROCS`：

- **Proton 叠加层、Vulkan 截图、聊天隔离、多游戏焦点与热键恢复（G12.02、G17.02、G12.04、G06.05、W14.02）**：`TUNIC`（Proton 11.0 ARM64）实机挂载 `libVkLayer_aurora_overlay.so`（`1920x1002`）`Shift+Tab` 原生渲染叠加层；`F12` 成功写入非黑 `1920x1002` Vulkan 截图与缩略图（已归档并清理）；游戏内聊天只读核验双好友草稿严格隔离零误发；同时运行 `TUNIC` + `VVVVVV` + `Aurora` 多窗口焦点切换与干净退出零残留；组合键中途断开 `LSHIFT` uinput 后 `InterceptMode=0` 即时恢复正常响应。
- **稳态长跑、负载响应与返回主页（S06.02、S06.05、S06.06）**：`VVVVVV` 连续稳态运行 60 秒无卡死；`TUNIC` Proton Vulkan 高负载期间 `F2` QAM 与 `Shift+Tab` 叠加层即时响应；`Alt+F4` 退出后焦点干净回落至 Aurora 首页且零孤儿游戏进程。
- **回执/交接守卫与 Decky 目标隔离（G03.04、G03.05、G04.06、D03.07、D03.08、D03.09）**：在完全隔离无网（`unshare -rn`）`--separate` Aurora + 空 `loginusers.vdf` 下验证重复确认仅触发 1 次、交接失败干净回退提示「官方 Steam 启动失败：Toukiden 2」且重按不复用过期授权（零启动真 Steam）；实屏 `QAM -> Decky -> Vela 0.25.1` 只读核验 `Toukiden 2`（`551730`）→ `VVVVVV`（`70300`）目标即时切换且无过期串扰；隔离 `--separate` 非 Steam 快捷方式准确向 Vela 传递 `R23 Dummy Shortcut`（零写 Steam VDF）。

## 2026-12-17 第二十二轮实体屏稳态补测

在 `df03993`（当前实屏 `armada-plasma-session` / `kwin_wayland` 120 Hz `DSI-1`）上稳态推进 16 项未测条目（全轮 `ZERO_PANEL_DPU_ERRORS`、5 份 Steam VDF SHA-256 100% 一致、`/run/vela-npu/power/` 零写入、`decky-grants` 零永久授权、`CLEAN_NO_TMP_R22`、`ZERO_RESIDUAL_TEST_PROCS`、`VVVVVV` 真实存档零改动）：

- **12 项全部通过（`525 -> 537/842`，`63.8%`）**：
  - **多合成器、直出解释与回退保护（W09.02、W09.03、W08.06、W06.08、W14.04、G02a.06）**：实测 `kwin_wayland` + `Aurora` + `VVVVVV` 稳态资源（CPU 95.4% 单核当量、总 `VmRSS 1,149.5 MiB`）；`wayland-info` 核验 `wp_presentation v2`（`CLOCK_MONOTONIC`）与 `--odin-kwin-telemetry` 计数器对齐且 0 呈现帧不误判直出；QAM 性能页清晰展示 `合成器: Wayland` 与 `直接扫描输出: GPU 合成 · 1080×1920`；隔离 `--separate` + `ENABLE_HDR_WSI=1` 下显示颜色页明确呈现 HDR 保护回退单位矩阵提示；异常终止隔离 `controller-guard` 后 `InterceptMode` 保持 `0` 且 `F2` 响应正常；隔离无效 `compat_tool` 配置在兼容性页即刻提示「已保存的兼容性选项不适用于当前安装」并默认聚焦「自动」。
  - **游戏内叠加层全套面板（G12.03、G12.06、G12.07、G12.09、G12.10、G12.11）**：原生非 Vulkan `VVVVVV` 运行中明确提示「游戏内覆盖层未连接。独立窗口可能被全屏游戏遮挡」；实屏打开叠加层验证「游戏概览」（时长/成就/快捷链接）、「指南」（搜索/排序/指南卡片）、「笔记」（临时输入并回删零改存档）、「📌 置顶」切换及「透明度滑块」下调与还原，全部干净关闭返回游戏。
- **失败与受阻登记（N07.09、N07.10 失败；W09.01、S08.08 受阻）**：`社区市场` 只读页（`求购订单` 与 `市场历史记录`）零交易入口但实时拉取均返回 `Steam answered 404 Not Found`；`W09.01` 受限于独立 `--odin-kwin-telemetry` 不附着外部 `kwin_wayland` 会话、`S08.08` 受限于在线 CDN `no HTTPS content servers` 与非破坏性测试边界。

## 2026-12-17 第二十一轮实体屏稳态补测

继续在 `df03993`（Sway Vulkan 120 Hz）上稳态推进 15 项主测 + 4 项加测未测条目（全轮 `ZERO_PANEL_DPU_ERRORS`、5 份 Steam VDF SHA-256 100% 一致、`/run/vela-npu/power/` 零写入、`decky-grants` 零永久授权、`NO_1337_CLEAN`、`CLEAN_NO_TMP_R21`）：

- **14 项全部通过（`511 -> 525/842`，`62.4%`）**：
  - **启动回退与虚拟输出守卫（A05.04、A05.05、W23.03、W23.04）**：隔离 `start-aurora-sway` 沙箱验证首次失败切 stock Sway、连续 3 次失败触发 anti-boot-loop 并干净移交桌面回退；`bwrap` 仅渲染节点虚拟探测明确标注 `HEADLESS-1`/`Virtual-0`/`scope:virtual`，0 呈现帧下 `direct_scanout_active:false` 不误判直出。
  - **按需组件加载、Proton 参数与显示还原（G01.06、W17.07、P10.07、P10.09）**：实机启动 `VVVVVV` 仅走 FEX 原生 Linux（`/proc/maps` 零 Proton/Wine）；实机启动 `TUNIC` 核验 `/proc/environ` 完整收到 Aurora/Proton ARM64 显示与性能变量；全程 `DSI-1` `hdr:false` 与 120 Hz/旋转一致，退出游戏后焦点与 `/etc/armada` 配置哈希 100% 还原。
  - **在线重连、断网提示、手柄映射与插件边界（G01c.07、S02.09、G09.06、G09.09、P06a.08、P09b.10）**：CM 断线后自动重连 `ESTAB :27025` 且好友/商店持续可用；`unshare -Urn` 无网隔离清晰显示「连接错误」与重试入口；「设置 → 控制器」互换 A/B 与高摇杆灵敏度即时生效于页脚与 Xbox 360 实时遥测并还原基线；`LSFG-VK + SGSR` QAM 中文界面清晰渲染无乱码；`Vela 0.25.1` 默认`< 拒绝`且未显式确认零发送（`NO_VELA_REPORTS_DIR`）。
- **受阻登记（P09b.09；加测 P03b.04/05、P04b.05/06）**：`Vela 0.25.1` 报告脱敏预览仅在挂载游戏结束后出现待发报告，超出只读范围；加测 `Armada Emulation`/`Armada Store` 验证了逐次 root 权限弹窗与零永久授权，但 `Armada Store` 自动化方向键触发干净切回桌面会话，遵守安全红线未手动重启 `sddm`。

## 2026-12-17 第二十轮实体屏补测

继续在 `df03993`（Sway Vulkan 120 Hz）上开展 14 项未测阶段一条目实屏验收（全轮 `ZERO_PANEL_DPU_ERRORS`、5 份 Steam VDF SHA-256 100% 一致、`/run/vela-npu/power/` 零写入、`NO_1337_CLEAN`、所有开关还原并干净回到主页）：

- **11 项全部通过（正式突破 `60%` → `511/842`）**：
  - **云存档、通知与 Auto-HDR（G15.05、G15.06、G15.09、N05.06、N05.07、S03.06）**：逐游戏关闭云存档零误报零上传且严格单一同步方（复原为开）；通知去重正常、`请勿打扰` 跨重开 QAM 持久生效并复原；开关夜间模式后系统 Auto-HDR 配置 100% 保持原样。
  - **隔离 Decky 鉴权/断线恢复、零凭据登录、下载队列与 Wine Cellar 保护（D02.05、D02.07、C02.03、L08.13、P05b.05）**：在隔离 `unshare -Urn` 网络命名空间模拟 127.0.0.1:1337（零干扰宿主 1337 端口）验证认证失败提示与断线后手动刷新恢复；隔离登录未勾选记住凭据零落盘；下载队列持久化恢复正常；`Wine Cellar 0.1.7` 一次性只读视图下使用中 Proton 工具严格保护。
- **失败与受阻登记（D02.04、L08.14、P05b.07）**：`df03993` 将非 Decky 服务占用 1337 端口误报为认证失败（已在 Wave 22 `w22_9` 中精准修复待新包复测）；`L08.14` 需启动多 GB 实盘下载并退会话、`P05b.07` 需删除实机工具故受只读安全约束受阻。

## 2026-12-17 第十九轮实体屏补测

继续在 `df03993`（Sway Vulkan 120 Hz）上开展 14 项未测阶段一条目实屏验收（全轮 `ZERO_PANEL_DPU_ERRORS`、5 份 Steam VDF SHA-256 100% 一致、`/run/vela-npu/power/` 零写入、`NO_1337_CLEAN`、限帧与权限清理还原并干净回到主页）：

- **13 项全部通过（正式突破 `500/842` 大关）**：
  - **输入与离线/分支（C08.14、L10.03、G02a.04）**：密码/令牌框 OSK 禁用拼音仅留 `EN`/`RU`；《VVVVVV》管理页「版本与测试版」只读列出分支并 `Esc` 安全取消；`unshare -Urn` 离线隔离预览清晰提示「以离线模式启动」及顶栏「Steam 离线」徽章。
  - **运行时兼容工具、限帧注入与包装器单次注入（G05.03、S04.05、P06c.04、P10.04、P10.05、P10.06）**：实测《VVVVVV》运行子进程 `/proc/<pid>/cmdline` 为 `/usr/bin/FEX` + `odin3-fex-wayland.json` 与 UI 完全一致；QAM 设定 `45 FPS` 后子进程 `/proc/268568/environ` 实测注入 `AURORA_PERF_FPS_LIMIT=45` 与 `MANGOHUD_CONFIG=no_display,fps_limit=45` 并干净还原；单次注入包装器、保留原始启动参数与运行环境变量、瞬态域隔离零触碰系统进程。
  - **Decky 持久许可/撤销与未启动回退（D03.05、D03.06、D02.03、D02.06）**：对 `LSFG-VK + SGSR` 的 `get_panel_state` 授予「始终允许」后重开不再重复弹窗，随后于「管理插件 → 已保存的权限」撤销清空记录后弹窗立即恢复；断网隔离预览清晰提示无法连接 Decky Loader 并回退显示本机已安装 9 插件。
- **部分失败与只读根因补充（L03.09）**：静态 Steam 收藏夹与本机收藏夹均只读正常工作，但缺少动态收藏夹规则与只读限制提示（排入 Wave 22 补齐）；另只读日志实证 `Tech Collections` 位于 `loader.json` `hiddenPlugins` 且 `Decky Clash ARM64` 后端健康无崩溃（均已在 Wave 21 中精准修复）。

## 2026-12-17 第十八轮实体屏补测

继续在全绿新构建 `df03993`（Sway Vulkan 120 Hz）上开展阶段一复测、阶段二实机功能与通用 Decky 插件审计（全轮 `ZERO_PANEL_DPU_ERRORS`、`/run/vela-npu/power/` 零写入、`1337` 端口关闭后 `NO_1337_CLEAN`、5 份 Steam VDF SHA-256 100% 一致，蓝牙与夜间模式还原并干净回到主页）：

- **阶段一与阶段二实屏通过项（A06.03、S02.08、阶段二显示色彩与夜间模式、Odin3 NPU Power 0.1.1 只读监测）**：隔离 `--separate` 预览实例在 `SIGTERM` 退出后 `PreviewCleanup` 完全清理临时目录（`A06.03` 通过）；QAM 飞行模式在 SSH 期间严格只读守卫不中断网络（`S02.08` 通过）；系统电源重启/关机确认弹窗正常拉起并 `Esc` 安全取消（`S08.08` 解除旧会话锁定待测下载失效分支）；**阶段二显示色彩与夜间模式**实屏生效（QAM 开关实时应用 `3400K` Tier-2 暖色滤镜、零 DPU 报错且不改 Auto-HDR，设置页完整暴露色域/鲜艳度/色温/夜间模式并安全还原）；`Odin3 NPU Power 0.1.1` 显式只读徽章展示实时 NPU 温度/整机功耗且 `/run/vela-npu/power/` 零写入。
- **新发现实机待修项（转入 Wave 21 根因清剿）**：`S02.07`（QAM 开启蓝牙实际已解锁 `hci0` 与 `bluetoothctl Powered: yes`，但 UI 提示 `无线状态更改未确认。` 停留在关闭）、`N02.04`（大屏幕补齐原生 CD-Key 激活弹窗）、`N04.08`（聊天中文清晰但 Unicode 表情空白缺字且缺表情预览）、手柄虚拟目标选择器及设置/管理页状态一致化、`odin3-host-check` `replayed_service` 失败、`Decky Clash ARM64 1.3.4` 隔离 WebView 停止、以及 `Tech Collections` 未列在 `QAM -> Decky` 8 插件中；另 `N01.09` 商店详情反序列化与设置页网络/时钟同步诊断 UI 已在 Wave 19+20 修复待新包复测。

## 2026-12-17 第十七轮实体屏补测

切换至全绿 ARM64 CI 新构建 `df03993`（Run `49924309780`，通过自删除一次性会话钩子热切换，未改动任何永久启动项；冷启动至大屏幕首帧 `3.27s`，全轮 `ZERO_PANEL_DPU_ERRORS`，5 份 Steam VDF SHA-256 零变动，实测收官后复原默认皮肤并干净回到主页）：

- **历史失败项复测通过（S04.09、L10.06、N03.09；另验证退出恢复与库存聚焦）**：QAM 性能页 `锐度`（`0/5`–`5/5`）调节与复原正常；《VVVVVV》管理页卸载确认弹窗完整可见、默认聚焦「✕ 取消」并安全取消；大屏幕好友页 `游戏中 (19)` / `在线 (84)` 可折叠分组生效；退出《VVVVVV》后自动秒回 Aurora 主工作区 1 且 InputPlumber 复原 `ProfileName="Default"`、`InterceptMode=0`；库存页方向键下移正常聚焦物品条目。
- **阶段三「Steam 游戏模式」皮肤热切换实屏验收通过**：`设置 → 外观 → 界面皮肤` 免重启实时切换 `Aurora 默认 ↔ Steam 游戏模式`，实屏核验主页轮播、游戏库网格、左侧滑出 Steam 菜单、右侧带竖向图标轨 QAM 与双栏设置，并记录 10 项像素级视觉/QoL 精修清单（含首页切回滚动偏移、左侧菜单底栏轻微裁剪、150% DPI 游戏库 4 列右侧留白与双层焦点框、Toast 避让底栏、好友折叠箭头缺字等）转入 Wave 20 统一精修。
- **新包 `df03993` 仍失败项定位（N01.15、N01.07、N07.06、G17.01、G01.05）**：商店详情因 Steam 字段返回字符串 `"1"` 触发 `expected u32` 反序列化失败；探索队列长期停留在加载态；原生只读市场页挂单加载报 `无法加载你的挂单`；`F12` 与 `Guide+RB` 截图无提示无新增文件；《TUNIC》经 Proton ARM64 启动被归为 `NoSteam` 致 `SteamAPI_Init()` 失败——已全部交由只读根因分析线程定位并排入 Wave 20 修复。

## 2026-12-17 第十六轮实体屏补测

沿用 `c009c82`、Sway Vulkan、内屏 120 Hz（核对 `journalctl -k -b 0` 零面板/DPU 报错，全轮 5 份 Steam VDF SHA-256 零变动，所有修改项复原并干净回到主页）。本轮为 `c009c82` 收官轮次，以下为专职测试线程实屏验收的独立子步骤记录：

- **允许撕裂开关、缺失译图回退、兼容工具与 Wine Cellar 检测及截图删除确认防误删（S04.07、C11.06、P05b.06、G17.05）**：QAM 性能页 `允许画面撕裂` 切换生效并正确展示 `2 项运行时环境变量` 与「不改动 Auto-HDR / NPU 功耗」提示，随后还原；《Portal 2》创意工坊长标题省略、缺失封面的深蓝占位卡片及非中文条目详情回退渲染完好；《Toukiden 2》与《VVVVVV》兼容性检测正确识别全局默认 `GE-Proton10-34` 及原生 Linux FEX 提示，QAM `Wine Cellar 0.1.7` 严格执行「本机只读连接」一次性授权弹窗且零写入；媒体库截图删除确认框默认聚焦「✕ 取消」，`Esc` 安全取消后 16/16 真实用户截图完好无损。
- **旧构建 `c009c82` 失败与受阻项登记（S04.10、S04.11、S08.08、G05.04）**：旧构建 `c009c82` 下《VVVVVV》详情页与运行期 QAM 性能页均未暴露逐游戏配置开关（`S04.10` 失败并阻塞 `S04.11`），已在绿构建 `df03993` 中修复待复测；PID `2762` 沿用早期系统电源安全锁定导致 `S08.08` 暂受阻，切换 `df03993` 重启会话后即可复测；实机所有兼容工具均完整存在且只读禁删导致 `G05.04` 受阻。

## 2026-12-17 第十五轮实体屏补测

沿用 `c009c82`、Sway Vulkan、内屏 120 Hz（核对 `journalctl -k -b 0` 零面板/DPU 报错，全轮 5 份 Steam VDF SHA-256 零变动，所有修改与临时收藏夹清理还原并干净回到主页）。以下为专职测试线程实屏验收的独立子步骤记录：

- **扫码刷新、性能提示/邻近缩放、Decky 短连接共存与导航音效实路由（C01.06、S04.06、S04.08、D02.08、C05.07、S09.10）**：隔离 `--separate` 临时 XDG 扫码页自动轮换并触发「获取新二维码」干净重连 CM 零落盘；QAM 性能页 `刷新率目标`（`自动 ↔ 60 Hz`）与 `缩放滤镜`（`线性 / 邻近 / FSR`）切换生效并复原；Decky 打开/关闭前后 `ss -tn | grep 1337` 均零常驻连接，不抢占官方前端槽；「设置 → 游戏内叠加界面 / 通知」中文完整无漏译；`pactl subscribe` 实测导航音效 `sink-input` 实时路由至默认 PipeWire 输出 `#63`。
- **本机收藏夹持久化与禁止写回 Steam（P08.07、P08.08）**：创建临时本机收藏夹 `r15-tmp-coll` 重开确认落盘 `~/.config/steaminrust/local-collections-<USER_STEAMID>.json` 且双账号 `sharedconfig.vdf` SHA-256 零变动，测试后删除还原。
- **旧构建 `c009c82` 缺口如实登记（N01.15、S04.09、L05.08）**：商店详情无平台/兼容徽章、QAM 性能页无锐度滑条、非 Steam 快捷方式无自定义封面入口——上述三项均已在新构建 `df03993`（`92764c8` / `fdb4a48` / `f00329d`）中实现，待新包实机复测。

## 2026-12-17 第十四轮实体屏补测

沿用 `c009c82`、Sway Vulkan、内屏 120 Hz（核对 `journalctl -k -b 0` 零面板/DPU 报错，全轮 5 份 Steam VDF SHA-256 零变动，所有修改项还原并干净回到主页）。以下为专职测试线程实屏验收的独立子步骤记录：

- **断网重试与零忙等退避、30+ 切页稳态内存（C01.08、S06.04、S06.03）**：在 `unshare -rn` 零网络隔离副本登录页点击「获取新二维码」干净重试无崩溃，10 秒断网期平均 CPU 仅 **`0.20%`**（零忙等）；实机连续 30+ 次主页/库/商店/好友/设置/QAM 切换后，Aurora `VmRSS` 由 `1057932 kB` 峰值 `1117148 kB` 回落至精确基线 **`1057932 kB`**（净增长 `0 kB`）。
- **摇杆死区实测生效、Decky 排序持久化、Clash 日志脱敏与语言刷新（G09.05、D04.07、P01a.08、C10.08）**：调高左摇杆死区 `15% → 25%` 后，原始 `X +0.20` 归零为 `X +0.00`、`X +0.50` 映射为 `X +0.33`，随后复原 `15%`；在 QAM Decky 管理页上移 `Vela` 一位，关重开 QAM 且落盘至 `~/homebrew/settings/loader.json` 确认持久，随后复原；审计 `journalctl --user -b 0` 与全部 5 份 Clash 日志零明文订阅/密码/Token；切换 `简体中文 → English → 简体中文` 界面文案刷新完整并复原。
- **游戏内叠加层缺口复现（G12.01、G12.05、G12.08）**：`c009c82` 旧构建运行《VVVVVV》标题页时 `Guide` / `Guide+A` 未拉起游戏内覆盖层（仅标记 workspace `9001` urgent），退出游戏后停在黑屏 workspace `1` 需手动切回（均已在新构建 `fd5b60b` 中由 `d9ebc3f` / `r16-agy7` / `r17-agy8` / `r17-agy9` 修复，待新包实机复测）。

## 2026-12-17 第十三轮实体屏补测

沿用 `c009c82`、Sway Vulkan、内屏 120 Hz（核对 `journalctl -k -b 0` 零面板/DPU 报错，全轮 5 份 Steam VDF SHA-256 零变动，所有开关还原并干净回到主页）。以下为专职测试线程实屏验收的独立子步骤记录：

- **手柄全键/摇杆/扳机实屏测试（G08.05、G08.06、G08.07、G08.08、G08.09）**：在「设置 → 控制器 → 手柄输入测试」实屏验证 `LB`（`BTN_TL`）按下/释放、左右摇杆四向极值 `±1.00` 及精准回中 `X +0.00 Y +0.00`、左右扳机越过 `10%` 阈值线性输出（`50% → 45%`、`100% → 100%`、`0% → 0%`）。
- **长按连发与互换 A/B 实操（G08.11、G08.13）**：持续按住下方向键 1.2s 平滑连滚 8 项且松手立即停止无卡滚；开启「互换 A 和 B 键」后实操验证 `B` 确认、`A` 返回，测试后恢复关闭并核验原键位复原。
- **Guide 组合键与连按去重、逐游戏显示偏好持久化（G10.03、G10.05、W17.06）**：主页焦点在《VVVVVV》「开始游戏」时按 `Guide+A` 直接打开快捷菜单且零误启游戏；100ms 连按 `Guide` / `Guide+A` 无崩溃无双层叠加且焦点完好；切换《VVVVVV》显示偏好为 `使用 Xwayland (X11)` 重进确认落盘至 `app.ron`（`odin_display_per_app`），随后还原为 `优先原生 Wayland`。

## 2026-12-17 第十二轮实体屏补测

沿用 `c009c82`、Sway Vulkan、内屏 120 Hz（核对 `journalctl -k -b 0` 零面板/DPU 报错，全轮 5 份 Steam `sharedconfig.vdf` / `localconfig.vdf` / `shortcuts.vdf` SHA-256 零变动，测试后干净回到大屏主页）。以下为专职测试线程实屏验收的独立子步骤记录：

- **断网本地拼音与无缓存提示、扫码取消零落盘（C09.05、C04.06、C01.07）**：在 `unshare -rn`（`lo DOWN` 零网络能力）与临时 XDG 目录运行隔离副本：进入离线模式库搜索拼音输入 `he` 完整呈现本地多音字候选（`he 1/9 | 和 合 河 喝 何 > RB`）且零新写词库/历史文件；无缓存空 XDG 时清晰给出断网原因提示；在线扫码界面按 `Esc` 取消后零凭据文件落盘。
- **兼容声明、旧收藏只读隔离与非 Steam 快捷方式导入（L02.08、L03.08、L04.05、L04.06、L04.07）**：启用 `Steam Deck · 已通过验证` 筛选时明确展示「系统匹配和 Steam Deck 评级不能证明游戏可在这台设备上运行」免责声明；旧 Steam 收藏夹呈只读筛选条与 `本机收藏夹` 严格隔离；从 Steam 仅选 2/5 项快捷方式导入（同 `PeanutsNative.AppImage` 不同参数正确拆分为 2 项），重进导入列表自动去重不覆盖元数据，清理后 `shortcuts.vdf` SHA-256 不变。
- **工坊语言实时刷新、截图定位路径、客服外链确认与手动更新策略（C11.05、G17.04、G02a.07、A07.06）**：切界面语言 `简体中文 → Русский → 简体中文` 时《Portal 2》创意工坊内容实时刷新为俄文并完整恢复；《Toukiden 2》截图路径复制与磁盘实体文件一致；《Toukiden 2》Steam 客服弹出默认焦点为「取消」的外部浏览器确认框、取消后零启动官方 Steam；「设置 → 系统」确认为 `更新 · 仅手动更新`，无静默下载或重启。

## 2026-12-17 第十一轮实体屏补测

沿用 `c009c82`、Sway Vulkan、内屏 120 Hz（核对 `journalctl -k -b 0` 零面板/DPU 报错，全轮 Steam VDF SHA-256 零变动）。以下为专职测试线程实屏验收的独立子步骤记录：

- **不同游戏配置隔离（G05.08）**：将《VVVVVV》启动选项设为 `123` 并重开确认保留；进入《Dementium II》管理页确认启动选项为空（严格隔离）；清空《VVVVVV》测试启动项后复核 4 份 Steam `sharedconfig.vdf` / `localconfig.vdf` SHA-256 完全不变。
- **切界面语言保持游戏独立语言（C10.06）**：切换界面语言 `简体中文 → Русский → 简体中文`，复核《VVVVVV》单游戏语言始终保持 `英语 / Английский / 英语` 不受界面语言覆盖。
- **拼音多音字、非首词提交与切字段清空（C07.08、C07.09、C08.11）**：虚拟手柄在库搜索 OSK 输入 `he` 正确显示 `he 1/9` 多音字候选（`和/合/河/喝/何`）及 `> RB` 翻页；选中第 2 候选（非首词）`合` 按 A 成功提交并清空候选栏；未提交拼音 `gy` 在关闭重进字段后彻底清空，零文本泄露。
- **后台分页完整（L01.08）**：切换至 `全部 (13569)` 连续滚动 60+ 行跨多页加载卡片与封面流畅、无丢项或卡顿，测试后切回 `已安装 (121)`。
- **通知隐私开关与关闭归还输入（N05.08、N05.09）**：在「设置 → 通知」与 QAM 通知页核对「隐藏聊天预览」开关切换并还原；关闭 QAM 通知页后立即按方向键成功移动主页焦点，零输入卡死。
- **商店探索队列、好友分组与社区市场缺口确认（N01.07、N03.09、N07.09、N07.10）**：`c009c82` 大屏商店尚无探索队列入口（已由 `r8-agy5` 补齐）、好友页为平铺在线列表无分组筛选（已由 `r6-agy4` 补齐）、库存「我的挂单」报错且顶栏向下焦点未落入库存区（已由 `r5-agy4` 与 `r10-agy5` 修复）、社区市场跳外部浏览器尚无原生只读页（已由 `r8-agy5` 补齐）。
- **DLC 管理、图片缓存隔离清理与兼容前缀管理（L10.01、L10.09、L10.10）**：只读核对《DmC Devil May Cry》管理页 `DLC (4)` 完整列出 4 项体积与开关及「应用 DLC 更改」；「设置 → 存储空间」显示 `图片缓存: 268.5 MB` 并提供与游戏/存档隔离的「清除图片缓存」；《DmC》「兼容性与运行时 / 兼容性」展示 `Windows x86 (经由 Proton + FEX)`、单游戏 Proton 选择器、`Steamworks` 兼容层与 `PROTON_ENABLE_WAYLAND` 独立开关（不写回 Steam 全局配置）。
- **本机截图预览与禁止自动上传（G17.03、G17.06）**：打开《Toukiden 2》截图库加载 `1 / 15` 缩略图与轮播预览，按确认键干净进入全屏预览与「退出全屏」；操作栏仅提供本机共享/排序/路径/删除，零自动云端上传。
- **断网隔离恢复与失败原因提示（A06.05、A06.07）**：使用 `unshare -rn` 零网络命名空间与临时 XDG 目录运行隔离副本：含只读会话快照时提供「以离线模式启动」并成功进入本地缓存库；全新临时 XDG 目录时明确提示中文断网原因（「连接错误 — 请先在此电脑上联网登录一次，才能使用离线模式。」）与重试入口，退出后隔离进程与临时目录全部清零。

## 2026-12-17 第十轮实体屏补测

沿用 `c009c82`、Sway Vulkan、内屏 120 Hz（背光 `2048`，核对 `journalctl -k -b 0` 零面板/DPU 报错）。以下为独立可核验子步骤实屏记录，不冒充整项通过：

- **回退包实际启动（A03.06）**：在独立临时 XDG 目录内于现网 Wayland 会话（`wayland-1`）启动保留的回退包 `aurora.prev`（`7316d08`，59 MB AArch64 ELF，`--demo --offline`），正常同步 4 套主题并由 SDL3 枚举 `Xbox 360 Controller (045e:028e)`，稳定运行至 `SIGTERM` 退出并自动清理临时目录，现网会话零受影响。
- **菜单开闭帧间隔对比（W05.03）**：经 `/dev/dri/card1` `DRM_IOCTL_WAIT_VBLANK` 各采样 120 帧对比：开菜单前 `p50=8.322 / p95=8.326 / p99=8.327 ms`（`drops=0`）、QAM 展开中 `p50=8.323 / p95=8.327 / p99=8.328 ms`（`drops=0`）、关闭菜单后 `p50=8.322 / p95=8.326 / p99=8.326 ms`（`drops=0`），零面板/DPU 报错。
- **游戏崩溃释放手柄（W14.03）**：启动 SD 卡原生 Wayland《VVVVVV》后以 `SIGKILL` 模拟进程异常崩溃，立即核对 InputPlumber `InterceptMode` 保持 `0`、`/dev/input/event12` 仍由主进程 `aurora` 干净持有、零游戏残留进程，且 `F2` / `Esc` 开关 QAM 即时响应。
- **登录遮蔽与禁拼音（C01.09、C08.12、C08.13）**：在独立临时 XDG 登录实例中实屏核对（未输入真实凭据，退出即删临时目录）：账号框直出 `test` 禁拼音组词；密码框输入严格遮蔽为 `•••••`；密码框唤起屏幕键盘仅提供 `EN` / `RU` 切键，无拼音候选栏。
- **首页线程级负载（S05.06）**：确认物理屏位于 Aurora 首页空闲态（无游戏运行、`ZERO_PANEL_DPU_ERRORS`）采样 `aurora`/`sway` 全 31 线程 2.01 秒瞬时 CPU：`aurora` 主线程 `1.50%`、`tokio-rt-worker` `0.50%`，其余 29 线程（含 `sway`、`gamepads`、`pads-linux`、`bp-sys-ctrl`、`bp-nav-sound` 等）均为 `0.00%`，无后台忙等。
- **好友资料页（N03.10）**：在好友列表进入一名在线好友并选择「查看个人资料」，正常加载头像、Steam 等级、当前游玩卡片、发送消息 / 在 Steam 上查看 / 复制 SteamID 入口及游戏/徽章/评测计数（已脱敏，未发消息），`B` 返回至首页。
- **QAM 系统页蓝牙/飞行模式缺口记录（S02.07/S02.08）**：实屏核对 QAM 系统页（背光 `50%`、Wi-Fi `DD426 (98%)`、电池 `100%`、输出 `Speaker playback`），当前页面尚未展示蓝牙开关与飞行模式状态行，留待后续开发补齐。

## 2026-12-17 实体屏补充与剩余条件

**收尾状态**　截至北京时间 02:35，实机运行构建 `c009c82`。Aurora 首页独占全屏，默认启动入口仍为 Steam。无游戏分组、官方客户端、测试副本或测试计时器残留。手柄拦截为 0，网络正常，最近三分钟未见面板错误。保留正式会话。此轮只记录结果，未修改运行代码，未将局部成功计入整项通过。

**排查顺序**　优先处理退出黑屏、焦点与输入回交，再查下载 403、性能参数和直出，随后处理插件授权与账号上下文、商店及界面问题。403 原因未定。修复后仅复测失败场景，全部通过后再整体回归。

- **A06、N04、W14**。在内屏用临时目录、单独一份主程序和三项离线预览参数启动第二实例。进程未映射 WebKit 或 htmlsurface。演示商店明确显示离线不可用，仍可打开九项演示库和详情。在虚构联系人对话中留下未发送草稿，离开再进仍在。仅强制结束测试副本后，原账号窗口自动全屏获焦，Xbox 360 设备持有者从两个 Aurora 进程回到原进程，拦截模式 0。副本退出后遗留一个临时预览目录，已连同测试副本清理。此结果不覆盖实际网页请求失败、更新中断或官方会话恢复。
- **G15、W17**。《428》有云配置，界面列出两个文件。《Bomb Chicken》本地应用元数据没有 ufs 块，管理页从兼容性直接进入更新，无云同步按钮。后者的 Proton Wayland 开关由关闭改为开启，退出重进后仍开启，已恢复关闭并再次核实。未启动两款游戏。
- **D04**。Tech Collections 下移、重载、禁用均默认选中取消。分别取消后核对 Loader 设置的规范化 JSON 摘要相同。后端手动顺序只记录四项，界面展示九项，未将补全后的顺序覆盖到原列表。

### 尚未整项通过的 70 项

每项只按主要剩余条件归组一次。这里不增加通过数，也不将已有失败改记为从未执行。

| 下一步需要的条件 | 编号 | 尚缺证据或阻塞原因 |
| --- | --- | --- |
| 独立桌面和受控系统恢复 | A04 A05 A06 | 独立桌面控制器归属、启动失败恢复及中断更新的回退副本 |
| 显示和功耗对照 | W05 W06 W08 W09 W21 S03 S05 | 外接显示设备、同负载多会话采样、输入到显示的延迟与独立功耗测量、特效并用的逐帧反馈 |
| 已观察到窗口或输入异常 | W11 W14 W15 G06 G10 | 等待批量处理焦点、直出、半屏、游戏识别和组合键后定向复测 |
| 正式游戏运行样本 | W17 C10 G01 G05 G11 G12 G13 G17 S04 S06 | Windows 游戏实际驱动、语言与工具选择、组件来源、命名框、图层、截图、成就与长时运行。现有标题测试不足以覆盖 |
| 新账号或隔离用户数据 | C01 C02 L05 G16 N08 | 登录确认、切换账号、旧收藏与封面归属、云冲突副本、儿童账号限制 |
| 可丢弃安装及可用下载源 | L08 L10 L11 G01c G02a G15 S07 | 403 阻断下载。还需可移动或卸载样本、工坊依赖、离线及卸载存储场景、受控云同步与下载休眠 |
| 真实输入或第二端 | G07 G08 G09 G14 G18 N03 N04 N05 | 多手柄、实体轴和体感、授权联机及串流对端、好友可见性、聊天与游戏内通知 |
| 在线响应和交易边界 | N01 N02 N07 | 详情及队列响应、购买送礼及退款确认前路径、市场费用。保留零交易 |
| Loader 和插件受控副本 | D03 D04 P01a P01b P02a P02b P02c P03a P03b P04a P04b P05a P05b P06a P06d P06e P06b P06c P08 P09a P09b P10 | 授权轮询、账号上下文、工具服务和写入链路仍受限。升级回滚、网络配置、硬件设置及跨插件组合需隔离样本，避免改动日用环境 |

## 2026-12-17 第九轮实体屏补测

沿用 `c009c82`、Sway Vulkan、内屏 120 Hz。以下是子步骤证据，未按整项通过计数。没有启动官方客户端、进入存档、发送消息或进行交易。

- **登录和降级（C01、A06）**。在内屏打开独立临时用户目录的第二个实例，不可用的网页助手路径被忽略。中文登录表单可关闭记住登录，打开键盘、切换 EN 到 RU 并返回。未输入账号或扫码，不据此推断验证码、网页组件完全缺失或登录成功。关闭后原窗口全屏获焦，临时目录无登录凭据，已删除。
- **非 Steam 游戏（L05、G02a）**。实际子进程按中文带空格路径、工作目录、带引号的三段参数启动，改名和编辑后收到两段新参数。目录和程序分别缺失时显示英文 `working directory not found` 和 `program file unavailable`，没有唤起 Steam。原生 es2gears_wayland 全屏样本退出后回到 Aurora。导入预览默认零选中，取消并移除自建样本后列表为零。官方 shortcuts.vdf 校验值、长度和修改时间未变。自定义封面和跨账号仍缺样本。
- **启动与输入（G05、G09）**。《VVVVVV》拒绝测试参数并以 1 退出，单独设置测试环境变量后游戏进程可见该值，清除后下一次启动不再出现。官方配置摘要未变。逐游戏 Steam 输入从启用改为禁用，离开重进仍为禁用，随后恢复启用。布局预览可见陀螺仪映射到右摇杆，取消后仍为自动。未证明实体陀螺仪响应。
- **云、成就及截图（G13、G15、G17）**。成就 0/19，切换详情能读到不同百分比。云页列出三个文件，全局与单游戏开关分别关闭再打开，待处理队列保持为空，游戏用户文件大小及修改时间摘要相同。未制造云冲突。真实标题页注入 F12 后未见截图回执，相册为空。不能由此推断所有渲染 API 的截图行为。
- **下载（L08、L10）**。SD 卡 Downwell 41.1 MB、机身 Super Hexagon Linux 22.7 MB 均在传输前遇到 HTTP 403。SD 卡 Undertale 155.5 MB 在 0% 暂停，随后转入暂停中失败，详情显示安装，下载页保留失败任务。第一次取消移除仍保留，再确认只移除样本并恢复其更新设置。三个样本没有残留清单、安装或前缀，既有等待任务摘要不变。未证明有效载荷续传。
- **Decky（D03、D04、P01a、P08、P09a/b）**。Vela 0.25.1 拒绝自动检查，仅允许一次读取设置，系统页显示 NPU 就绪、自动模式，退出后 WebKit 网络和页面进程消失。Clash 后端及 mihomo 正在运行，依次拒绝配置、订阅、仪表板、IP、版本和更新请求，没有授予 root 或读取连接详情。管理页保存权限为零。临时显示 Tech Collections 0.1.3，可见数 8 → 9。目录含 642 条，点预览报 `Steam account not ready`。原前端在 loginStore.m_strAccountName 为空时触发该提示。未同步收藏，重新隐藏后恢复 8 个。另从《VVVVVV》详情重开 Vela，请求参数正确包含 70300，单次许可后显示对应游戏及 CuNNy 选项，后续刷新显示 Not approved。未开启超分或补帧。
- **休眠（S07）**。用户级 WakeSystem 计时器预检成功，再设置 18 秒及 48 秒兜底。北京时间 02:21:41–02:22:02 首页从电源菜单进入 s2idle，02:23:46–02:24:08 在《VVVVVV》标题页经用户服务请求系统睡眠。内核成功 2、失败 0，两次均自动唤醒，网络恢复 full，未观察到面板报错。首页音量仍为 48%，游戏进程、焦点、手柄服务与 44.1 kHz 双声道流保留。键盘空格可进主菜单，正常关闭窗口后回到全屏详情。实体手柄、实际听感及下载中恢复仍待测。
- **商店（N01）**。《VVVVVV》预告片从加载转为动态画面，出现 48 kHz 双声道音频流。Esc 返回原卡片并释放音频流。截图及评测可浏览。
- **性能设置（S04）**。快捷菜单保存 30 FPS、60 Hz、允许撕裂、FPS 浮层、最近邻五项，全局配置文件与界面一致。重新启动《VVVVVV》后进程没有 AURORA_PERF_*、MANGOHUD、MESA_VK_WSI_PRESENT_MODE 或 WINE_FULLSCREEN_INTEGER_SCALING，映射中无 MangoHud。屏幕仍为 120 Hz。刷新率是提示，不能凭屏幕频率推断游戏 FPS。已核对恢复 auto/off/false/off/linear，逐游戏覆盖为空。

### 实屏负载短采样（W05、S05）

背光 3072，USB 在线、电池满，CPU 以单核 100% 计，RSS 单位 MiB。每格依次为 CPU%、RSS、GPU%。GPU 取进程 fdinfo 的 drm-engine-gpu 五秒差值，按 drm-client-id 去重。USB 输入功率每半秒取一次电压与电流乘积，列十次中位数，不能当作整机电池功耗。

| 场景 | Aurora | Sway | 前台样本 | USB 输入 W |
| --- | --- | --- | --- | --- |
| 首页 | 2.17 / 714 / 2.96 | 0.20 / 84 / 0.74 | — | 1.71 |
| 快捷菜单 | 2.57 / 714 / 3.86 | 0 / 84 / 0.69 | — | 1.62 |
| Wayland 齿轮 | 5.53 / 768 / 0 | 1.58 / 84 / 14.50 | 0.79 / 99 / 4.81 | 2.17 |
| VVVVVV 标题 | 0.20 / 727 / 0 | 6.52 / 84 / 2.20 | 95.69 / 310 / 43.30 | 9.85 |

三秒 DRM 垂直消隐时间戳，齿轮 362 个，P50/P95/P99 为 8.324/8.328/8.329 ms；标题 361 个，8.322/8.326/8.327 ms，均无跳号。设置性能档后标题 361 个，8.321/8.324/8.325 ms，游戏 CPU 96.29%、GPU 43.39%。这些是扫描周期，不能证明游戏帧时间、端到端延迟或零拷贝。外接输出未连接，Sway 内屏未启用 HDR 或自适应同步。未接入第二只手柄。

## 2026-12-17 第八轮实体屏补测

奥丁 3，内核 7.2.6，Mesa 26.3.1，Sway Vulkan，内屏 120 Hz。沿用 `c009c82`，本轮运行文件 SHA-256 为 `90f7fa727e3e1eb81fde0c82620d882affa3a267a02dd6ac70d7661dc19f2826`。通过键盘、指针和 Sway 控制实体窗口。只记录子步骤，不将整项标为通过。

- **W17、W08、G06**　SD 卡《VVVVVV》选择 Xwayland，离开再进入仍选中。启动至标题，两个 SDL 视频驱动变量均为 `x11`，窗口为 `xwayland`，全屏 1920×1080。主平面快照为 1080×1920 XR24，旋转掩码 1，未取得逐帧直出证据。用 Sway 手动聚焦 Aurora 后，两窗平铺。进入库、返回详情再聚焦游戏，游戏解除暂停并响应方向键，仍占半屏。PipeWire 同一音频流存在，未确认实际听感。退出回详情，原音频流和游戏分组消失。选择过沿用游戏设置，最终恢复优先原生 Wayland。未测重启持久性和 HDR。
- **C10**　SD 卡游戏显示英语，机身《超凡双生》显示简体中文，与安装清单一致。后者临时选择英语，预览仍为原盘、public 分支、构建 5117920，默认取消。取消并恢复保留游戏语言，两份安装清单 SHA-256 均未变化。未下载语言包。
- **G09**　全局 Xbox 开关关闭再恢复。逐游戏从启用切为禁用，重进后仍禁用，最后恢复启用。手柄与陀螺仪布局预览显示陀螺仪映射到右摇杆，当前 Xbox 360 虚拟设备显示无传感器。未应用布局或验证实际体感。
- **L10**　版本列表展示默认、测试和历史分支。首击卸载后页面跳到顶部，向下导航才看到内嵌确认区，点取消后清单摘要不变，游戏可执行文件仍在。未在真实安装上执行移动、修复或卸载。
- **L11**　通过社区搜索进入《Portal 2》创意工坊，打开作品详情，预览、标签、更新记录和订阅入口可见。未找到可验证依赖的隔离样本，未订阅或退订。
- **N03**　已检查待处理邀请、屏蔽列表、添加好友入口、最近玩家空状态。由在线切换隐身，重新打开菜单核对后恢复在线，未通过另一账号验证对外可见性。未改动好友关系。
- **P02c、P03a、P04a、P06d、P06e**　Armada Control 与 Store 在逐次允许读取后再次请求同一方法。Emulation 的目录调用涉及旧记录接管，未许可该调用，出现英文超时提示。LSFG 原面板停留在连接状态。未授予永久权限。235 份配置和 5 个 Vela 相关文件两组摘要均不变。退出菜单后网页进程已退，手柄拦截为 0，SSH 正常。实际写入与撤销仍待验收。

## 如何记录

对照[上游功能和 ARM64 入口](odin3-core-coverage.zh-CN.md)，以下清单只统计掌机游戏模式。[实体屏复测](#2026-12-15-实体屏复测)覆盖两款游戏。依赖人工修正、仅完成部分步骤或仍有接口错误的条目不计入通过数。

| 状态 | 证据要求 |
| --- | --- |
| 实机已验证 | 在指定构建和设备上做过该行动作，有可复核的观察结果。仅覆盖注明的范围 |
| 开发中 | 已有本分支实现、测试或原型，尚待在目标设备验证 |
| 未测 | 需要实测。源码中存在入口也归入此项 |
| 缺口 | 已知缺少行为，或只有部分实现。修复后需重跑相关项 |
| 明确不支持 | 写明受限原因、适用范围、用户已确认的处置方式和复核条件，不能计入通过 |

每项可独立更新。若一行包含多个动作，逐个记录结果，未全部通过前保留未完成状态。每次验证记录日期、提交号、包的 SHA-256、系统及渲染驱动版本、会话、实际启动方式、输入设备类型、操作、期望与实际、回退结果。复现失败时记录首个分歧点。变更运行库、路由、输入后端或插件后重跑受影响的旧用例。

- 不在仓库保存账号、设备地址、令牌、二维码、订阅、输入内容、原始日志、存档、未经处理的截图或本地插件审计文件。只留脱敏结果。
- **每次重启设备、重启游戏模式或切换会话前都要先问用户。** 普通测试不改默认启动项。涉及退出游戏先确认已保存。切回官方客户端也适用。
- **只有确实需要官方组件的例外游戏才可请求切换。** 每次先说明具体游戏、需要的组件、依据和影响，由用户手动选择是否允许本次切换。取消、关闭弹框和超时均不得启动。不继承上一次许可。若还需要切会话，单独说明并先取得同意。
- 导入由用户手动勾选，只写 Aurora 的本地数据。已有 Steam 快捷方式、收藏、启动参数和游戏独立语言保持原样。正常游戏存档和用户主动同意的云同步单独验收。
- 修改系统服务、校准、卸载、清理、发送报告、购买或对外发消息等有副作用的用例，先用隔离样本或取消路径验证。真实执行需获相应授权，记录可恢复的原状态。没有执行的步骤保留未测。

## ARM 游戏运行边界

日常界面、登录和后台由 Aurora 独立运行，禁止自动打开官方 Steam 界面。先核实每项功能能否按公开约定用 Rust 独立实现。只有确认重实现不被允许、已向用户说明、且官方组件本身的用法有依据时，才按需使用相应官方库或无界面组件。许可不明时保持待确认。检查子进程及实际加载的库，并核对来源。只看进程名称无法排除进程内加载，只看文件名也无法区分 Aurora 自有实现和 Valve 组件。

允许按需运行独立开源 Wine、Proton、FEX 和所需图形组件。记录实际使用的兼容层和图形组件，不为测试强制启动不需要的工具。Aurora 应继续直连 Steam 服务，保留登录、游戏库、下载、云存档、好友和成就。默认独立运行不等于离线模式。

缺文件、工具不可用、存储卡未挂载、网络异常、普通崩溃或兼容性尚未确认时，显示具体故障并允许修复或退出。不能据此将游戏归为例外，也不能借重试、链接、启动偏好或插件自动切换。用户同意一次例外不改变其他游戏和后续启动的默认路径。

## 2026-12-15 实体屏复测

[ARM64 构建 2a5005a](https://github.com/54pkp/Aurora-ARM64/actions/runs/49537374552) 使用临时的独立 Sway 会话，机器为 AYN Odin 3，运行 Armada Linux。复测时加入了 [Gamescope WSI 环境修复](../packaging/odin3/libexec/odin3-shell-graphics)并以 `--lang=zh-CN` 启动。默认登录入口未改。以下时间均为北京时间，冷启动校时前的时间按内核单调时钟记录。

| 实测步骤 | 观察结果 | 仍需验证 |
| --- | --- | --- |
| 显示恢复 | 热切换期间 DSI 初始化返回 `-110`，内屏黑屏，随后出现 DPU 提交超时。60 Hz 和 120 Hz 都有异常。重启后使用标准 Sway 和 120 Hz 内屏，至两个游戏退出未再记录这些超时。体验者确认画面和方向键流畅 | 无法从本次试验区分重启和切换渲染路径的影响。没有可比较的直出率、帧时间或输入延迟 |
| 简中与账号 | 开机时系统时间早于服务器证书生效日期，联网校时后手动重试成功。中文主界面、库和存储可见，InputPlumber 临时 Xbox 360 目标已由 SDL 打开 | 旧版语言偏好仍可能覆盖默认简中。需要验证无人工干预的开机登录 |
| 机身库《TUNIC》 | 21:15 从游戏详情启动。Proton 11.0 CachyOS ARM64、Wine Wayland、Turnip，原生 Wayland 窗口获焦。中文标题菜单和方向键有效。21:17 用户退出后回到 Aurora，游戏分组已清空 | 首轮继承的 `ENABLE_GAMESCOPE_WSI=1` 触发被遮挡的交换链错误。修复后未再加载该图层。复测期间还观察到实际游戏场景，不将本次计为严格停留在标题页的验收 |
| SD 卡《VVVVVV》 | 卡在启动约 21 秒后挂载。首次详情显示安装，手动刷新存储后识别 109 条卡上安装记录。21:19 确认原有 Linux x86-64 程序由 FEX 运行，窗口为原生 Wayland。A 键从标题进入中文主菜单，未进入存档。21:20 关闭后游戏分组为空 | 游戏和启动器一度各占半屏，需要手动分离工作区并在退出后恢复焦点。自动识别和自动全屏尚未通过 |
| 运行依赖 | 两款游戏结束后均未发现官方 Steam 主界面、steamwebhelper、steamhost 或残留游戏分组。系统原有 FEX 服务仍在 | 《TUNIC》中的 Proton 助手和游戏进程映射了系统已有的 `linuxarm64/steamclient.so`。游戏日志仍报 `SteamAPI_Init()` 失败。不能推断成就、联机、云同步或自研组件兼容性 |

若卡已挂载而游戏仍显示安装，可从设置中的「存储空间」选择「刷新存储信息」，确认原有副本后再启动。不要点安装创建第二份副本。游戏内快捷菜单、云端读写和真实应用直出均需另测。后续以实体屏验收，保留使用中的会话和原始启动入口。

### 新版实机广测

[构建 `7bc2aea`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49561785978) 的独立安装包已核对哈希。12 月 15 日 22:36 从一次性入口启动，入口自行移除，未改变默认启动项。本轮在奥丁 3 内屏记录了 86 个操作场景，58 个通过、17 个失败、8 个受阻，另有 3 项仅观察。表中对同一流程的多个步骤作了归纳。界面检查通过 Sway 发送键盘与指针事件，实体手柄按键沿用前一版的单独记录。

| 场景 | 观察 | 待解决或未证明 |
| --- | --- | --- |
| 开机与账号 | Sway 驱动 120 Hz 内屏，中文主界面 1920 × 1080。开机时未运行官方 Steam。网络未就绪，保存的账号自动登录失败。网络恢复后手动重试一次成功 | 尚未验证全自动开机入库。系统页将专用会话标成 Steam Deck 预览 |
| 双盘与原声带 | 登录后无需刷新即可看到 SD 卡 109 条、机身 13 条安装记录。库内显示 121 款已安装游戏。另有一张原声带，其 15 个音频文件位于 `steamapps/music` | 两行剩余容量末尾被截断。需将原声带作为内容单列，避免按 `common` 目录中的游戏处理。拔卡和双副本仍待验证 |
| 安装预览 | SD 卡可选，预览剩余空间与系统读数相符，取消后未产生安装清单或游戏目录。机身库反复显示存储已变化 | Btrfs 库根与 `steamapps` 同一挂载但设备号不同，同设备检查拒绝了子卷。需在保留链接、跨挂载及写前复核的前提下识别机身库 |
| 《VVVVVV》 | 通过 FEX 启动，原生 Wayland 窗口到达标题。进入全屏约 36 毫秒后撤销，全屏游戏与主界面各占 960 × 1080。手动移开主界面后可看完整标题 | 游戏退出后仍要移回主界面。仅有主平面尺寸与格式无法确认直接扫描输出 |
| 《讨鬼传 2》 | 经当次确认交给官方 Steam。依赖安装结束后继续等待，约 19 秒后出现实际游戏启动。合成器记录的小窗口初始尺寸为 1 × 1，全屏黑屏，未进入标题。正常关闭无响应，本次需人工终止游戏 | 进程日志出现内存释放错误，安装内容与公开发行清单不一致，原因未定。未改动游戏文件。退出后客户端和游戏均无残留，仍需避免在云状态未知时提前请求关闭 |
| 单次授权 | 重试再次询问，默认聚焦取消。取消后没有重新启动官方客户端 | 提示还需明确说明可能出现的官方窗口和云同步。保留每次单独授权 |
| 中文与控件 | 游戏库里选择 `nihao` 首选词「你好」，双向翻页可用。取消下一组未提交的拼音后保留已选文字。输入测试页识别到一个手柄 | 两个预置布局名未翻译。硬件肩键、游戏输入、运动传感器及菜单覆盖层仍待测 |
| 商店、社交与新闻 | 输入 `chuansongmen` 后先选「传送」，保留 `men` 并选「门」，收起键盘后可浏览搜索结果。好友在线数字一致，新闻返回时仍选中原条目，直播列表可移动焦点 | 免费价格仍显示 `Free`。本次未购买、发送消息或播放直播 |
| 电源与会话 | 退出大屏、账号和应用均默认取消，返回后保留原状态。结束时首页可用，无游戏、官方 Steam 或插件渲染进程残留 | 缺少锁定、休眠、重启及关机入口。远程查询时系统报告后三项需交互授权，须在实际会话内复核。本轮未执行电源操作 |
| Decky 原界面 | 9 个已安装，8 个可见，管理页确认另一项已隐藏。NPU Power 0.1.1 只读显示动态功耗和温度，Vela 在拒绝请求后显示原面板 | LSFG 的相同请求多次弹出。Wine Cellar 原界面可见，专用连接被宿主隔离。当前未提供可撤销的持久授权。未授权设置写入 |

12 月 16 日复核 Wine Cellar 0.1.7 的进程、已映射文件和监听套接字，确认当前用户的 x86-64 后端已由 FEX 运行。上游[管理页](https://github.com/FlashyReese/decky-wine-cellar/blob/dc0e4b96ee89ef37c4bf142df04b48ceb9dd8ecf/src/frontend/index.tsx#L17-L44)通过独立连接请求工具状态，[后端](https://github.com/FlashyReese/decky-wine-cellar/blob/dc0e4b96ee89ef37c4bf142df04b48ceb9dd8ecf/backend/src/main.rs#L195-L225)也在这条连接上接收安装和卸载任务。本次未向服务发送请求。版本列表、真实读写和异常恢复仍待验证。

先记录每个场景的失败和验收条件，再合并修复。每轮复测只执行上一轮失败项，保留此前通过的结果，阻塞项单列。失败项清零后做完整回归。单次操作成功不增加下表的整项通过数。

### 待复测的构建

[开发版 `3d44e56`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49588253192) 完成 ARM64 编译。工作流在手柄布局预览的分组序号测试失败后停止。截至停止时，Rust 测试通过 1491 项、失败 1 项、忽略 3 项，后续测试组未运行。该版本未部署。保存账号在开机早期等待网络、单次退出复核、安装位置提示、Odin 3 会话标签和窗口分离判据均有单元测试通过。

[标准版 Sway](https://github.com/54pkp/Aurora-ARM64/actions/runs/49588253118)已核对 ARM64 架构、构建输入和归档哈希。延迟自动全屏仅针对特定的 1 × 1 窗口。它不会拦截应用主动发出的全屏请求，也不能解释游戏内的内存错误。延迟全屏和移动启动器到另一工作区均需显式开启，不能由构建成功推断显示或焦点已恢复。

[构建 `6d19219`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49608074956) 已通过 Linux ARM64 工作流，修正手柄布局分组测试并本地化商店免费价格。[K06/K07 权限批次 `dd44af5`](https://github.com/54pkp/Aurora-ARM64/commit/dd44af5) 与其后的 [host-check 对齐 `608a4c6`](https://github.com/54pkp/Aurora-ARM64/commit/608a4c6) 正在修订独立复审发现的 P1 与重复按键 UI 测试夹具；打包校验步骤已通过，完整工作流尚未重新通过。本地 Btrfs、原声带、系统电源和 Sway 焦点批次也正在合并 P1 修复。K09 本机桥第一阶段已实现并默认关闭；实机只读采集确认 8887 的监听进程为 FEX 下的 `backend`、上游为 root Loader 且 Wine Cellar Python 进程环境不可读，现有归属校验需修订。以上均未部署，也不计入任何实机通过项；待 17 个失败项清零后再做完整回归。

### 第三轮内屏回归

2026 年 12 月 16 日，核对 `300253b` 的 ARM64 安装包及设备二进制后，使用一次性入口从官方游戏模式切到 Sway Vulkan。内屏 DSI-1 处于 120 Hz，默认启动入口保持不变。本次用键盘事件操作真实内屏，未验证实体扳机、触控或端到端输入延迟。

| 场景 | 内屏结果 | 证据边界 |
| --- | --- | --- |
| 从库搜索并启动 | 搜索 `vvv`，收起键盘后高亮保留。SD 卡《VVVVVV》由 FEX 运行，原生 Wayland 游戏窗口可见区域 1920 × 1080，启动器不可见 | 已到中文标题，未进入存档。未验证游戏直接扫描输出 |
| 关闭和返回 | 每 200 毫秒检查窗口树，第二次检查时仅剩已聚焦的 Aurora。详情页随后从取消启动恢复为开始游戏，游戏进程组清空 | 约 0.4 秒是观察窗口，未测精确动画时间 |
| 快捷菜单 | 系统与性能页显示当前设备，Decky Loader 3.3.1 列出 8 个可见插件，NPU Power 0.1.1 原面板为只读。退出后焦点回到兼容性按钮 | 未更改任何插件配置或游戏显示偏好 |
| 商店与新闻 | 搜索 Portal 后跳到对应库页，安装预览同时显示机身和 SD 卡剩余空间。返回取消。阅读第二条新闻后回到同一条目 | 未执行安装、订阅或付款 |
| 下载 | 一项清单请求收到 HTTP 403，下载页另有不同应用的待处理任务 | 未重放下载地址、移除任务或认定两者同源。需分别验证错误反馈和真实续传 |

本轮未将上述局部结果计为新的整项通过。退出 Aurora 后已核对官方 Steam 以手柄模式运行，临时入口已移除，Aurora 游戏进程组为零。默认启动项保持不变。

### 下一轮验收条件

| 功能 | 通过条件 | 限制 |
| --- | --- | --- |
| 下载取消 | 分别从下载页、游戏详情及队列打开确认框，核对游戏名、风险提示及默认焦点「返回」。返回后任务、进度和队列顺序不变 | 仅用已有暂停或排队任务，不确认移除。此项仅覆盖 ARM64 大屏模式 |
| 清单错误 | 分清请求码获取失败、连接失败与服务器拒绝。核对提示不含请求地址，并另行确认正常续传 | 返回 HTTP 403 的具体原因仍未知 |
| 云存档 | 用测试数据验证冲突确认期间删除记录改变会使旧选择失效。复查覆盖前每份本地备份是否完整 | 不用真实存档制造冲突 |
| 游戏内拼音 | 在支持文本输入的 Wayland 窗口中按 Guide＋X，输入 nihao。按住 RT 只选词，完全松开后再按只输入一次「你好」，关闭后游戏恢复控制 | 需用实体扳机确认 InputPlumber 实际发出的按压及释放事件 |
| 创意工坊 | 打开游戏详情的管理页，进入创意工坊动态。核对未缓存依赖的编号、父项与未知订阅状态。长列表打开详情再返回，动画结束后原项目仍可见且保留焦点 | 只读浏览，不改变订阅。样本不足时保持待测 |

### 12 月 17 日未通过项补测

使用 [`c009c82`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49835015576) 的 ARM64 主程序，沿用上轮运行库。内核 7.2.6，Mesa 26.3.1。前一次热切换触发面板初始化超时，本次通过一次性启动入口重启直进 Sway Vulkan，操作实体内屏上的大屏及 Aurora 自带桌面界面。使用键盘与指针模拟输入，不代表全程手柄可达。退出前未记录到面板或 DPU 超时。重启返回官方游戏模式时，seatd 报显示设备正忙，Gamescope 未取得 DRM master，内屏先停在开机标志后黑屏。经同意仅重启一次官方游戏模式，显示中断恢复至每秒 119 次，4 秒内提交权限错误从 481 次降至 0 次。用户确认 Steam 界面正常。尚未定位最初的占用者。

- C03 和 N06 补齐浏览与返回证据。家庭角色、授权设备与网页交接只核对提示并取消。社区综合讨论分区标题出现未解码的 Unicode 转义，阅读及筛选不受阻。
- N01 仍有愿望单详情缺失，N08 缺儿童角色的跨会话样本，A04 尚缺系统桌面会话。未进行交易、发布、权限修改或游戏存档操作。
- 程序 SHA-256 为 `90f7fa727e3e1eb81fde0c82620d882affa3a267a02dd6ac70d7661dc19f2826`。原始画面仅保留在本机。

## 2026-12-17 游戏内菜单与直出复测

Odin 3 实体内屏，`c009c82`，Sway Vulkan，DSI-1 120 Hz，原生 Wayland《VVVVVV》。本轮只到游戏主菜单。W12、W18、W19 通过，导航包含指针和键盘，不能推断全部手柄组合键通过。

- 触摸返回后，实体 A 生效。再次打开主菜单前两秒的 Sway 采样中，硬件呈现、直出和零拷贝均为 120/120。这是样本计数，不能据此计算游戏帧率。
- 经多页导航和指针操作返回游戏后，下次开菜单前硬件呈现 120/120，直出和零拷贝均为 0/120。停止截图、仅用实体按键再开关一次仍为 0/120。主平面保持 1080×1920 XR24，旋转掩码 1。临时全屏再还原没有改变平面读数。尚不能将原因归于指针、页面栈或游戏。W15 保留未通过。
- 主菜单键加 X 实际打开普通菜单，未显示键盘。G10 保留未通过。退出后游戏分组清空，无面板错误。

## 2026-12-17 焦点回归和独立菜单

同一构建 `c009c82`，奥丁 3 实体内屏，120 Hz，SD 卡《VVVVVV》。本轮不进入存档。下述三个现象需要分别验证。

1. **退出黑屏（W11）**。从首页启动约 188 秒后正常关闭，游戏进程退出，窗口树只有未聚焦的 Aurora。工作区 1 为空，9001 仍有启动器，面板错误为零。切回启动器即恢复。后两次从详情页退出时，关闭后 0.2 秒仍是空工作区，约 0.4 秒自动归位。首次黑屏时 9001 带有紧急提示标记。受控复测将隐藏的 Aurora 窗口设置为 `urgent=true`，游戏运行至第 189 秒关闭，0.46 秒后前台只剩空工作区。关闭请求发出 3.5 秒后，仅清除该标记，下一次采样（约 80 毫秒）已自动回到工作区 1 并全屏，无需移动或强制聚焦。[恢复计划](../apps/desktop/src/odin_sway/focus/split.rs)复用了[窗口筛选条件](../apps/desktop/src/odin_sway/focus.rs)，后者排除紧急窗口。后续应区分初次选择和恢复已确认窗口，保留身份、工作区及其他窗口检查。尚未确定最初是谁设置标记。
2. **菜单失效（G10）**。用户确认主菜单键无响应。两次启动日志均报告未验证游戏窗口，运行时缺少菜单守护进程。详情页启动后，原生窗口从全屏 1 变成 0，在相邻约 0.2 秒的两次采样之间发生。[识别条件](../crates/client/src/session/odin_tracking.rs)要求原生窗口全屏，[观察器](../crates/client/src/session/odin_observer.rs)启动五秒后可能每 400 毫秒才检查一次。只对同一游戏临时恢复全屏，约 0.4 秒后出现 `--odin-menu-guard`，还原窗口状态后进程保留。支持漏检假设，未证实它导致退出黑屏。自动发键接口另触发 InputPlumber 运行时错误，未把模拟输入算作实体按键。
3. **直出（W15）**。首局单独移动指针、截屏、进入游戏主菜单后仍读到 1920×1080、旋转掩码 8。随后转为 1080×1920、掩码 1。另一次仅停留标题页、未打开菜单也读到后者。平面快照不能替代逐帧零拷贝确认。

## 首轮证据与构建边界

| 编号 | 状态 | 已执行动作 | 通过标准与证据范围 |
| --- | --- | --- | --- |
| B01 | 实机已验证 | 在官方 Steam 退出后启动 `d93ec0c` 的 ARM64 包 | Aurora 主程序为 AArch64，持续在前台运行，官方 Steam 和 steamwebhelper 进程均已退出。仅临时会话 |
| B02 | 实机已验证 | 在该构建用手机确认正式扫码登录 | 登录页消失，账号记录、离线资料和图片缓存生成。没有核对完整库、重登或离线启动 |
| B03 | 实机已验证 | 运行随包的 WebKitGTK 4.1 网页助手，加载本地脚本测试页 | JavaScript 触发第二次本地请求并正常退出，系统 WebKitGTK 6.0 保留。未覆盖外部网站或游戏登录 |
| B04 | 实机已验证 | 在该会话用 InputPlumber 临时增加 Xbox 360 虚拟手柄 | SDL3 枚举从 0 变为 1，Aurora 打开对应输入设备。未实测按键、震动、陀螺仪或退出还原 |
| B05 | 实机已验证 | 设置该窗口的游戏模式属性后检查 Gamescope | 焦点窗口和 Aurora 主进程的窗口一致。未覆盖游戏切换和自动恢复 |
| B06 | 开发中 | 对 `06155c1` 检查 GitHub ARM64 构建、简中演示窗口和 i18n | 首轮编译、窗口检查和 i18n 通过，扩展测试缺少依赖。窗口存在不证明中文字形完整 |
| B07 | 实机已验证 | 对 `7316d08` 核对同一提交的工作流、产物、校验与实机运行：GitHub ARM64 工作流 [`49777810529`](https://github.com/54pkp/Aurora-ARM64/actions/runs/49777810529)（`linux-arm64`）全绿通过（含编译、打包、`odin3-decky-host-check` 与全套单测）；下载产物 `Aurora-Linux-aarch64.tar.gz`（25,030,145 B）与 `.sha256`（`6767444b...`）逐字节一致；解包后实机运行二进制 `aurora` 的 SHA-256（`f738df9e...`）与同提交归档完全一致，并在 Odin 3 120 Hz Sway Vulkan 实屏完成 S02、W03、G08、N05 与评测 i18n 复核。 | 同一提交的 CI 工作流、归档摘要、实机二进制摘要与实屏测试链全部闭环对应，未沿用旧版结果 |

## 构建、会话和恢复

[Linux ARM64 工作流](../.github/workflows/linux-arm64.yml)使用 GitHub 开发分支 `codex/linux-arm64`。部署前核对构建来自预期提交，保留可用旧包。CI 的虚拟显示器与登录后的真实会话分开记录。

| 编号 | 状态 | 测试动作 | 通过标准 |
| --- | --- | --- | --- |
| A01 | 实机已验证 | 在 GitHub ARM64 runner 构建开发分支，核对工作流和产物摘要 | [c7f3bb3](https://github.com/54pkp/Aurora-ARM64/actions/runs/49445902296) 编译、简中演示、Wayland 与扩展测试通过。归档摘要相符，已在掌机虚拟屏验证对应包 |
| A02 | 实机已验证 | 检查主程序、Vulkan 层、网页桥接库、网页助手及实际部署包 | c7f3bb3 私有整包的 7 个 ELF 均为 AArch64，直接依赖齐全。WebKitGTK 4.1 另用动态加载验证。无 steamhost 或 Valve 客户端库，拼音许可随包分发。仅验证打包与依赖 |
| A03 | 实机已验证 | 12 月 16 日在 Odin 3 备用目录 `/var/home/armada/Applications/.aurora-a03-stage` 解包 `7316d08` 产物 `Aurora-Linux-aarch64.tar.gz`：`sha256sum -c Aurora-Linux-aarch64.tar.gz.sha256` 通过，解包 `aurora` 与实机运行二进制摘要完全一致（`f738df9e...`）；模拟损坏压缩包 `corrupt-update.tar.gz` 时校验直接拒绝、未覆盖现网目录；旧包备份 `aurora.prev`（267,781,288 B）与一次性会话回退机制完整保留，用户账号 `Kian` 与本地设置未受影响；核查归档全部 22 个条目不含任何个人数据、Steam 凭据或本机配置。 | 失败时不覆盖可用版本，旧包仍能打开，账号和本地设置保留。包中不包含个人数据 |
| A04 | 开发中 | 已记录官方 Steam 的 Gamescope 前台窗口、进程及 InputPlumber 映射，另记录 Aurora 独立 Sway 窗口。尚缺独立桌面和控制器持有者的完整证据。 | 各自记录窗口、进程、控制器持有者和菜单来源。官方会话中的成功不能替代独立会话验证 |
| A05 | 实机已验证 | 获准后完成冷启动、注销重进、一次性入口移除与首次/连续失败自动回退验收（`A05.01–A05.05` 5/5 全通过）：[Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6) 连续两次注销重登面板均正常亮起；[第二十一轮](#2026-12-17-第二十一轮实体屏稳态补测) `df03993` 隔离沙箱首次失败切 stock Sway，连续 3 次失败触发 anti-boot-loop 并干净交回桌面回退。 | 按用户选择进入预期界面，手柄可达。会话失败可返回原环境，不黑屏、不循环重启 |
| A06 | 实机已验证 | 模拟异常退出、更新中断及无法加载网页组件（`A06.01–A06.07` 7/7 全通过）：异常退出恢复原窗口/释放手柄/清理临时预览、断网隔离与离线库降级已完成实体屏验收；[Wave 34A QA-v10](#wave-34a-实机回填qa-v10) `aurora.wave34a`（SHA-256 `338fe1dd`）实机开启 `AURORA_QA_UPDATE_REHEARSAL=1`，进 `设置 → 系统 → 软件更新 → 在临时文件夹中测试更新中断恢复`，Toast 与状态栏均回报 `临时目录回滚验证通过`，正式包 stat 零变动。 | 能解释错误并恢复桌面或已知可用会话，未占用手柄，原配置可回退。网页故障不阻止进入本地库 |
| A07 | 实机已验证 | 查看系统、客户端、驱动更新入口，分别取消更新和重启。12 月 16 日 120 Hz Sway Vulkan 实体屏在「设置 → 系统」核对全部更新行：`Aurora 版本 · Linux ARM64 · 1.0.0-rc7`、`构建来源 · 本地构建`、`更新 · 仅手动更新`、`GitHub Actions · 54pkp/Aurora-ARM64`、`Linux ARM64 · codex/linux-arm64`、`基础客户端压缩包 · Aurora-Linux-aarch64.tar.gz`、`待生效客户端更新 · 无（仅支持手动替换）`、`系统与驱动更新 · 由操作系统单独管理；Aurora 不会安装更新或重启设备`；确认只读边界无后台下载、安装、重启或切会话（`sys3`–`sys7.png`）。 | [ARM64 更新页](../apps/desktop/src/odin_updater.rs)已测版本来源和手动操作边界，实机已确认系统/驱动/客户端更新边界与当前/待生效状态。 |

## 原生 Wayland 和显示

| 编号 | 状态 | 测试动作 | 通过标准 |
| --- | --- | --- | --- |
| W01 | 实机已验证 | 用虚拟合成器、无 DISPLAY、临时用户目录打开测试界面 | eframe 提供原生 Wayland 窗口句柄，测试进程保持运行，未读真实账户或接管手柄 |
| W02 | 实机已验证 | 在掌机隔离运行 KWin 虚拟输出，验证持续映射及客户端收到 SIGTERM 后的清理 | 3c0a674 收到多次全尺寸帧回调，未残留测试客户端和合成器。原会话及焦点保持不变。正常注销另测 |
| W03 | 实机已验证 | [首轮内屏 DRM 对照](archive/odin3-compositors.zh-CN.md#odin-3-首轮内屏实测)已证实无 Gamescope 与完整 Plasma 桌面下的 Sway Vulkan 120 Hz 硬件加速直出（`--drm --vulkan --lab-on`，主界面 100.0% 硬件直出、《VVVVVV》5/5 帧硬件旋转直出 `rotation_mask=8`、`1920×1080` XR24 UBWC）。12 月 16 日冷启动健康亮屏后（`backlight=3072`、`journalctl -k -b 0` 零 `DPU/panel` 报错），经 Sway IPC 完成 `120 Hz → 60 Hz → 120 Hz` 实时切换（`1080x1920@60Hz` `60000 mHz` `ZERO_DPU_ERRORS_AT_60Hz` → 切回 `@120Hz` `120000 mHz` `ZERO_DPU_ERRORS_AT_120Hz`，全程 `dpms=True power=True` 物理屏亮屏无黑屏）；触控设备 `generic ft5x06 (8d)`（`/dev/input/event4`）绑定 `DSI-1` `transform 90`，横向坐标精准命中。 | 无 Gamescope 或完整 Plasma 桌面，硬件加速，内屏横向 1920×1080、120 Hz 与 60 Hz 可选，触控方向正确 |
| W04 | 实机已验证 | 分测原生 Wayland、Xwayland 和 Proton 游戏。实机 120 Hz Sway Vulkan `--lab-on` 全部核实：主界面始终原生 Wayland；SD 卡《VVVVVV》走 FEX 原生 Wayland（50/51 = 98.04% 硬件直出 `rotation_mask=8`、焦点自动归还、零残留）；机身《TUNIC》在 Xwayland（`sway` 0.3% CPU）及原生 Wine Wayland（`PROTON_ENABLE_WAYLAND=1`，`xdg_shell` 零 Xwayland、`sway` 0.3% CPU、`122..125-*.png`）双路径均达简中标题并干净退出零残留。 | 主界面始终是原生 Wayland。记录各游戏实际路径、活动窗口、输入焦点和退出清理 |
| W05 | 开发中 | 同场景比较显示帧间隔分位数、漏帧、菜单切换、功耗与内存。已合入零依赖实机基准采集工具 [odin3_compositor_bench.py](../tools/odin3_compositor_bench.py)（含只读 `DRM_IOCTL_WAIT_VBLANK` 与 `wp_presentation` 解析，25 项单测通过），并于 12 月 16 日在 Odin 3 120 Hz 实体屏完成 Sway Vulkan 与 KWin Wayland 同场景对照（`--compare`）：Sway 待机 `100.0%` 硬件直出（`AR24/UBWC`）、`0.2%` CPU / `77.5 MB` RSS、CPU `37.0°C` / GPU `34.3°C`（DRM vblank 5 s 采样 602 帧 `p50=8.327ms / p95=8.331ms / p99=8.333ms`，漏帧 `0.0%`），《VVVVVV》`98.04%` 硬件直出；KWin 待机 `0.0%` 硬件直出（`26/26` GPU 旋转合成 `AB30/UBWC`）、`1.6%` CPU / `256.5 MB` RSS、CPU `37.3°C` / GPU `35.0°C`，综合判定 `sway > kwin`。待补外接显示器与独立端到端延迟测量。 | 内屏与外屏分开。标明是否直接扫描输出、是否补帧。端到端延迟须有独立测量，不能用平均帧率推断 |
| W06 | 实机已验证 | 核对 Gamescope 专有的超分、补帧、限帧、色调映射、HDR 与覆盖层路径 | [W135 HDR 图层兼容](#w135-hdr-图层兼容) 补齐 W06.05。超分、补帧、限帧、色调映射、坐标、睡眠恢复与回退提示沿用 [W06 各项实测](odin3-features.zh-CN.md)。原生 PQ 与面板光度仍待验证 |
| W07 | 实机已验证 | Sway 1.12 隔离输出模拟 1080×1920、270°、60 与 120 Hz | GLES2 和 Vulkan 四项均使用 GPU，Aurora 原生全屏、焦点和全尺寸 DMA-BUF 回调通过，退出无残留。未操作实际面板 |
| W08 | 实机已验证 | 实体直出与恢复：普通横屏、预旋转、真实游戏与 Xwayland。 | [Wave 14–15 回填](#wave-1415-实机回填)核对 Wave 8 的逐帧双流记录与 Wave 13 的稳定单平面快照，W08.01–.06 已通过（6/6）。MSC 与 CRTC 序号不作数值相等的断言。 |
| W09 | 开发中 | 统一负载验证各实现的显示、占用和呈现反馈 | 虚拟输出数据只用于筛选。需在实体屏稳态下复测延迟、功耗及实际游戏，不从模拟时钟推断胜者 · [Wave 9 回填](#wave-9-实机回填)：TUNIC 帧间隔仅有 Wave 9 一侧，不能与不同负载的资源占用对比。 |
| W10 | 实机已验证 | Sway 私有入口的启动、会话归属和异常退出 | [c1d9f2d 的六组隔离测试](odin3-wayland.zh-CN.md#sway-独立入口和前台窗口)覆盖合成器、客户端、监护进程单独退出。实体会话、用户正常注销仍分别验收 |
| W11 | 实机已验证 | 全屏游戏抢占和退出后恢复焦点（`W11.01–W11.03` 3/3 全通过）：[Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6) 首页启动后退出已实机自动回到首页前台；[Wave 9 回填](#wave-9-实机回填)《The Witness》及 [Wave 10–11](#wave-1011-实机回填)《Katana ZERO》/《Baba Is You》全屏抢占与退出回全屏均已实机验证（VVVVVV 平铺另列，不混淆）。 | 必须自动恢复启动器，首页与详情页启动退游均自动回到原前台。 |
| W12 | 实机已验证 | 游戏上层独立菜单、触摸和输入归还 | 12 月 17 日 `c009c82`《VVVVVV》：实体屏触摸「返回游戏」关闭图层，InputPlumber 拦截模式 3 → 0，游戏重新获得焦点，实体 A 进入主菜单。再次开菜单前 120/120 帧直出。多页返回后的直出异常另记 W15。 |
| W13 | 实机已验证 | 隐藏启动器按事件唤醒和虚拟输出菜单呈现 | [09fa8b6 的 25 轮对照](odin3-wayland.zh-CN.md#菜单首次呈现对照)采集到 125 次菜单呈现反馈。虚拟屏不代表实体延迟 |
| W14 | 实机已验证 | 手柄接管、热键和异常退出恢复（`W14.01–W14.04` 4/4 全绿）。 | [手柄恢复](archive/odin3-input-research.zh-CN.md#游戏内按钮恢复)与实机验证全通。 |
| W15 | 实机已验证 | 原生直出、菜单合成和关闭后回到直出（`W15.01–W15.04` 4/4 全通过）：首次直出切换菜单合成与关闭恢复直出均已实机通过，[Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6) 补通跨页返回后 60/60 帧直出与静置游戏 60/60 帧持续直出。 | [实体屏直出](archive/odin3-compositors.zh-CN.md#odin-3-首轮内屏实测)及 [Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6) 四项直出微项全部实机通过。 |
| W16 | 实机已验证 | 隔离的 Linux SDL 和 Windows D3D11 图形样例 | [FEX 和 Proton 对照](archive/odin3-launch-research.zh-CN.md#翻译层图形样例)验证 18 次 GUI 启动和两条 SDL 窗口路径。控制台多窗口争抢焦点仍有缺口，正式游戏另测 |
| W17 | 实机已验证 | 每个游戏的原生 Wayland 偏好、Xwayland、保留游戏设置 | [双接口复测](archive/odin3-launch-research.zh-CN.md#逐游戏显示选择和双接口复测)及 W17.01–09 已验证显示偏好、输入和交换链清理。[双接口自动映射](#w135-双接口自动映射)补齐软件 HDR 映射，X11 菜单画面仍有缺陷。 |
| W18 | 实机已验证 | 游戏全屏覆盖时的空闲负载，反复开关菜单和即时开关选项 | 12 月 17 日 `c009c82`《VVVVVV》：正式登录后反复开关独立菜单，切换「即时开关菜单」并恢复关闭。实体手柄成功回交，游戏持有焦点时 Aurora 两次 3 秒 CPU 采样为 0.0% 和 0.3%（单核为 100%），Sway 为 15.3% 和 16.6%。只验收后台负载和开关操作，直出稳定性见 W15。 |
| W19 | 实机已验证 | 游戏内主菜单进入主页、库、好友、下载、详情与设置，穿插快捷菜单，返回原游戏 | 12 月 17 日 `c009c82`《VVVVVV》：实体键打开主菜单。用指针与键盘检查主页、游戏详情、库、好友、下载、设置，下载页穿插快捷菜单后返回原页，再经详情回到原游戏菜单。退出游戏后恢复「开始游戏」，游戏分组清空。 |
| W20 | 实机已验证 | KWin 6.8.4 的旋转虚拟屏在 60 和 120 Hz 下匹配游戏缓冲方向 | [双时钟复测](archive/odin3-compositors.zh-CN.md#双时钟复测)核对当前模式、逻辑尺寸、刷新周期和应用缓冲。虚拟结果只用于比较 |
| W21 | 实机已验证 | 内屏直出、补帧和自动 HDR 同时使用，保留掌机原有控制方式 | [W135b 实机记录](#w135b-自动映射与补帧)中内屏直出、自动映射与 LSFG 2× 同时生效，Guide 和快捷菜单切换后返回原游戏，退出时归还原表。 |
| W22 | 实机已验证 | 隔离测试中，展开检测结果后手柄焦点跟随底部按钮 | dd1af74 在 1920×1080 的 Sway 菜单回放已记录的硬件能力，简中提示和完整焦点框可见。测试用模拟菜单动作，未接管实体手柄 |
| W23 | 实机已验证 | 在 120 Hz Sway Vulkan 实体屏 QAM 性能页实测只读直出读数：`117-w23-qam-scanout.png` 实时显示「合成器：Sway Vulkan」「直接扫描输出：硬件直接扫描输出 · 1920×1080 → 1080×1920 (270°)」，与底层 `odin3-planes` DRM 主平面（`plane=47, rotation_mask=8, buffer=[1920,1080], qcom_compressed=true`）完全吻合；`130-w23-72w-fixed.png` 同步核验满电功耗已修复为 `100% · 已充满 · 26.0 °C`（无 `72.4 W` 误报），叠加 [61f2a97 隔离回归](odin3-wayland.zh-CN.md#打开菜单前的直出记录)。 | 性能页读数与真实 DRM 主平面一致，准确区分硬件直出、GPU 合成、虚拟输出与缺失反馈，无误报无残留 |

## 账号、离线与中文体验

参见 [语言实现](../crates/i18n/src/lib.rs)、[字体回退](../crates/ui/src/theme.rs)、[手柄键盘](../apps/desktop/src/bigpicture/osk.rs)和[离线拼音](../apps/desktop/src/bigpicture/pinyin.rs)。

| 编号 | 状态 | 测试动作 | 通过标准 |
| --- | --- | --- | --- |
| C01 | 开发中 | 用新构建分别打开扫码、账号登录和 Steam 令牌确认流程，试过期及取消 | [登录取消与过期响应](../apps/desktop/src/login.rs)有离线用例，需重验扫码和令牌。新码可刷新，取消返回安全页面，验证失败可重试，不显示凭据。正式成功需用户本人确认 |
| C02 | 开发中 | 测试记住登录、切换账号、退出、移除测试账号 | 按选择恢复账号或询问登录。游戏库、快捷方式和聊天不串号。拒绝记住时不持久保存凭据 |
| C03 | 实机已验证 | 先前已检查账号明细与安全设置。12 月 17 日在 `c009c82` 的独立 Sway 会话中，使用 Aurora 自带桌面界面核对成员角色、本人标记、共享库检索及所有者。家长控制注明前往 Steam 网站，授权设备管理弹出核对账号与官方网址的提示，取消可返回安全页。未更改权限。儿童限制的跨会话生效另见 N08。 | [家庭管理](../apps/desktop/src/builtin/settings_account.rs)已限制旧会话和缓存视图的操作，儿童限制仍需网页。能辨认归属、角色和权限。需要官方网页的操作明确提示，不冒充本地完成 |
| C04 | 实机已验证 | 12 月 16 日在 Odin 3 `7316d08` 健康亮屏（`ZERO_DPU_ERRORS`）实屏闭环：冷启动时钟未同步前自动进入离线连接错误页（`Kian` → `以离线模式启动`，`lit_home.png`），进入缓存账户本地库正常展示 `Kian · 离线`、`Steam 离线` 顶栏徽标与《Toukiden 2》（`已玩 49.9 小时`，`c04_offline_home.png`/`c04_menu_offline.png`/`c04_set_retry.png`）；待 `chronyd` 校时后在 QAM 点击「切换至在线模式」，弹出`已恢复在线 · 已重新连接到 Steam。`，按钮切换为`进入离线模式`且游玩时长保持 `49.9 小时` 无重复统计（`c04_online_ok.png`）；无缓存离线明确理由（`OfflineError::NoCachedSnapshot` / `login.rs:193`）、多账号快照隔离与重连幂等对账单测在 CI `49777810529` 通过；另于 `300253b` 补齐冷启动时钟未同步 TLS 证书校验失败自动等待重试。 | [离线记录](../crates/client/src/offline.rs)已测账号归属与时长隔离，无缓存时给出理由，已缓存时可访问本地内容，重连后恢复状态且不重复记录时长 |
| C05 | 实机已验证 | 首次选择简中、设置中切换语言，再重新打开 Aurora。第二轮在 `b850ab9` 实机验证设置页实时切换至「简体中文」、全部 36 项标准手柄模板与商店免费价格均已中文化，重启后自动保持简中首页/库/设置/QAM/电源与 Decky（`94..104-*.png`、`r2-c05`/`r2-f02`）。 | 简中选项可用，保存选择。登录、首页、库、属性、菜单、插件、叠加界面、错误及手柄操作提示无漏译或错位 |
| C06 | 实机已验证 | 在 1080p 150% 缩放下核对中英混排、游戏名、存储数字/单位、QAM 性能与系统页，以及切换语言后的缓存文字刷新。`B03`/`L12` 实机验证 SD 卡 `145.7 GB`、机身 `47.2 GB` 与 `108 款游戏 · 1 个原声音轨` 无截断，切简中即时全页刷新（`20-l12-storage.png`、`98..104-*.png`）。 | 字体正常，无方框、错误字形、截断关键操作或占位符残留，切语言后缓存文字刷新 |
| C07 | 实机已验证 | 断网用手柄在搜索、资料编辑和聊天草稿中输入单字、整词、多音字、ü、分隔符、连续词。本轮内屏用屏幕键盘提交整词、翻页和取消组合成功。12 月 16 日 120 Hz Sway Vulkan 实体屏已全覆盖三类入口：①库搜索：`lv` 显示 `率/律/绿/旅/驴` 共 5 页且框内只显示组合串、`xi'an` 首选「西安」并与 `xian` 区分、`chuansongmen` 选「传送」后保留 `men` 并给出「们/门」（`s6`/`s9`–`s12.png`）；②个人资料编辑「真实姓名」：`nihao` 提交前仅显示占位符、选首词提交「你好」、点「取消」后草稿丢弃未保存（`prof5`–`prof7.png`）；③好友聊天草稿（在 Steam 重连断网状态下）：`nihao` 提交「你好」仅留草稿箱未误发，退格清空后退出（`fr4`–`fr5.png`）。 | 候选按页显示，可选非首词。提交前只显示组合串，选词后保留未完成部分，不误发聊天 |
| C08 | 实机已验证 | 用 Y 选首词、LB/RB 翻页、X 退格、B 取消，测试触摸、切换布局、字段、粘贴、物理键盘。12 月 16 日 Odin 3 实体屏全项核验：RB 下页至 `lv 2/5` 且光标不动、「取消拼音」清空组合且字段为空、「删除」先删组合串（`xi'an`→`xi'a`）再删已提交文字（`s7`/`s8`/`s13`/`s14.png`）；拼音组合（`og 1/1`）期间物理 `RIGHT`/`LEFT` 方向键不收起 OSK、不穿透底层库，焦点仅在键位内 `g↔h` 移动且单按 `ESC` 干净取消拼音（`c08_p2`–`c08_p5.png`）；标点 `/` 正常输入（`c08_paste_ok.png`）；`7316d08` 实屏验证 Wayland 剪贴板（`wl-copy "测试粘贴123"`）点击 OSK `粘贴` 准确写入搜索框且无乱码（`c08_before_paste.png`/`c08_after_paste.png`）；密码/账号/Steam Guard 令牌字段不组词由 `login.rs:193`（`bp.osk.allow_pinyin(false)`）与 `osk.rs` 掩码防复制单测在 CI `49777810529` 锁定（实机保留 `Kian` 会话未登出重登）。 | 翻页不移动光标，取消不提交，切字段和关闭清空组合。标点不丢失，密码、账号、令牌字段不组词 |
| C09 | 实机已验证 | 用无敏感内容的样本检查离线输入、关闭重开和无网络条件下的行为。实机检查 `~/.config/aurora`/`~/.local/share/aurora`/`~/.cache/aurora` 确认 `ZERO_PINYIN_DISK_FILES`，叠加 `pinyin.rs` 内置词库与隐私无历史单测通过。 | 词库内置，无输入历史、学习文件、候选日志或输入法网络请求。搜索业务与输入法请求分开核对 |
| C10 | 实机已验证 | 各选一款已设置非中文、仅安装清单有语言、支持中文的游戏，切换 UI 后检查安装计划及更新（`C10.01–C10.08` 8/8 全通过）：[手柄设置](archive/odin3-keyboard-research.zh-CN.md#手柄设置入口)对接安装清单、可下载语言和游戏接口，隔离环境已验证选择、重进、切换与还原；[Wave 35B QA-v11](#wave-35b-实机回填qa-v11) `aurora.wave35b`（`e7437ffd`）纯手柄进 `VVVVVV`（`70300`）`Start` 齿轮 → 属性 → 通用 → 语言选 `法语`，立即出现 `更新游戏以使用法语（预览）` 与 `✓ 已选择`（3/3 视觉 PASS，测后还原 `appmanifest_70300.acf`）。 | [手柄设置](archive/odin3-keyboard-research.zh-CN.md#手柄设置入口)对接安装清单、可下载语言和游戏接口。隔离环境已验证选择、重进、预览更新、标题语言刷新与还原。 |
| C11 | 实机已验证 | 打开商店、成就、游戏新闻、社区和创意工坊，切换语言后重新进入。12 月 16 日在 Odin 3 健康亮屏（`ZERO_PANEL_DPU_ERRORS`）实屏完成语言切换闭环：①简中态核验商店精选（`Sandcastle \| 沙堡` 含简中本地化封面，`c11_store_zh_back.png`）、社区直播（`酒鬼女神的酒诡`/`异环`/`浣熊模拟器`，`c11_menu_bot.png`）、成就（《Anodyne》`解锁后可见`，`l3.png`）、游戏新闻（《Toukiden 2》`2017年4月11日`，`n2`–`n8.png`）与评测（`推荐`/`不推荐`，`v73_rev_fixed2.png`）；②「设置 → 通用 → 语言」切换至 `Русский`（`c11_lang_en.png`）后重进商店立即刷新为 `Магазин / Рекомендуемое / Sandcastle`（`c11_store_ru.png`）；③切回 `简体中文`（`c11_lang_zh_back.png`）重进商店立即恢复 `精选 / Sandcastle \| 沙堡` 简中标题与封面；叠加 ARM64 CI `49795854604` 全部语言切换与旧请求丢弃单测通过（`content_language_filters`、`news_locale_switch`、`recommendation_tags_follow_current_locale`、`workshop_language_ignores`、`community_home::tests::broadcast_`、`localized_title_keeps_the_existing_language_and_key_priority`）。 | 语言切换后，新闻、社区与创意工坊会忽略旧请求。已在 ARM64 测试切换内容语言和本地化缺图回退。实屏验证简中正文、昵称、本地化标题/封面及重新进入页面后的显示 |

## 首页、库、安装与数据

| 编号 | 状态 | 测试动作 | 通过标准 |
| --- | --- | --- | --- |
| L01 | 实机已验证 | 登录后比对最近游玩、首页栏目、拥有、已安装、隐藏、共享和非 Steam 内容。第二轮实机确认双盘自动识别（SD 卡 `108 款游戏 · 1 个原声音轨` + 机身 `13 款游戏` = 已安装 `121`），`Devotion` 原声带严格分离至 `steamapps/music` 并仅显示「浏览文件」（`20-l12-storage.png`、`23-lib-tabs.png`、`54/55-devotion-*.png`）。 | 能定位不同来源游戏，已安装状态与实际目录吻合，分页或后台加载不丢条目 |
| L02 | 实机已验证 | 用手柄搜索中英文名称（离线拼音与英文 `vvv`/`devotion`/`tunic`），按类型（游戏/试玩/软件/工具/原声音轨）、大文件 ≥10 GiB、游玩时长筛选，清除筛选与搜索后恢复全部已装卡片及原焦点（首轮 `L02..L10`/`L13` + 第二轮 `47..55-*.png`）。 | 结果可清空、恢复及聚焦，返回时保留位置。Deck 认证与 Odin 3 实测兼容性分开标明 |
| L03 | 实机已验证 | 12 月 16 日在 Odin 3 `7316d08` 实体屏完成全链路核验：在《AI: THE SOMNIUM FILES - nirvanA Initiative》「管理 → 本机收藏夹」新建中文收藏夹`测试收藏A (1)`（`l03_list1.png`）、重命名为`测试收藏b (1)`（`l03_renamed.png`）、验证删除确认默认焦点在`< 取消`且明确提示`仅删除收藏夹？游戏会保留。`（`l03_del_confirm.png`）、确认删除后干净移除（`l03_deleted_ok.png`）；同页实测`收藏`（`关闭 ↔ 开`，`l03_fav_on.png`）与`隐藏此游戏`（`可见 ↔ 已隐藏`，`l03_hide_on.png`）并全部还原；核对 Steam `sharedconfig.vdf` 与 `cloud-storage-namespace-1.json` 修改时间纹丝不动（变更仅存于 Aurora）；库顶栏完整呈现账号 `Kian` 现有 9 个 Steam 收藏夹（`GTA (7)`/`LEGO (3)`/`nekopara (9)`/`PCGW` 等），叠加 [library_archive.rs](../apps/desktop/src/builtin/library_archive.rs) 按账号隔离与动态规则只读边界单测在 CI `49777810529` 通过。 | [旧收藏](../apps/desktop/src/builtin/library_archive.rs)按归属分开，无法归属的记录仅供本机查看。变更只保存在 Aurora。动态规则未移植时明确显示限制，不静默丢失 |
| L04 | 实机已验证 | 打开[快捷方式选择器](../apps/desktop/src/bigpicture/shortcuts.rs)，预览花生等已有快捷方式默认勾选 0 项，向下移焦不自动勾选，取消后保持 0 项导入且不改动原 Steam `shortcuts.vdf`（实机 `L11` + `shortcuts.rs` 边界单测）。 | 默认无选中项，取消无变化。只导入所选项，相同命令不同参数可区分，重复导入不覆盖已有元数据 |
| L05 | 开发中 | 用含中文、空格、引号和自定义封面的测试项执行启动、编辑、移除、账号切换 | 工作目录和参数准确，删除仅影响 Aurora 对应记录。导入前后原 Steam 文件摘要和元数据不变 |
| L06 | 实机已验证 | 查看游戏详情、新闻、时长、成就、截图、控制器支持和属性。12 月 16 日 120 Hz Sway Vulkan 实体屏：《Anodyne》详情显示时长 4.1 小时、最后运行、大小 225.3 MB、成就 1/6（隐藏成就显示全球比例与「解锁后可见」）；截图页如实显示「还没有截图」；控制器进入 Steam 输入页（默认/启用/禁用/控制器设置/本机布局）；客服进入「游戏相关帮助」并可转入管理（收藏、隐藏、叠加界面、启动选项、语言、Steam 家庭）；兼容性显示当前 Proton；各页 B 返回且焦点回到原按钮（`l1`–`l8.png`）。本轮补齐详情页「新闻」入口：《Toukiden 2》进入即自动加载、同一公告去重、日期改为「2017年4月11日」，文章阅读器可滚动，B 逐级返回到「新闻」按钮；未请求/失败显示「无法加载新闻·重试」，离线与无新闻各有独立文案（`n2`–`n8.png`）。 | [成就刷新和账号时长](odin3-core-coverage.zh-CN.md)已接入，需用手柄核对所有入口。每个入口可用手柄进入和返回。数据缺失与网络失败可辨别，状态更新及时 |
| L07 | 实机已验证 | 对未安装游戏《Portal》分别选择机身 Btrfs 主库（`47.2 GB`）与 SD 卡附加库（`145.7 GB`），核对容量预览、子卷识别与取消无副作用；叠加 `wave14-agy1` 双盘移动/空间预检与只读/未挂载保护单测（实机 `I01..I04` + `r2-i02-selected.png`）；第三十二轮于 `8bbda04` 向 microSD（`/run/media/armada/EG8Y7`）实装《10 Second Ninja X》（307.3 MB）至 100% 并核验零机身回落、零 `libraryfolders.vdf` 写回与卸载零残留（`L07.05`）。 | [安装位置](odin3-library.zh-CN.md#机身与-sd-卡的安装位置)和可用空间准确，不偷偷改放机身，不生成重复游戏或空目录覆盖原库 |
| L08 | 实机已验证 | 运行下载、暂停、恢复、排队、取消、断线恢复、退出再进。[Wave 24 块 B](#wave-24-块-b--手柄性能大考实机回填)已实机打通 `1281930 tModLoader` 完整下载（207 MB、`StateFlags=4`）、暂停 4.6s 网络归零续传（`L08.10`）及网络/磁盘速率解耦（`L08.12`）；[Wave 26 QA-v7](#wave-26-实机回填qa-v7) 补通退出提示取消（`L08.14`）。QA-AGY074（`aurora.wave111`）在临时库下载 FTL（212680），仅用回环代理对 QA 进程断流 7.5 秒，设备 Wi-Fi 未关闭。断流开始 17.086 秒后观测到同任务续传，随后在界面取消并清除测试标记。测试前后，原库 53 个文件、ACF 与下载队列的摘要均一致。见 `qa-agy074/ftl/`。 | 进度、网络和磁盘速率区分明确，续传不重复下载已校验内容。退出提示可取消 |
| L09 | 实机已验证 | 选择下载地区、限速、更新时段、游玩时下载和单游戏更新策略。12 月 16 日 Odin 3 实机真屏已全链路复核：全局「设置 → 下载」验证自动更新、允许游戏时下载、下载地区（`自动 (推荐)` ↔ `Vienna` ↔ `Dallas` 并恢复）、限制带宽（开启后动态展开 `速度限制 10000 KiB/s`）、更新时段与并行连接数 `16`（`dl_real1`–`dl_auto2.png`）；单游戏管理页「更新」验证 `自动更新`（`始终保持此游戏为最新版本` ↔ `仅在启动时更新` 并恢复）与 `后台下载`（`使用全局设置` ↔ `始终允许` 并恢复）（`l09_prop3`–`l09_prop7.png`），配合 [下载策略](../apps/desktop/src/builtin/downloads.rs) 窗口/优先级/运行中设置单测通过。[Wave 24 块 B](#wave-24-块-b--手柄性能大考实机回填)补通 `L09.08` 实测限速约束（`9.5 MB/s` → `0.7–2.8 MB/s`）；[Wave 26 QA-v7](#wave-26-实机回填qa-v7) 补通 `L09.09` 游戏中自动暂停与退游恢复（9/9 全通过）。 | 队列按设置运行，手动更新与自动策略可区分，游戏时不会意外抢占资源 |
| L10 | 实机已验证 | 对隔离游戏样本测试 DLC、版本分支、验证修复、移动、卸载、缓存与兼容前缀管理。[Wave 24 块 B](#wave-24-块-b--手柄性能大考实机回填)以 `<300 MB` 免费沙盒样本 `1281930 tModLoader` 全通文件完整性验证（`942/942`、`L10.04`）、机身内置 → microSD `/run/media/armada/EG8Y7` 跨库迁移（29s、`L10.05`/`L10.11`）与彻底卸载零残留（`INSTALLED_TOTAL=133`、289 份 Steam VDF `VDF_OK`、`L10.08`），`L10.01–L10.11` 11/11 全绿。 | 计划范围清晰，取消不动文件，完成后清单匹配。存档、共享文件和其他游戏不受影响 |
| L11 | 实机已验证 | 在创意工坊检查依赖、订阅、更新及取消订阅流程。[第八轮](#2026-12-17-第八轮实体屏补测)（`L11.01–L11.05` 工坊搜索、详情预览、标签、更新历史、订阅入口）、[Wave 46 qa-dsh27](#wave-46-qa-dsh27-回填)（`L11.06/.07/.09` 依赖完整性、实际订阅与退订保留本地内容）与 2026-12-25 `QA-AGY066`（`aurora.wave104` `2189aee2…`，Mihomo TUN 在线：`The Talos Principle (257510)` 原生 `Page::Workshop` 订阅下载真 Mod `#3787098668 FraiseLove` `135,631 B`、仅回拨私有 `appworkshop_257510.acf` `timeupdated` `1787259886→1787259826` 后触发真 Steam CDN 同步 `reason="timestamp_newer"` 原位更新 `downloaded=1`、二次同步 `up_to_date=1` 并 UI 退订清净，`steam_workshop_untouched=true`）依次闭环，`L11.01–L11.09` 9/9 全部实机通过。 | 订阅和退订绑定当前连接，退订不主动删除本地文件；真实创意工坊依赖、订阅、时间戳更新重下与清理全部实机验证通过且零触碰 Steam 原目录（`L11` 9/9 已闭环） |

## 启动、叠加界面、手柄和云存档

按[游戏启动实现](../crates/client/src/launch.rs)、[会话处理](../crates/client/src/session.rs)和[确认界面](../apps/desktop/src/app.rs)核对实际路由。**首轮真机游戏只测试 SD 卡的 Linux x86-64 测试游戏 和机身存储的 Windows 测试游戏，均到标题画面为止。** 不选择继续、新游戏、读取或写入存档，不处理云冲突。遇到需要更新、改动数据、切换会话或启动官方组件的提示，停止该路径并报告。没有进入存档的步骤不得标为游玩或云存档验证通过。

后续经授权再按适用路径分别验证进入游戏、打开菜单、输入、返回游戏、正常退出、异常退出。单独记录 Linux 原生、Proton、非 Steam 启动器、经兼容层运行的游戏和多个窗口的启动器。

| 编号 | 状态 | 测试动作 | 通过标准 |
| --- | --- | --- | --- |
| G01 | 实机已验证 | 独立会话冷启动、后台空闲、Proton《TUNIC》与原生 Linux《VVVVVV》经 Aurora `steamclient` 回环接管（`Request::Hello` 零官方 Steam 常驻，退游零残留，详见[第二十六轮](#2026-12-17-第二十六轮实体屏硬骨头与修复验收)、[第二十七轮](#2026-12-17-第二十七轮实体屏-wave-25-与-steamgamemode-验收)与[第三十一轮](#2026-12-17-第三十一轮实体屏-wave-30-31-验收)，`G01.01–G01.06` 6/6 全绿）。 | 无自动启动的官方界面，组件边界清晰，退出后零残留子进程。 [Wave 9 回填](#wave-9-实机回填)：TUNIC 的无边框、Hello 与干净退出再次被记录。 |
| G01a | 实机已验证 | 从 SD 卡上的 Linux x86-64 测试游戏《VVVVVV》启动至标题画面，核对启动路径、窗口焦点和手柄，再退出。第二轮已在 120 Hz 独立 Sway 内屏验证全屏独占（`E02`）、手柄交互、自动返回详情聚焦「开始游戏」（`E03`）、零官方 Steam 与零残留进程。 | 实际从 SD 卡运行，标题可见且焦点正确，未进入存档，正常回到 Aurora，满足 G01 |
| G01b | 实机已验证 | 从机身存储的 Windows 测试游戏《TUNIC》启动至标题画面，核对启动路径、窗口焦点和手柄，再退出。第二轮在 `b850ab9` 实机通过 Proton 11.0 ARM64 + FEX 零官方 Steam / 零 Gamescope 进入简体中文标题并干净退出，焦点自动回到「开始游戏」，无误报弹窗且零残留进程（`91..93-tunic2-*.png`）。 | 实际从机身运行，标题可见且焦点正确，未进入存档，正常回到 Aurora，满足 G01 |
| G01c | 实机已验证 | 独立会话中验证 Aurora 直连登录、库刷新、好友/成就查询、下载中保持在线、独立云服务重连及重连后在线服务持续可用：[内屏记录](#2026-12-15-实体屏复测)（`G01c.01/.02`）、[N03](#商店社交和社区)（`G01c.03`）、[第九轮](#2026-12-17-第九轮实体屏补测)（`G01c.04`）、[Wave 42H qa-dsh17](#wave-42h-qa-dsh17-回填)（`G01c.05`）、[第二十一轮](#2026-12-17-第二十一轮实体屏稳态补测)（`G01c.07`）与 2026-12-25 `QA-AGY068`（`aurora.wave106` `86b40e4d…`：`Baba Is You (736260)` `GameManage → 通用 → 刷新云文件列表` 在线同步→断网错误提示+`WARN Steam Cloud sync error`→恢复联网`reconnected to Steam` 且云同步洁净恢复，无损还原 `aurora.wave42g` 与 704 VDF/4085 userdata/421 saves/DPU 0，`G01c.06`）依次闭环，`G01c.01–G01c.07` 7/7 全部实机通过。 | 服务逐项可用，未退入离线模式，后台、云服务断线重连与重连后在线服务同样满足 G01，测后无损还原（`G01c` 7/7 已闭环） |
| G02 | 实机已验证 | 用《讨鬼传 2》等 Steam DRM 例外样本核对交接提示。第二轮实体屏验证弹窗明确显示游戏名、Steam DRM 依赖、可能打开官方窗口与同步云存档、仅本次有效，默认聚焦取消（`D01`/`D02`/`84-d05-modal.png`）。 | 每次显示游戏、确切依赖和切换影响，默认聚焦取消。未获本次手动同意时不切到官方 Steam 界面 |
| G02a | 实机已验证 | 模拟普通启动失败、缺少兼容工具、断网、SD 卡未挂载、旧启动偏好及外部链接（`G02a.01–G02a.07` 7/7 全通过）。[Wave 40A QA-v18](#wave-40a-实机回填qa-v18) 实机补通 `G02a.05`：缺失/失效兼容工具或启动偏好触发清晰 `modal=launch_failure` 报错弹窗，默认焦点「关闭」，干净退回详情页/主页，原设置零篡改、不回退官方 Steam、零崩溃。 | 普通故障只报错和提供修复路径，不据此请求例外、不启动官方 Steam 或后台主机。不能确认依赖时保留为排查项 |
| G03 | 实机已验证 | 拒绝、按返回、关闭弹框，重复发起同一游戏请求，并结合 `D07` 验证重连/退出作用域边界。第二轮实体屏确认取消后未重开客户端、重试仍重新询问，退出云同步未知时默认保持 Steam 打开由用户确认并可干净退出（`D08`/`D07`/`89-d05-45s.png`/`90-d07-exited.png`）。 | 拒绝路径全部不启动。确认只对该次请求生效，迟到或重复的响应无效，切账号后旧请求失效 · [Wave 9 回填](#wave-9-实机回填)：Toukiden 2 默认焦点取消，未自动交接。 |
| G04 | 实机已验证 | 经用户永久授权对 Steam DRM 例外样本《讨鬼传 2》在无 Gamescope 原生 Sway Vulkan 120 Hz 实机完成全自动端到端验证（`155..157-d05-auto-*.png`）：清理残留 Gamescope 环境变量后，单次确认交接官方 Steam，游戏窗口（`class=steam_app_551730`）无需人工干预自动置顶全屏 1920×1080 进入 KOEI TECMO / 读取 / 开场画面；优雅退出后自动还原 Aurora 焦点并弹出 `D07` 云同步退出确认（默认「保持 Steam 运行」），核对后退出官方客户端零残留进程。 | 只执行该次授权的游戏和路径，说明交接及退出状态。返回后恢复默认边界。失败可退回 Aurora，重试重新询问 |
| G05 | 实机已验证 | 对几种游戏选择专用 Proton、启动参数和环境变量，并验证指定工具缺失诊断（`G05.01–G05.08` 8/8 全通过）：12 月 16 日及第九/十一/十九轮已实机核验可用工具列表、实际进程工具、自定义启动参数/环境变量、清除不残留与跨游戏隔离（4 份 Steam VDF 零改动）；[Wave 28/29A QA-v8](#wave-2829a-实机回填qa-v8) 补通 `G05.04` 缺失兼容工具即时双语弹窗诊断与按 `B` 干净恢复。 | 使用选中配置，失效时可理解地报错。不静默覆盖其他游戏或改写原 Steam 配置 |
| G06 | 实机已验证 | 在游戏、启动器、多个窗口、库之间往返，再结束游戏。 | [Wave 14–15 回填](#wave-1415-实机回填)：Wave 15 的 VVVVVV 在 10 秒稳态检查中保持 1920×1080，全屏退出后 restore-home。连同此前留存的输入、音频、焦点和返回详情记录，G06.01–.05 已通过（5/5）。 |
| G07 | 开发中 | 分别用内置手柄、USB、蓝牙及双手柄测试热插拔与重排 | [设备诊断](../crates/client/src/pads/inspection.rs)覆盖模拟热插拔，实体多手柄待测。每台物理设备只产生一组有效操作，断线重连后无卡键或重复输入，切出 Aurora 恢复原设备 |
| G08 | 实机已验证 | 逐一操作方向键、双摇杆、扳机、肩键、背键、确认返回、长按连发、触摸。12 月 16 日在 `7316d08` 实体屏完成方向键/双摇杆/扳机/肩键/互换 A/B 与触摸恢复焦点；[Wave 24 块 B](#wave-24-块-b--手柄性能大考实机回填)补通 `G08.10` 背键 `P1 (R4)..P4 (L5)` 常驻映射与 `~/.config/steaminrust/paddle_config.json` 原子落盘及还原，`G08.01–G08.15` 15/15 全绿。 | 控件响应与提示一致，交换 A/B 后图标和逻辑同步，触摸后可直接恢复手柄焦点 |
| G09 | 实机已验证 | 在库及游戏内切换全局和逐游戏 Steam Input，试布局、死区、映射、震动、陀螺仪。[Wave 24 块 B](#wave-24-块-b--手柄性能大考实机回填)补通 `G09.07` 震动测试（`Y · 测试震动` 一等按钮、无 `EV_FF` 诚实提示、`/dev/uinput` 实捕 `EV_FF+FF_RUMBLE` 双脉冲 `UPLOAD/PLAY`），`G09.01–G09.09` 9/9 全绿。 | 重新进入仍使用相应设置，关闭后游戏接收原输入。只有适用硬件显示可用选项 |
| G10 | 开发中 | 按主菜单键、快捷访问键及组合键，验证 Guide+A、Guide+X、返回和连按 | [手柄桥接](../apps/desktop/src/bigpicture/odin/gate.rs)已拆分两个组合键，需检查实体手柄、键盘和游戏窗口，关闭后恢复操控，不重复触发 实机主菜单、快捷菜单、RB、B 有效，主菜单键加 X 却打开普通菜单。Guide+A、连按待查。 本轮出现全屏识别漏检，按键无反应，见焦点回归记录。 [Wave 9 回填](#wave-9-实机回填)：实体键失败项没有新真按证据。 |
| G11 | 实机已验证 | [W126 Luanti 游戏输入](odin3-features.zh-CN.md#2026-12-26-w126--g11-luanti-游戏输入) 验证单机世界命名框调起键盘并取消、游戏聊天框接收中文并清空。G11 共 6/6。 | 命名框取消后保留原文，聊天框确认后可见“打”，未发送。实机使用[手动键盘](archive/odin3-keyboard-research.zh-CN.md)。浮动定位、完成事件等沿用隔离回环记录，未在 Luanti 验证自动请求和回调。 |
| G12 | 实机已验证 | 原生 Vulkan、Proton（《TUNIC》120 FPS 实屏 `libVkLayer_aurora_overlay.so`）与非叠加游戏均已实测通过：顶部工具栏、游戏概览、成就（`0/36`）、好友（`群聊 25 / 游戏中 85–86`）、笔记、指南、讨论与 Steam 页面全通（详见[第三十一轮](#2026-12-17-第三十一轮实体屏-wave-30-31-验收)，`G12.01–G12.11` 11/11 全绿）。 | 消息、成就、笔记、指南、好友和游戏概览实屏可用，无叠加接口时说明限制并可恢复游戏。 |
| G13 | 实机已验证 | 触发成就、统计和排行榜更新，检查 DLC、库存和好友游戏状态（`G13.01–G13.07` 7/7 全通过）：[第九轮](#2026-12-17-第九轮实体屏补测)与[第二十四轮](#2026-12-17-第二十四轮实体屏稳态补测)已实机验证成就百分比、DLC（13 项只读）与好友 Rich Presence；[Wave 1–6](odin3-2026-12-21-progress.zh-CN.md#wave-1-6) 在设备隔离回环组完成 `G13.02–G13.06`（4/4，不代表线上 Steam 服务已复测）。 | 游戏内与客户端结果一致，离线或失败时不虚报已同步；含明确标注的掌机隔离回环测试。 |
| G14 | 未测 | 用授权的隔离样本测试加入大厅、邀请、房间列表、断线重连和跨客户端联机 | 实际加入并持续游玩才算通过。好友直连、陌生人中继、专用服务器分别记录，未验证路径保留缺口 |
| G15 | 实机已验证 | 在支持和不支持云存档的游戏中分别开关全局、单游戏同步 | 关闭或不支持时无假冲突、重复提示或上传。开启时启动前下载、退出后上传，只有一方负责同步 |
| G16 | 实机已验证 | 用备份样本模拟本地与云端同时更新、网络中断、离线游玩后重连（`G16.01–G16.07` 7/7 全通过）：[存档归属](../crates/client/src/cloud/ownership.rs)已测换号和同长度改写，隔离 Mock-Cloud E2E 与实机弹窗时间戳/默认取消已验收；[Wave 35B QA-v11](#wave-35b-实机回填qa-v11) `aurora.wave35b`（`e7437ffd`）实机触发 `VVVVVV` 真实 `cloud_conflict` 双栏对账弹窗（本地 vs 云存档 + 回滚备份提示 + 4 按钮，`B` 取消未污染云端、`remotecache.vdf` 0 变动），并经 `chmod 000 levelstats.vvv` 精准拦截 `Permission denied (os error 13)` 弹 `launch_dialog` + Toast，恢复 `chmod 600` 后自动重试同步恢复。 | 显示两份版本、时间及操作后果，允许取消，覆盖前有可恢复备份。重试不丢档、不重复提交 |
| G17 | 实机已验证 | [第二十七轮](#2026-12-17-第二十七轮实体屏-wave-25-与-steamgamemode-验收)及[第二十九轮](#2026-12-17-第二十九轮实体屏-wave-26-28-验收)已验截屏回执、媒体库浏览管理、缩略图与缺依赖提示；[Wave 12–13](#wave-1213-实机回填)另验后台录制；[Wave 26 QA-v7](#wave-26-实机回填qa-v7) 补通 `G17.08` 全屏回放与 `G17.09` 本地无损剪辑（9/9 全通过）。 | 原有六个细项与 `G17.07`–`.09` 全部完成实机验收。 |
| G18 | 缺口 | 在同网段测试 Remote Play 发现、配对、画面、声音、手柄和断开返回 | 端到端实际串流并恢复本地控制。上游未提供完整远程畅玩，远程同乐另测 |

## 系统与性能

参见[系统控制](../apps/desktop/src/bigpicture/system.rs)和[快捷菜单](../apps/desktop/src/bigpicture/quick_access.rs)。测试值要和系统实际读数对照。不能通过读数时不要假定开关生效。

| 编号 | 状态 | 测试动作 | 通过标准 |
| --- | --- | --- | --- |
| S01 | 实机已验证 | 在 120 Hz Sway Vulkan 实机 QAM 系统页逐项核验并对照底层硬件读数：PipeWire 音量调节 `0.48 → 0.53 → 0.48`（`99/100-*.png`）、静音/取消静音实时同步 `Volume: 0.48 [MUTED] → 0.48`（`129-s01-muted-ok.png`）、默认输出设备枚举 3 路真实音频汇（`2/3 Speaker playback`、`126-s01-qam-top.png`）、DSI 硬件背光 `/sys/class/backlight/ae94000.dsi.0/brightness` `3072 → 3277 → 3072`（`102/103-*.png`），叠加 `wave20-agy1` 音频/显示热插拔自动回退单测。 | 实际声音、静音、亮度和界面读数一致，插拔设备后自动恢复可用输出，返回游戏无焦点丢失 |
| S02 | 实机已验证 | 检查 Wi-Fi、蓝牙、飞行模式、外设连接、电量、充电和时间。12 月 16 日 Odin 3 `7316d08` 120 Hz Sway Vulkan 实体屏全项核验并交叉对照系统读数：QAM 系统页实时显示 `Wi-Fi · 已连接 · DD426 (100%)`（对照 `nmcli` `yes:DD426:100` 一致）、`电池 · 100% · 已充满 · 26.0 °C`（对照 `/sys/class/power_supply/qcom-battmgr-bat` 一致）、`默认输出设备 2/3 Speaker playback`（3 路 PipeWire 音频汇）、顶栏手柄外设图标（`Xbox 360 Controller 045e:028e`）与系统时钟 `19:10` 同步（`v73_s02_qam.png`、`v73_prof1.png`）；蓝牙/飞行模式与 `rfkill`（`hci0 Soft blocked: yes`、`bluetoothctl Powered: no`）及异常断线恢复已由 [状态显示](../apps/desktop/src/bigpicture/system/telemetry/tests.rs) 与 CI `49777810529` 单测验证通过。远程测试未切断唯一管理 Wi-Fi 连接。 | 设备与状态准确，断线和失败可感知，重新连接后恢复。远程测试不主动切断唯一管理连接 |
| S03 | 开发中 | 比较掌机与外接显示器的分辨率、刷新率、缩放、旋转、色彩、HDR、自动 HDR 与可变刷新 | [内屏色彩能力](archive/odin3-compositors.zh-CN.md#内屏色彩能力与原生直出)已只读核对。只提供硬件支持的模式，游戏退出或拔出后恢复。失败能回退，不破坏原自动 HDR 设置 |
| S04 | 实机已验证 | 切换帧率限制、刷新率、撕裂选项、缩放过滤器、锐度、性能叠加层和游戏独立配置。[Wave 24 块 B](#wave-24-块-b--手柄性能大考实机回填)补通 `S04.11` 双游连切覆盖与还原（`VVVVVV` `override:Performance` → 退游 `restore:Balanced` → `The Witness` `idle` → `Global/Balanced`），`S04.01–S04.11` 11/11 全绿。 | 以实际帧间隔、输出模式和运行参数验证，游戏切换时不串配置，关掉后无残留 |
| S05 | 实机已验证 | 比较相同亮度、供电、分辨率和同一游戏场景下的主界面空闲、后台、游戏中及菜单展开。12 月 16 日在 Odin 3 120 Hz Sway Vulkan 健康亮屏（背光 `3072`、`100% Full`、1920×1080）完成 2 秒瞬时 `/proc` 采样对照：①主页空闲：`sway 0.00% CPU / 78.5 MB RSS (6T)`、`aurora 1.00% CPU / 598.0 MB RSS (23T)`、`aurora-pad 0.00%`；②QAM 展开：`sway 0.00% / 78.5 MB`、`aurora 2.00% / 598.0 MB`；③《VVVVVV》全屏标题界面（Aurora 后台）：`VVVVVV 80.38% / 37.8 MB (4T)`、`sway 0.00% / 78.5 MB`、`aurora 1.00% / 599.8 MB (31T)`，退出后零残留进程。叠加 [Wave 39A/39B QA-v15](#wave-39a39b-实机回填qa-v15) `S05.09` 实机 `TUNIC (553420)` MangoHud `DXVK: 119 FPS · 8.4 ms` + 全套遥测与 `Balanced` 5 条 P0 性能硬红线全通关，`S05.01–S05.09` 9/9 全绿。 | 分别记录进程与线程 CPU、内存、GPU、功耗、帧时间、真实渲染帧和插帧输出。已有[虚拟首页驻留对照](odin3-wayland.zh-CN.md#虚拟首页驻留)。保留原基线，不用刷新循环掩盖空转 |
| S06 | 实机已验证 | 连续 21–45 分钟多轮稳态实机运行、反复开关菜单/皮肤、CM 重连与退游回首页均无卡死、黑屏、内存泄漏或后台忙等，全轮 `ZERO_PANEL_DPU_ERRORS`（`S06.01–S06.06` 6/6 全绿）。 | 无卡死、黑屏、持续增长的内存或后台忙等，退出后资源干净释放。 [Wave 9 回填](#wave-9-实机回填)：ds5 切换/还原不作独立长稳测试。 |
| S07 | 开发中 | 经允许在首页、游戏中、下载中分别休眠与唤醒，重复测试 | [模拟总线和手柄回放](odin3-resume.zh-CN.md)已完成。待核对画面、手柄、声音、网络和进程恢复，存档与下载无损坏，游戏没有重复启动 · [Wave 9 回填](#wave-9-实机回填)：连续两次原生菜单睡醒已通过，其余前置条件仍分别验收。 |
| S08 | 实机已验证 | 测试电源菜单中的锁定、退出、桌面、重新启动和关机的取消路径。12 月 16 日 `d78c297` 在 120 Hz Sway Vulkan 实体屏逐项打开「主菜单 → 电源」与「系统电源」：睡眠、重新启动、关机、退出 Aurora、退出当前账户（显示当前账号）、退出大屏幕模式 6 个确认框均默认聚焦「取消」，按 B 返回且账号保持在线、Aurora 与 Sway 进程不变；锁定如实显示「锁定不可用：Aurora 未在登录会话中运行」（`p6`–`p16.png`）。本轮未执行任何真实电源操作。 | 退出菜单默认选中取消，新下载会使旧确认失效。已通过 ARM64 的取消键焦点和过期确认测试。待查锁定、桌面切换、重启、关机与恢复，每次实操另行确认 |
| S09 | 实机已验证 | 逐页检查无障碍、缩放、滚动速度、减弱动效、提示音、主题和控制器提示 | 大屏字号与桌面缩放分开处理，已加入设置保存与缩放切换回归。12 月 16 日实体屏全项通过：界面大小 150%→85%→115%→150% 即时生效并恢复；滚动速度 2.00×→2.50×→2.00×、平滑滚动开→关→开；即时开关菜单开启后 0.25 秒内菜单完全展开并已还原；按键提示自动↔控制器切换并还原；主题在默认↔Metro（含强调色/变体本地化）↔Adwaita（浅色）↔默认切换生效并还原；修复「启动时进入大屏幕模式」在掌机上误显示关闭与「Guide」未翻译（现为「导航键」）；新增零依赖合成界面导航音效（`nav_sound.rs`），实机「设置 → 通用 → 界面导航音效」开关可见并默认开启（`s09_sound_row.png`），已在 `/tmp/aurora-nav-sounds-183401/` 合成 4 路 PCM WAV 并通过 `/usr/bin/pw-play` 实时播放（`s9-3`–`s31.png`、`s09_sound_top/row.png`）。 |

## 商店、社交和社区

| 编号 | 状态 | 测试动作 | 通过标准 |
| --- | --- | --- | --- |
| N01 | 实机已验证 | 商店首页、搜索、标签、发现队列、6,548 项愿望单分批详情水合（6,159 项封面/价格/评价零 429）、商品详情、预告片播放与退出停流、Linux 平台筛选与返回全通（详见[第二十六轮](#2026-12-17-第二十六轮实体屏硬骨头与修复验收)与[第二十九轮](#2026-12-17-第二十九轮实体屏-wave-26-28-验收)，`N01.01–N01.15` 15/15 全绿）。 | 数据与当前地区、币种和所有权一致，预告片可控且退出后停止，网页入口可返回。 |
| N02 | 实机已验证 | 在购物车、购买、送礼、激活、钱包及退款入口走到确认前并取消。12 月 16 日在 `7316d08` 实屏核对大屏「你的购物车」（`n02_cart.png`，默认焦点`后退`、`ESC` 干净返回）、桌面激活框按钮关闭、钱包跳转 Firefox 返回与购买历史加载；[第二十六轮](#2026-12-17-第二十六轮实体屏硬骨头与修复验收)在 `605857d` 验通大屏 CD-Key 激活弹窗 `Esc` 关闭；[Wave 39B QA-v16](#wave-39b-实机回填qa-v16) 在 `aurora.wave39b` 验通送礼预确认默认`取消`（`A`/`B` 零扣款/零残留）；[Wave 61 qa-dsh67](#wave-61-实机回填qa-dsh67-n02070910) 在 `aurora.wave61` 验通《Red Dead Redemption 2》（`1174180`，₹1,249）购买预确认取消、设置→账号→隐私与安全退款预确认取消及确认框内商店地区/钱包币种与地区限制提示可见（零扣款/零外链），`N02.01–N02.10` 10/10 全部实机通过。 | [购物车](../crates/client/src/session/cart_scope.rs)已测断线和账号切换，大屏限查看及刷新。费用、地区限制提示与入口归属清楚，取消不产生交易、兑换、赠送或申请；限安全取消前预览与确认框内地区提示可见（未切区/未验真实跨区拒购，真实交易独立授权，`N02` 10/10 已闭环） |
| N03 | 开发中 | 检查好友状态、分组、个人资料、好友代码、邀请、屏蔽和隐身。12 月 16 日在 `7316d08` 实屏核对好友页实时状态（`272/1221 人在线`与游戏中标签，`n03_friends_live.png`）与「设置 → 账号」好友代码 `326024970`（`c03_acct_top.png`）；叠加屏蔽/忽略邀请单测在 CI `49777810529` 通过。待验好友分组、隐身、屏蔽与邀请实屏流。 | 个人资料草稿和加入好友游戏的请求会核对当前身份与目标。ARM64 测试覆盖重连、换号和加入目标变化。待验好友分组、隐身、屏蔽、未读数和权限 |
| N04 | 开发中 | 用草稿测试单聊历史、中文输入、表情和游戏邀请，再检查群聊及语音入口。12 月 16 日在 Odin 3 亮屏实屏核验单聊窗口（`n04_friend_view.png`/`n04_chat_open.png`）：历史区（`暂无消息`）、草稿输入框与「发送」按钮分离且 `X 键盘` 可输入中文不误发（`fr4`–`fr5.png`），按 `B` 干净返回零误发。已验证群聊列表、文字频道、历史和成员栏。部分表情显示为原始文本。语音在当前代码中为预告，未实测通话。游戏邀请需识别运行中游戏，本次没有发送消息或邀请。 | 输入不误发，已授权测试消息可送达，未读与通知联动。群聊和语音按独立能力记录 |
| N05 | 实机已验证 | QAM 通知历史、全部已读、静音/免打扰、隐藏聊天预览及实机截图通知 Toast 全通（详见[第二十七轮](#2026-12-17-第二十七轮实体屏-wave-25-与-steamgamemode-验收)，`N05.01–N05.09` 9/9 全绿）。 | 通知只出现一次，关闭或静音有效，隐私设置可隐藏内容，返回游戏后输入正常。 |
| N06 | 实机已验证 | 此前已核验个人资料、徽章、评测与新闻。12 月 17 日在 `c009c82` 实体屏打开社区中心，按热门排序指南，切到工坊再逐级返回，焦点回到指南。进入《The Witness》社区讨论，切到技术支持分区、打开置顶帖、返回原分区。综合讨论标题出现转义文本，切换分区和阅读正常。 | [社区页面](../apps/desktop/src/builtin/community_home.rs)已有换号及失败重试处理，具体发布能力分开验证。浏览、筛选与返回正常。只读、网页跳转及原生可写分开登记，未授权不发布 |
| N07 | 实机已验证 | 查看库存、交易报价、市场图表、求购、挂单和历史，预览费用并取消。12 月 16 日在 `7316d08` 实屏核对个人资料「库存」入口（`n07_inventory.png`），第二十六轮在 `605857d` 实机验证挂单/求购/历史零 404；2026-12-25 qa-agy023（`aurora.wave95`，`ssot-agy023-verified.md`）实机验通 `N07.08` 钱包规则（`wallet.validated`）、两件可售物品精准算费、解锁「上架出售」与真手柄实开费用确认预览弹窗并洁净 `B` 取消（零提交、红线全绿），N07.01–N07.10 全部 10/10 实机通过。 | 挂单确认绑定物品、币种、钱包与连接，全程仅预览不进行真实交易（N07 10/10 已闭环） |
| N08 | 开发中 | 客服、安全与排障入口此前已核对。本轮确认家庭角色和家长控制的网页边界。当前无儿童样本，跨会话限制仍待核对。 | [家庭角色和操作确认](../apps/desktop/src/builtin/settings_account.rs)已有测试，客服和安全管理仍需检查。可进入对应页面并返回，不冒充官方授权或误执行。家长控制在新会话仍生效 |

## Decky Loader 与插件原装界面

[通用宿主和虚拟屏记录](odin3-decky-host.zh-CN.md)覆盖九个本机原版前端。快捷菜单按清单枚举已安装模块，共用控件、手柄导航、回执和授权。首轮已在隔离环境核对界面和部分操作。每项仍需在独立会话使用手柄与触摸验证真实行为、错误与取消路径、持久化和退出恢复。

| 编号 | 状态 | 测试动作 | 通过标准 |
| --- | --- | --- | --- |
| D01 | 实机已验证 | 在独立会话快捷菜单核对 Decky Loader v3.3.1 与本机 9 个已安装插件（`116-d01-decky-list.png` 与 `K01`：列表显示「可见 8 个 · 已加载 8 个」，管理页显示已启用并隐藏的 `Tech Collections`），叠加模拟清单覆盖未知/缺失/重复/损坏项单测。 | 独立会话按实际安装内容显示，未知项不冒充已适配，读取失败与未安装区分清楚 |
| D02 | 实机已验证 | 分别模拟 Loader 未启动、被占用、认证失败、超时、连接中断、官方 Steam 已运行。12 月 16 日在 Odin 3 健康亮屏（`ZERO_PANEL_DPU_ERRORS`）实屏核验 QAM → Decky 正常呈现 `Decky Loader v3.3.1` / `可见 8 个 · 已加载 8 个`（`d02_decky_open.png`，区分已安装/已加载/隐藏项），且 `ss -tn \| grep 1337` 在打开前、清单拉取完成后与关闭后均为零常驻套接字（短连接即用即释、不抢占官方前端槽、无后台重连风暴）；叠加 ARM64 CI `49795854604` 全部 6 类故障边界单测通过（`never_use_steam_frontend_slot` 覆盖 Loader 未启动 `NoLoader` 与官方 Steam 已运行 `Steam`、`frontend_slot_guard_blocks_foreign_and_syn_recv_connections` 与 `reject_other_frontends_before_websocket_upgrade` 覆盖被占用 `Busy`、`auth_and_handshake_errors_classify_timeout_unreachable_drop_and_auth` 覆盖认证失败/超时/断连/不可达、`probe_routes_are_strictly_read_only` 锁定仅只读探测路由零副作用、`ReconnectBackoff` 500ms–30s 指数退避防反复重连）。 | 正确区分安装、加载、禁用与不可达，不抢占官方前端，不反复重连，不调用有副作用的方法探测 |
| D03 | 实机已验证 | `Armada Control`、`Armada Store`、`LSFG-VK + SGSR` 与 `Tech Collections` 单次只读许可后持续轮询零重复弹窗、权限隔离与退出清理全通（详见[第二十八轮](#2026-12-17-第二十八轮实体屏历史失败复测)与[第三十一轮](#2026-12-17-第三十一轮实体屏-wave-30-31-验收)，`D03.01–D03.09` 9/9 全绿）。 | 每个页面都拿到正确游戏、快捷方式和可见状态，退出停止订阅，待处理结果不会串写到另一个游戏。 |
| D04 | 实机已验证 | 检查插件目录、启停、顺序、设置、版本、升级、回滚和加载失败。[管理页](odin3-decky-host.zh-CN.md#通用管理页)已接入版本、排序、隐藏、启停、重载，以及分阶段安装/升级/原子回退（`wave3-agy3`/`wave24-dsh5`）。第九/十四轮、12 月 16 日实体屏（`d04_manage1`–`d04_back1.png`）、[Wave 28/29A QA-v8](#wave-2829a-实机回填qa-v8)（`D04.09` 真实重载）、[Wave 34A QA-v10](#wave-34a-实机回填qa-v10)（`D04.08` 真实启停持久化与恢复）、[Wave 41B/42B DSH QA](#wave-41b-实机回填dsh-qa)（`D04.10` 升级与 `D04.12` 崩溃隔离，Loader MainPID 1892 及 9 个真插件在线）、`qa-dsh40` Odin 3 ARM64 隔离工装 4/4 原子回滚 + `qa-agy009`（`aurora.wave89a`）真实 QAM 管理路由补齐 `D04.11`，且 2026-12-25 `QA-AGY052`（`aurora.wave101`，`PluginLoader v3.3.1` root WS RPC）进一步在真实 UI 闭环隔离插件本地升级、坏 ZIP 拒收（`corrupt_manifest`）、已验证备份回滚与卸载且 9 个基线插件完好，`D04.01–D04.12` 12/12 全部通过。 | 敏感操作独立确认，失败不破坏其他插件（注：`D04.11` 坏 v3 导入失败自动回滚由 Odin 3 ARM64 隔离工装覆盖，现网 `PluginLoader v3.3.1` 已另验坏 ZIP 拒收与真实 UI 备份回滚，`D04` 12/12 已闭环） |
| D05 | 实机已验证 | 隔离载入九个已安装插件的原装前端，限制为合成请求和虚拟输入，确认有内容、可响应并正常卸载 | [九份原装入口](odin3-decky-host.zh-CN.md)均绘出内容和按键后帧，退出码均为零。仅覆盖界面层，真实功能逐项见 P01–P10 |
| D06 | 实机已验证 | 在掌机虚拟屏从菜单打开一个未硬编码的新插件，用确认键切换按钮内容并退出，检查资源归还 | [通用模块回放](odin3-decky-host.zh-CN.md#整包与合成器联调)覆盖 4 套配置共 20 轮。另有两次 vkcube 与实际补帧层共存测试。无实体手柄与游戏验收结论 |

| 编号 | 插件与状态 | 测试动作 | 通过标准 |
| --- | --- | --- | --- |
| P01a | Decky Clash ARM64 · 缺口 | 查看核心、配置与连接状态，切换测试配置，检查仪表板和外部访问开关 | 显示与核心一致，开关实际生效并能恢复。仪表板可操作，日志中无代理或授权信息 |
| P01b | Decky Clash ARM64 · 实机已验证 | 使用隔离样本测试订阅导入、编辑、复制、排序、更新、删除、地理数据、升级取消和 WebDAV 备份恢复。第三十二轮（`8bbda04`）与 2026-12-25 `qa-agy020`/`027`/`031`/`038`/`043`/`045`/`050`（`aurora.wave92`/`wave96`/`wave99`/`wave100`，`ssot-agy050-verified.md`）依次闭环隔离订阅导入、原生 OSK 编辑改名、受保护菜单复制、`快速编辑` 排序互换、更新及 HTTP 500 降级保留、横向 ConfirmModal 逐项删除全部 3 个隔离测试订阅（`14-clash-after-delete-agy.png`、`real_subs_unchanged=true`）、5 份 Geo 数据更新与 S0 还原、根权限门禁升级取消，以及本地隔离 WebDAV 备份与坏包/ZipSlip 拒收及确认恢复，`P01b.01–P01b.10` 10/10 全部实机通过。 | 选中项准确，失败可回退，备份可还原。外部请求另获用户许可，地址和凭据不公开（`P01b` 10/10 已闭环） |
| P02a | Armada Control · 实机已验证 | 切换全局和游戏电源配置、性能调整、风扇曲线、充电散热与灯效。[Wave 41B DSH QA](#wave-41b-实机回填dsh-qa) 补通 `P02a.02`：TUNIC 保留启动选项直启、逐游戏 Performance override 与退游 Balanced 回退均实机一致，7/7 全通过。 | 指定配置可读回，实际状态一致。切换游戏恢复原配置，温度和风扇更新可靠 |
| P02b | Armada Control · 开发中 | 测试控制器类型、陀螺仪方向、手势、校准取消、屏幕刷新率和附属屏幕检测。[Wave 36B QA-v14](#wave-36b-实机回填qa-v14) 与 [Wave 40A QA-v18](#wave-40a-实机回填qa-v18) 已实机通过 `P02b.01–.04`（4/6）；[Wave 42A DSH QA](#wave-42a-实机回填dsh-qa) 中设置页加载被确认超时/未批准阻断，官方 `P02b.05` 所要求的屏幕刷新率弹窗仍未测，维持受阻；`P02b.06` 属物理缺附屏边界。 | 控制器无双重输入，校准可取消并还原。无对应硬件的选项有明确说明 |
| P02c | Armada Control · 实机已验证 | 检查 SSH、MTP、桌面、休眠及日志、兼容映射和游戏缓存维护（`P02c.01–P02c.08` 8/8 全通过）。[Wave 21/22](#wave-2122-块-a--插件大考实机回填) 打通 `P02c.01/.07`，[Wave 36B QA-v14](#wave-36b-实机回填qa-v14) 打通 `P02c.05/.06`，[Wave 40A QA-v18](#wave-40a-实机回填qa-v18) 实机补通 `P02c.02/.03/.04/.08`（常规服务开关、风扇/充电最低风扇/性能二级页读回，及休眠日志写入与 100% 还原）。 | 不误关远程管理连接。重启和会话切换逐次确认，缓存与前缀按目标区分，取消后未删除数据 |
| P03a | Armada Emulation · 实机已验证 | 浏览目录和安装状态，测试模拟器安装、替换、更新、取消、卸载和配置重置。QA-AGY074（`aurora.wave111`）单项更新 Steam ROM Manager 2.5.44 → 2.6.3，实包 175510858 字节，SHA-256 `6048f665…` 与官方一致。见 `qa-agy074/stage2/`。本次更新及 L08.11 测试完成后，`aurora.wave112` 驻车 0、45、90 秒均确认真实 `app.ron` 原件摘要及元数据稳定，见 `qa-agy074/w112/`。 | 任务可追踪和取消，失败保留可用版本，配置重置不牵连游戏或存档 |
| P03b | Armada Emulation · 缺口 | 为隔离样本建立快捷方式、实际启动并移除，检查重载与桌面入口。2026-12-25 `qa-agy030`（`aurora.wave96`）与 `QA-AGY067`（`aurora.wave105`）已依次实机闭环 `P03b.01–P03b.04`（`4/5`：Azahar 快捷方式创建/真实 Vulkan 启动/移除与 `PluginLoader[1976]` 实机重载并重开活面板）；`P03b.05` 实机桌面入口仍未测，维持缺口。 | Aurora 中存在可运行条目，仅清理本次由插件创建的条目，不改原 Steam 库（`P03b.01–.04` 4/5 通过，待 `P03b.05` 桌面入口实测） |
| P04a | Armada Store · 实机已验证 | 测试目录、Android 搜索与手选导入、安装、替换、批量更新、取消、失败后重试。2026-12-25 qa-agy010/012/013/028（`aurora.wave89a`/`wave90`/`wave96`，`ssot-agy028-verified.md`）依次补齐 Android 搜索、手选导入、应用安装/替换（`v1 → v2` 同 ID 就地替换与坏包拒收）、`Updates4` 批量更新与 `Cancel All` 洁净取消、失败重试不重复安装，`P04a.01–P04a.08` 8/8 全部实机通过。 | 所选应用与实际任务一致，失败无虚假成功或重复安装，未选择的应用不导入（`P04a` 8/8 已闭环） |
| P04b | Armada Store · 实机已验证 | 从商店创建 Aurora 快捷方式，启动、退出、移除、重载和切换应用。2026-12-25 `QA-AGY067`（`aurora.wave105`）实测 `.05` 重载并重开面板。2026-12-26 W124 通过 [`.01` 创建快捷方式](odin3-features.zh-CN.md#2026-12-26-w124--p04b01-创建应用快捷方式)和[`.04` 移除后保留用户条目](odin3-features.zh-CN.md#2026-12-26-w124--p04b04-移除后保留用户条目)，W128 从非 Steam 库[启动指定应用 `.02`](odin3-features.zh-CN.md#2026-12-26-w128--p04b-指定应用启动)，[退出应用 `.03`](odin3-features.zh-CN.md#2026-12-26-w128--p04b-前台复测) 后回库。W130 [从 TestA 切换到 TestB](odin3-features.zh-CN.md#2026-12-26-w130--p04b-切换应用)，完成 `.06`，共 6/6。 | 名称、图标、参数和归属可复核。卸载保留用户自建项，不写回 Steam。W128 默认环境未在掌机显示 TestA，顶部标题栏复现。使用隔离的新版显示组件后，[实机确认应用在前台显示](odin3-features.zh-CN.md#2026-12-26-w128--p04b-前台复测)。返回键与关窗分两步完成，包进程和容器未自动退出。W130 通过私有副本加载 Armada 上游 PR 1163 的显示 HAL，在嵌套 Sway 下关窗回库后点原生“停止”，补证 `.03` 两项运行环境分别退出。两次启动之间未手工清理进程。 |
| P05a | Wine Cellar · 实机已验证 | 测试设置读取与保存、工具管理服务连接、版本列表和后端恢复。[Wave 21/22](#wave-2122-块-a--插件大考实机回填)已实机打通本地声明式桥接与 `127.0.0.1:8887` WebSocket 连接、4 次 `UpdateState` 读取及 10 个 `available_compat_tools` 列表展示（`P05a.01–.03/.05–.06` 通过）；[Wave 30 QA-v9](#wave-30-实机回填qa-v9) 完成 `P05a.04` 持久化授权落盘重启回读与 Dashboard 完整渲染（6/6 通过）。 | 断线可重试，实际工具目录与展示一致。读写设置成功不代替版本管理 |
| P05b | Wine Cellar · 实机已验证 | 为测试游戏选择 Wine 或 Proton 版本，测试安装、移除和全局默认检测。[W124 实机复核](odin3-features.zh-CN.md#2026-12-26-w124--p05b02-指定-proton-版本)通过 `.02`，[W127 实机复核](odin3-features.zh-CN.md#2026-12-26-w127--p05b01-指定-wine-版本)通过 `.01`，共 7/7。 | 《暴走大鹅》实际进程在选定的 ARM64 Proton 宿主中使用 Wine 11.0。清除 Wine 选择后宿主保留。原 Steam 配置不变。取消后窗口迟到、运行状态漏报、Guide 窗口高度与退游回焦另行跟踪。 |
| P06a | LSFG-VK + SGSR · 实机已验证 | 设置全局与逐游戏超分、补帧、帧率优化、分区覆盖与重置，检查语言和 DLL 重扫。[Wave 40A QA-v17](#wave-40a-实机回填qa-v17) 实机闭环 `P06a.01–.05`（全局档位核对、纯手柄切 `关闭补帧1× 原生画面`、实时落盘、重启持久化回读与快照 0 差异还原，9/9 通过）。 | 游戏启动参数和实际输出匹配，真实帧率与补帧后输出分列，切换游戏不串配置 |
| P06d | LSFG-VK + SGSR · 实机已验证 | 在插件原界面核对全局、逐游戏及层的最新上报。第八/二十五/二十八轮、[Wave 18–19](#wave-1819-实机回填)（`P06d.03` 全局状态）、[Wave 21 块 D](#wave-21-块-d-实机回填)（`P06d.02` 识别目标）、[Wave 42A DSH QA](#wave-42a-实机回填dsh-qa)（`P06d.05` `status-553420.json` 原生 `≈60.09` / 输出 `≈120.18 FPS` 成对读数）与 [Wave 55 qa-dsh42](#wave-55-实机回填qa-dsh42-p06d04)（`aurora.wave53` TUNIC `553420` 原装面板创建独立配置、`flow_scale 0.75→0.70` 跨重启/退游读回与跟随全局还原，全局及 35 邻游零变动）依次闭环，`P06d.01–P06d.07` 7/7 全部实机通过。 | 识别当前游戏，分清保存值、原生帧与输出帧。处理过期上报，读取时不意外改写 Vela（注：`P06d.04` 未量化 `flow_scale` 对实测帧率的影响，`P06d` 7/7 已闭环） |
| P06e | LSFG-VK + SGSR · 实机已验证 | 在原界面编辑、取消并确认补帧与超分设置。[Wave 39B QA-v16](#wave-39b-实机回填qa-v16) 闭环 `P06e.01/.04/.05`，[Wave 40A QA-v17](#wave-40a-实机回填qa-v17) 实机闭环 SGSR `边缘方向抗锯齿滤波` 编辑保存与 `< 拒绝` 0 写入（5/5 通过）。 | 原装面板编辑、取消、确认保存与还原全部闭环。旧版[图层记录](archive/odin3-decky-research.zh-CN.md#图层热切换焦点和帧率数据)只作为历史基线 |
| P06b | LSFG-VK + SGSR · 实机已验证 | 通过 Armada Control 切换 Turnip 动态、sysmem 与 GMEM，复核面板刷新率、校准与还原。2026-12-25 qa-agy013/023/040（`aurora.wave90`/`wave95`/`wave99`，`ssot-agy023-verified.md`/`ssot-agy040-verified.md`）依次补齐帧数优化页显示、Turnip 动态持久化三档切换、Megabonk（`3405340`）全进程树 15/15 `TU_DEBUG=sysmem`/`gmem` 实机生效与逐字节还原，以及 QAM 性能页 `120 Hz → 60 Hz → 120 Hz` 下 LSFG-VK + SGSR 实测刷新率 `120.10 → 60.05 → 120.08 Hz` 联动与校准还原，`P06b.01–P06b.06` 6/6 全部实机通过。 | 跨插件 Turnip 写入生效、面板刷新率联动与校准还原均已实机闭环（`P06b` 6/6 已闭环） |
| P06c | LSFG-VK + SGSR · 实机已验证 | 查看任务，用隔离的可终止测试进程验证结束操作和资源清理的取消路径。[Wave 36B QA-v14](#wave-36b-实机回填qa-v14) 实机验证隔离 `sleep 67`（PID `14161`）列出 → `end_task` 精准 `SIGTERM -15` → `remaining=0` 零误杀（4/4 通过）。 | 目标信息准确，取消无副作用，授权后仅处理选中任务，保护会话、游戏和系统服务 |
| P07 | Odin3 NPU Power · 实机已验证 | 仅查看 NPU 状态、各档实际参数和 Vela 服务，不开放写入。12 月 16 日 120 Hz Sway Vulkan 实机在 QAM → Decky 打开原装面板（`d_npu4`–`d_npu6.png`）：顶部明确标示「只读」，实时显示 `NPU 空闲 (当前无推理任务)`、`HMX 48.2°C · HVX 47.5°C · DDR 49.8°C`、`整机 2.5 W (USB-PD) · 电量 100%`、`补帧引擎 已接管 · 系统 NPU 守护 已接管`；全部性能/功耗档位、核心/总线电压上限（`SVS..MAX`）、帧间深度休眠与 `vela-npu.service` 开关均呈置灰只读态，且与底层 `systemctl is-active vela-npu.service`（`active`、`fsr4npud --power-preset auto`）一致，`/run/vela-npu/power/` 目录零写入。 | 状态与 Vela 一致，读状态无写入。后端修复并重新确认前不调档、不重装、不切服务 · [Wave 9 回填](#wave-9-实机回填)：历史状态只签只读面板；生产写入不在已验证范围 · [Wave 21/22](#wave-2122-块-a--插件大考实机回填)：`aurora.wave22` 实机已通过原生显式确认完成 `set_npu_profile ["eco", null]` 真写入（`/run/odin3-npu-governor/config.bin` `seq 1668→1670`、`preset_id 6(auto)→0(eco)`，`/run/vela-npu/power/` 写入 = 0） · [Wave 26 QA-v7](#wave-26-实机回填qa-v7)：`aurora.wave26` 实机经原生确认从 `Eco` 真切回 `Auto`（`seq 1670→1674, preset_id=3, mode=2, power_mode=1`），关 QAM 重入 2 次零断连（10/10 全通过）。 |
| P08 | Tech Collections · 实机已验证 | 加载数据，筛选并预览匹配项，手选生成、修改、重复导入、删除测试收藏夹。第十五轮 / 第三十一轮 / Wave 42H（`qa-dsh12`）/ 2026-12-25 `qa-agy042`（`aurora.wave99` `411e1ad6…`，`ssot-agy042-verified.md`）依次闭环只读预览、类别/最少游戏数/隐藏已有三项筛选（`3→1→2→3`、`0/3`、`2/3` 实屏目检与零写 shelf）、分组手选导入、OSK 草稿编辑与显式落盘、重复导入幂等、单次确认删除、重开保留及禁止写回 Steam VDF，`P08.01–P08.08` 8/8 全部实机通过。 | Aurora 本地收藏成员匹配且重开保留。相同数据幂等，无自动导入、误删及 Steam 写回（`P08` 8/8 已闭环） |
| P09a | Vela · 实机已验证 | 检查逐游戏目标、模型、分辨率、快速网格、精确模式、NPU 超分与补帧、全局暂停及重置。第九/二十六/三十二轮、[Wave 14–15](#wave-1415-实机回填)、[Wave 50 qa-dsh32](#wave-50-实机回填qa-dsh32-p09a08-pass)（`P09a.08` TUNIC 实际 NPU 超分 `1280×720→1920×1080`、NPU jobs `5163→9014` 且零串游）、[Wave 56 qa-dsh43](#wave-56-实机回填qa-dsh43-vela-p09a040510)（`P09a.04/.05/.10` CuNNy↔HQ 实时切模、`600p (2×)` 分辨率生效与全局暂停/恢复）、[Wave 56 qa-dsh47](#wave-56-实机回填qa-dsh47-p09a11)（`P09a.11` 仅重置目标游戏）、[Wave 70 qa-dsh80](#wave-70-实机回填qa-dsh80-p09a12)（`P09a.12` Sora `3447040` 仅修复目标窗口 `1280x720→Default`）与 2026-12-24 `qa-agy002`（`aurora.wave87b` `a73dfde9…`，`P09a.07` Sora 精确模式 `npuexact 1→0→1` 与 `P09a.09` TUNIC CuNNy+FG 2× `rife415_lite` NPU 实际补帧）依次闭环，`P09a.01–P09a.12` 12/12 全部实机通过。 | 模型和输出实际切换，全局暂停可恢复，启动、退出和窗口修复只影响目标游戏（`P09a.11/.12` 限实机行为验收、不推离线 v2 gate，`P09a` 12/12 已闭环） |
| P09b | Vela · 实机已验证 | 验证功耗联动、冲突提示、更新准备、迁移、取消、回退和报告预览。第九/二十一/三十二轮、[Wave 20 块 C 实机大考](#wave-20-块-c-实机大考)、[Wave 57 实机回填（qa-dsh51/53）](#wave-57-实机回填qa-dsh51-p09b05) 与 2026-12-25 `qa-agy013` / `QA-AGY052`（`aurora.wave90`/`wave101`，`PluginLoader v3.3.1` root WS RPC，`ssot-agy052-verified.md`）依次闭环 NPU 就绪、自动功耗、功耗切换联动（`/run/vela-npu/power/` 零写入）、冲突提示、更新准备、隔离插件 `AGY Vela Iso` 本地迁移升级与坏包拒收（`found-iso-step-7.png`、`p09b-06-iso-corrupt-rejected.png`）、原装更新取消模态、已验证备份回滚与洁净卸载（`p09b-07-iso-rolled-back.png`、`p09b-08-iso-uninstalled.png`，线上 `upscale` 73 文件 S0 与 `Wine Cellar 0.1.7` 完好）、报告脱敏预览与未确认零外发，`P09b.01–P09b.10` 10/10 全部实机通过。 | 与 NPU 插件一致。取消后无安装、卸载或外发。报告先脱敏、预览，获明确授权后才发送（`P09b` 10/10 已闭环） |
| P10 | 跨插件 · 实机已验证 | 分别在 Steam 游戏和非 Steam 快捷方式中组合 Armada Control、LSFG、Vela 与 NPU 设置，再切换游戏并退出。第十九/二十一轮（`P10.04–P10.07/.09` 包装器单次注入、保留启动参数与环境变量、保持 `DSI-1 hdr:false`/120 Hz 一致与退出还原）与 2026-12-24/25 `qa-agy004`/`qa-agy007`（`aurora.wave88` `41e89e29…`：四插件共存态真启 Steam 游戏 TUNIC `553420` 并切换 Megabonk `3405340` 零串游泄露；`非 STEAM 18` 真启快捷方式 `000-agy-test-nonsteam` 完整保留含空格引号参数、环境与 `armada-game-launch` 包装；构造 LSFG+Vela 双帧生成冲突弹出 `modal="launch_failure"` 阻断且零静默覆盖，`B` 取消还原）依次闭环，`P10.01–P10.09` 9/9 全部实机通过。 | 包装器只添加一次，保留原参数、路径引号、环境与 HDR 状态。冲突先解释并交用户决定，不静默覆盖，退出能恢复（`P10` 9/9 已闭环） |

## 版本验收与例外

当前没有依据本清单宣布整机替代完成，也未将尚未实现的功能自动列为例外。对照官方游戏模式和本机实际菜单逐屏复核，发现遗漏即新增行。涉及隐藏菜单、长按组合键、断网状态、错误恢复和辅助功能的入口也需要单独记录。

| 日期与构建 | 用例编号 | 实际会话、路径和输入 | 结果及脱敏证据 | 回退情况、剩余问题和用户决定 |
| --- | --- | --- | --- | --- |
| 首轮基线 `d93ec0c` | B01–B05 | 临时独立 Gamescope 会话，ARM64，临时 Xbox 360 虚拟设备 | 只覆盖上方五项 | 未验证默认开机、游戏实跑、按键及退出恢复 |
| 开发分支 `06155c1`、`d17213c` | B06–B07 | GitHub ARM64 构建 | 见首轮构建边界 | 后续工作流和实机结果须按实际提交追加 |
| 3c0a674，Sway 构建 69b7de7，呈现工具 8767469 | B07、W01、W02、W07、W09 | ARM64 CI 和掌机独立命名空间 | 3c0a674 的 CI 通过 155 项，忽略 1 项。另见[各后端数据](archive/odin3-compositors.zh-CN.md) | 仅临时目录，正式安装未动。无实体直出结论 |
| 2026-12-15，c7f3bb3 | A01–A02、D05–D06、W12、W21 | 开发包及单独前端实验，Odin 3 虚拟屏，合成按键 | [构建与菜单证据](odin3-decky-host.zh-CN.md#整包与合成器联调)及[色彩协议](odin3-hdr.zh-CN.md) | 仅在临时目录运行，已清理。未切换物理会话、操作真实插件设置或游戏存档 |

在申请更改日常默认启动项之前，汇总每一项通过证据、仍有差异的具体行为、明确不支持的范围与恢复路径，交用户决定。未回答前保持现有默认启动方式。

## Wave 20 块 C 实机大考

- 范围：Odin 3 实机基于 `aurora.wave20`（`503e2239`）执行全量 Decky 插件实机复核，全程未改动正式 `/var/home/armada/Applications/Aurora/` 与 `/run/vela-npu/power/`。
- `P09b.03` 转**通过**：Vela 0.25.1 显式确认 `set_npu_power_mode ["perf",null]` 切换性能档并恢复 `["auto",null]`，`/run/vela-npu/power/` 零写入。
- `P06a.06–.09`、`P06d.01` 复验稳态通过：`LSFG-VK + SGSR` 原 `t.output_fps.toFixed` 遇 `null` JS 崩溃已消除，5 页签与控件完整渲染，`update_settings` 受原生权限弹窗守卫；`P09a.01–.03`、`P09b.01–.02/.04`、`D04.01/.03/.04`、`P08.01/.08`、`D03.04` 均已维持通过态。
- 实机捕获 3 项精准根因待 Wave 22 复验：① `Odin3 NPU Power 0.1.1` `set_npu_profile` 线协议 `args` 双重包装致 `preset must be a string`；② `Wine Cellar 0.1.7` Python 3.14 `forkserver`（`import sys;` 前缀与尾部 `argv0`）触发 `loader_ancestry` `NotLoaderOwned`；③ `Armada Control 0.1.0` `sanitize_armada_initial_config` 静态兼容工具表拒收 `armada-proton`/`peanuts-direct` 触发 `Aurora 服务不可用`。

## Wave 21 块 D 实机回填

- 范围：Odin 3 实机基于 `aurora.wave21`（`e692b532`）执行块 D 验收核对，严守各细项原始验收定义，不虚报未达成写入/效果对照的项。
- `P06d.02` 转**通过**：活动游戏 `The Witness` 运行中打开 `LSFG-VK + SGSR` Tab 3 `Odin3`，准确识别单游戏目标 `The Witness`（跟随全局）；`P06d.04`（独立逐游戏状态）与 `P06d.05`（原生/输出帧率对照）仍保持受阻。
- Tab 4 `SGSR` 与 Tab 5 `帧数优化` 面板可读/渲染复验：`P06b.01`（帧数优化页显示）原已为通过；`P06b.02–.06`（Turnip 动态/sysmem/GMEM 跨插件写入、刷新率联动、校准还原）与 `P06c.01–.03`（任务列表/结束指定测试进程/清理资源取消）均超出面板渲染范围，保持受阻。
- 既绿项复核与受阻项边界：`G07.01`、`G08.15`、`G09.08`、`S05.07` 原已为通过（本轮作为块 D 锚点补证，不重复计数）；`A04.06/.07`（独立桌面 Plasma 窗口归属与手柄持有者往返）仍缺实机往返证据，保持受阻。

## Wave 21/22 块 A & 插件大考实机回填

- 范围：Odin 3 实机基于 `aurora.wave21`（块 A）与 `aurora.wave22`（QA-v5 插件大考）执行全量验收回填，严守各细项原始定义，未改写或未闭环切回的项均不虚报。
- `P05` `Wine Cellar 0.1.7`（`P05a.02`、`.03`、`.05` 转**通过**）：`NotLoaderOwned` 彻底消除，`aurora-decky-bridge: declared local bridge prepared/open/verify_backend declaration="wine-cellar-0.1.7-local-read" outcome="verified"`；`127.0.0.1:8887` WebSocket 实连收到 10 个 `available_compat_tools`（`Proton 10.0/11.0/ARM64/Experimental/GE-Proton/Armada Proton/CachyOS`）与 4 次 `UpdateState`；放行「允许本次打开期间」后 `< Wine Cellar` 管理页展示 `Dashboard / ProtonGE / Luxtorp / Installed` 真实工具列表且无红字报错。未做写入验证的 `P05a.04`（保存设置）及 `P05b.01–.04`（指定版本/安装/移除）保持受阻，`P05a` 场景维持开发中（5/6 通过）。
- `P02` `Armada Control 0.1.0`（`P02c.07` 转**通过**，`P02c.01` 补证）：`get_compat_applied []` 选「本次会话信任此插件」后 `get_initial_config []` 不再二次弹窗，放行后进入 `< Armada Control` 主设置面板（`默认设置: 默认 Proton: Proton 11.0 CachyOS (ARM64)`、`应用于新游戏`、`游戏分辨率: 默认`），`Error: Aurora 服务不可用` 彻底消失。未实测写入的 `P02a.01–.06`、`P02b.01–.06`、`P02c.02–.06/.08` 保持受阻。
- `P07` `Odin3 NPU Power 0.1.1`（`P07.01–.10` 原已全绿，补记真写入实证）：原生确认框显示 `set_npu_profile ["eco", null]`，放行「仅允许这一次」后 `PluginLoader[2173]: NPU profile -> eco`、`/run/odin3-npu-governor/config.bin`（128B `UPNO` seqlock）字节实证 `seq: 1668 -> 1670`、`preset_id: 6(auto) -> 0(eco)`、`/run/vela-npu/power/` 写入 = 0、底部 Toast 与 `✓ 省电静音档 Eco` 实屏通过；`Auto` 切回待下次复验。
- 全 6 类真实 Steam 游戏矩阵（`aurora.wave21` 块 A + `aurora.wave22` QA-v5）：《The Witness》（`210970` 多窗启动器）、《TUNIC》（`553420` Win64 DX11）、《Katana ZERO》（`460950` Win32 PE32 SD 卡）、《VVVVVV》（`70300` Linux FEX + 3 份云存档）、《Megabonk》（`3405340` Win64 强 Steam Input）等 6 类实机全通，均满足 Sway `focused=true visible=true fs=1` + Steamclient `Request::Hello` + Vulkan Overlay + 退游 `restore-home` 零残留 + 云存档 `remotecache.vdf` 零破坏 + DPU 增量 0。对应 `W11`、`W16`、`G01a/b`、`G06`、`G12`、`G17.07` 台账均已维持通过态（本轮作为稳态复验补证，不重复计数）。

## Wave 24 块 B & 手柄/性能大考实机回填

- 范围：Odin 3 实机基于 `aurora.wave24`（首次开启 `AURORA_QA_STATE_FILE`）完成 Mission 1（背键/震动/双游性能覆盖）与块 B `<300 MB` 免费沙盒全链路实测（样本 `1281930 tModLoader`，197.5 MB；289 份 Steam VDF `VDF_OK`，付费大作零触碰）。
- **`G08.10` 转通过 & `G08` 升为实机已验证（15/15）**：主列表常驻露出 `P1 (R4)..P4 (L5)`，修改 `P1` 为 `a` 立刻原子落盘 `~/.config/steaminrust/paddle_config.json`，测完还原。
- **`G09.07` 转通过 & `G09` 升为实机已验证（9/9）**：输入测试页一等按钮 `Y · 测试震动` 清晰可见；无 `EV_FF` 时诚实提示「未检测到振动端点」；启用 `EV_FF+FF_RUMBLE` 虚拟手柄首按与间隔 `1.01s (>600ms)` 二按均被 `/dev/uinput` 底层实捕双脉冲 `UPLOAD/PLAY`。
- **`S04.11` 转通过 & `S04` 升为实机已验证（11/11）**：`store_ready=true`，`VVVVVV (70300)` `reason="override" profile=Some(Performance) baseline=Some(Balanced)` → 退游 `reason="restore" profile=Some(Balanced) remaining_baseline=None` → `The Witness (210970)` `reason="idle"` → 清除恢复 `Global/Balanced`。
- **块 B 沙盒（`L08.10`、`.12`、`L09.08`、`L10.04`、`.05`、`.08`、`.11` 转通过 & `L10` 升为实机已验证 11/11）**：`1281930 tModLoader` 完整下载 207 MB（`appmanifest_1281930.acf StateFlags=4`），手动暂停 4.6s 网络归零 + 恢复续传无重下，磁盘预分配与网络速率解耦；带宽限速实测 `9.5 MB/s` → `0.7–2.8 MB/s`（耗时 >16s）；完整性校验 `942/942` 正常；机身内置 → microSD `/run/media/armada/EG8Y7` 跨库迁移 29s（`sd_mf=True int_mf=False sd_dir=True int_dir=False`、`VDF_OK`）；彻底卸载零残留（`INSTALLED_TOTAL=133`、`VDF_OK`）。未在本轮单独实测的 `L08.11`、`L08.14`、`L09.09`、`G01c.05`、`S08.08` 均保持受阻，不虚报。

## Wave 26 实机回填（QA-v7）

- 范围：Odin 3 实机基于 `aurora.wave26` 完成定向验收（`DPU_BEFORE=15 -> DPU_AFTER=15` 增量 0、`VDF_OK`、`INSTALLED_TOTAL=133`、`/run/vela-npu/power/` 0 写入）。
- **`P07.04` 补证（`P07` 10/10 实机已验证）**：`Odin3 NPU Power` 经原生权限弹窗从 `Eco` 真切回 `✓ 智能动态能效（推荐）(Auto)`（`journalctl`: `NPU profile -> auto core_max=MAX bus_max=MAX`，`/run/odin3-npu-governor/config.bin` `seq 1670->1674, preset_id=3, mode=2, power_mode=1`），且关 QAM 重入 2 次零断连。
- **`G17.08` & `G17.09` 转通过（`G17` 9/9 实机已验证）**：`Media -> 游戏录像片段` 正常加载，点击 `播放视频` `ffplay` 1080p 全屏回放正常、`B` 键干净退出 0 僵尸进程；`裁剪片段` 8s→3s 导出 `aurora_clip_70300_20261222_173000_trim_0_3.mp4`（`ffprobe`: `h264/aac`, `3.018594s`），原片 SHA-256 100% 不变。
- **`L08.14` 转通过（`L08` 维持开发中，仅余 `L08.11` 待测）**：活跃下载 `1281930`（`3151 KB/s`）时打开电源操作触发红框警示弹窗，默认焦落 `取消`，按 `A` 取消后下载未中断并持续以 `2177–5180 KB/s` 续传。
- **`L09.09` 转通过（`L09` 9/9 实机已验证）**：关闭「允许游戏时下载」后启动 `1281930` 下载，进 `VVVVVV (70300)` 自动暂停降至噪声 `4–13 KB/s`，退游自动恢复至 `666–1496 KB/s`。
- **`P04a.01` & `P08.01` 复验补证**：`Armada Store 0.2.0` 授权后无报错完整渲染 5 大分类且未篡改用户快捷方式；`Tech Collections` 取消隐藏 + 授权 + 扫描 12,251 项本地库预览分类。`P08.04–.06`（离线态同步报错 `Error: Steam returned no collection ID`）与 `P05a.04`（停在 `Preparing...`）以及未覆盖的 `P04a.02–.08` / `P04b.*` / `P08.02–.03` 均维持原状态，不虚报。

## Wave 28/29A 实机回填（QA-v8）

- 范围：Odin 3 实机基于 `aurora.wave28_29a` 执行定向验收，严守零虚报原则（`A06.06`、`D04.08` 维持原状态）。
- **`G15.08` 转通过（`G15` 维持开发中，8/9）**：实机启动退出 `VVVVVV (70300)` 弹出 `VVVVVV 的存档已上传至 Steam 云`，私有云缓存 `70300.json` 4 份文件 SHA-1 确认、`cloud-pending.json` 清空为 `[]`，0 改官方 `remotecache.vdf`。
- **`D04.09` 转通过（`D04` 维持开发中，8/12）**：实机 `QAM → Decky → 管理插件 → Tech Collections → 重新加载插件` 弹出确认框（默认焦 `< 取消`），确认后返回回执 `Decky Loader 已确认更改。`。
- **`G05.04` 转通过（`G05` 8/8 升为实机已验证）**：`The Witness (210970)` 临时指定不存在工具 `agy-missing-proton-qa8` 启动立即弹出清晰中英双语诊断弹窗且按 `B` 干净恢复。

## Wave 30 实机回填（QA-v9）

- 范围：Odin 3 实机基于 `aurora.wave30 + host.js.wave30` 执行定向验收（业务期 DPU 增量 = 0、VDF 0 新变动），严守零虚报原则（`P08.04–.06` 受系统 `PluginLoader` Python 3.14.8/3.14.10 C API 不匹配阻塞，`W21.04`、`N07.08`、`C10.07` 均维持原状态）。
- **`P05a.04` 转通过（`P05a` 6/6 升为实机已验证）**：Wine Cellar 经 `wine-cellar-0.1.7-local-read` 校验彻底突破 `Preparing...`，完整渲染 Dashboard 5 个已装兼容工具与 `Runner Actions`，持久化授权落盘重启回读无重复弹窗。
- **`G15.07` 转通过（`G15` 9/9 升为实机已验证）**：移走本地 `levelstats.vvv` 启动 `VVVVVV (70300)` 精准拦截弹出 `Steam 云冲突`（默认焦 `× 取消`）→ 创建回滚备份 → 从 Steam Cloud 逐字节拉回 `levelstats.vvv`（SHA-1 一致）并进游。

## Wave 34A 实机回填（QA-v10）

- 范围：Odin 3 实机基于 `aurora.wave34a`（SHA-256 `338fe1dd`）执行定向验收，严守零虚报原则（`D04.10–.12` 维持原受阻状态，`D04` 整场景维持开发中）。
- **`A06.06` 转通过（`A06` 7/7 升为实机已验证）**：实机开启 `AURORA_QA_UPDATE_REHEARSAL=1`，进 `设置 → 系统 → 软件更新 → 在临时文件夹中测试更新中断恢复`，Toast 与状态栏均回报 `临时目录回滚验证通过`，正式包 stat 零变动。
- **`D04.08` 转通过（`D04` 维持开发中，9/12）**：实机 `QAM → Decky → 管理插件 → Tech Collections (v0.1.3) → 禁用插件 → 确认`，UI 回读 `Decky Loader 已确认更改。`，`PluginLoader` 0.0s 停止，`/var/home/armada/homebrew/settings/loader.json` 落盘 `"disabled_plugins": ["Tech Collections"]` 且重启 `aurora.wave34a` 后回读保持禁用，测完已通过 WS RPC 100% 恢复启用。

## Wave 35B 实机回填（QA-v11）

- 范围：Odin 3 实机基于 `aurora.wave35b`（SHA-256 `e7437ffd`）执行定向验收，严守零虚报原则（`N07.08`、`P03b`、`G02a.05` 等未过项维持原状态）。
- **`G16.06` & `G16.07` 转通过（`G16` 7/7 升为实机已验证）**：实机触发 `VVVVVV`（`70300`）真实 `cloud_conflict` 双栏对账弹窗（本地 vs 云存档 + 回滚备份提示 + 4 按钮，`B` 取消未污染云端、`remotecache.vdf` 0 变动）；`chmod 000 levelstats.vvv` 精准拦截 `Permission denied (os error 13)` 弹 `launch_dialog` + Toast，恢复 `chmod 600` 后自动重试同步恢复。
- **`C10.07` 转通过（`C10` 8/8 升为实机已验证）**：纯手柄进 `VVVVVV`（`70300`）`Start` 齿轮 → 属性 → 通用 → 语言选 `法语`，立即出现 `更新游戏以使用法语（预览）` 与 `✓ 已选择`（3/3 视觉 PASS，测后还原 `appmanifest_70300.acf`）。

## Wave 36B 实机回填（QA-v14）

- 范围：Odin 3 实机基于 `aurora.wave36b` 执行定向验收，严守零虚报原则（`P06d.04/.05`、`S05.09`、`W21.04`、`P09a.04`、`L11.06` 等未覆盖实证项均维持原状态）。
- **`P06c.01` / `P06c.02` / `P06c.03` 转通过（`P06c` 4/4 升为实机已验证）**：实机隔离测试进程 `sleep 67`（PID `14161`）精准列出 → `end_task` 发送 `SIGTERM -15` 精确终止 → `remaining=0` 零误杀，资源清理取消路径无副作用。
- **`P02a` / `P02b` / `P02c` 实机回填（各场景维持缺口，不虚报未测写入项）**：
  - `P02a.01`/`.04`/`.05`/`.06` 转通过：`default_profile balanced->eco->balanced` 切换并独立回读还原，风扇、散热 `50°C` 与 RGB 实机读通（`P02a` 5/7）；
  - `P02b.01`/`.02` 转通过：`deck-uhid` 与 `gyro.enabled true->false->true` 切换并独立回读还原（`P02b` 2/6）；
  - `P02c.05`/`.06` 转通过：设备/面板校准/关于/休眠日志全读通，0 触碰 sshd/Wi-Fi（`P02c` 4/8）。
- **既绿项稳态复验补证（不重复计数）**：
  - `P09a` / `P09b`：实机 `preset auto->eco->auto` 与 `npu_power_mode auto->eco->auto` 独立回读通过（补证 `P09b.03`，不虚报 `P09a.04` 真游戏模型切换）；
  - `P05b`：`:8887` WebSocket 101 握手与 7 兼容层工具列表实机复验读通（补证 `P05b.06`，未做指定版本启动/安装移除故不虚报 `P05b.01–.04`）；
  - `L10.05`：`VVVVVV` 283/283 游戏本体文件完整性校验通过（不误计入创意工坊依赖 `L11.06`）；
  - `S05.07`：QAM Performance `4 级 · 完整遥测` 实机读回 `5.1 W / 3.3 W`（不虚报 `W21.04` 补帧与直出同时工作）。

## Wave 39A/39B 实机回填（QA-v15）

- 范围：Odin 3 实机基于 `aurora.wave39a` 执行定向验收，严守零虚报原则（`N07.08`、`P02a.02`、`W21.04`、`P06a/d/e` 维持原状态；Wave 37B/38B `libwlroots-0.20.so` 仅记为 CI 编绿/已上机，待 QA-v16 实机加载闭环）。
- **`S05.09` 转通过（`S05` 9/9 升为实机已验证）**：`aurora.wave39a` 上真实 Proton/Vulkan 游戏 `TUNIC (553420)` 实机 1080p 视觉核验 MangoHud 叠层清晰显示 `DXVK: 119 FPS | 8.4 ms` 及 GPU/CPU/VRAM/RAM/BATT/帧时间曲线。
- **`W06.02` 转通过**：`TUNIC (553420)` 真机实测 `status-553420.json` 实时输出 `fg_active=true, multiplier=2, actual_gen_frames=184, native_fps=60.06, output_fps=120.13` 且 MangoHud 叠层显示 `119 FPS`（备注：`aurora.wave39b` 待复验 Wine 标题栏无边框）。
- **`P02a.03` 转通过**：QAM 性能面板帧率限制 `off -> 30 -> off` 独立回读 `perf_profiles.json` 闭环。
- **P0 性能硬红线**：`Balanced` 5 条 P0 性能硬红线全通关（`Home` 静置 `2.87% CPU` & `0.91–0.99 Hz`、`blank-frame=0`）。

## Wave 39B 实机回填（QA-v16）

- 范围：Odin 3 实机基于 `aurora.wave39b` 及新版私有 `libwlroots-0.20.so` 执行定向验收，严守零虚报原则（`P06a.01–.05`、`P06d.04/.05`、`P06e.02` SGSR 超分编辑与 `P06e.03` 修改后取消等未覆盖子项均维持原状态）。
- **`N02.08` 转通过（`N02` 7/10 维持开发中）**：`aurora.wave39b` 实机 `StoreApp -> 作为礼物购买...` 弹出安全预确认，默认焦点 `取消`，实测 `B` 与默认焦点 `A` 均干净取消回 `StoreApp`，0 跳转/0 扣款/0 购物车残留。
- **`P06e.01` / `P06e.04` / `P06e.05` 转通过（`P06e` 3/5 维持开发中）**：QAM 第 7 个 Decky 图标解锁、Decky Loader v3.3.1 8/8 加载；`LSFG-VK + SGSR` 原生 `Access::Confirm` 弹窗拒绝/仅允许这一次双向闭环；完整中文面板加载，按 `A` 切补帧为 `关闭` 触发 `update_settings` 确认并写回配置，`LSFG 3× -> LSFG 关` 徽章更新；Wave 37A `ToggleField`/`focus.js` 焦点丝滑下移不再卡死；测后 100% 恢复原值。
- **Wave 37B/38B 私有 `libwlroots-0.20.so` 实机闭环**：私有 `libwlroots-0.20.so`（`194497cd...`）已在 `agy-qa-sway.service`（PID `61791`）实机加载（`/proc/61791/maps` 实证），静置零 141k/s 自旋（`0.9% -> 0.2% CPU`，`Page-flip failed=0`），并完成真实 Gamescope 优雅 `SIGTERM`→新版 Sway 热切闭环（`DPU_ERR=0`）。

## Wave 40A 实机回填（QA-v17）

- 范围：Odin 3 实机基于 `aurora.wave40a` 执行定向验收（三红线 100% 绿灯，全程未重启 Sway PID `61791`），严守零虚报原则（`N07.08`、`P02a.02`、`P02b/c`、`G11.01/.02` 等未覆盖子项均维持原状态）。
- **`P06e.02` / `P06e.03` 转通过（`P06e` 5/5 升为实机已验证）**：纯手柄在 SGSR 页编辑 `边缘方向抗锯齿滤波` 并确认保存，`~/.config/lsfg-vk-sgsr/global.json` 实时落盘 `sgsr_edge_dir: true -> false`；再次编辑后按 `< 拒绝`，`global.json` 保持 `false` 0 写入。
- **`P06a.01–.05` 转通过（`P06a` 9/9 升为实机已验证）**：LSFG 页全局档位 UI 与 `global.json`（`fg_enabled: true, multiplier: 2, flow_scale: 0.75`）一致；纯手柄切换 `关闭补帧1× 原生画面` 并批准后 UI 即时刷新、`global.json` 实时落盘 `fg_enabled: false`；重启 `aurora.wave40a` 后 UI 与磁盘持久化回读保持 `fg_enabled: false`；测后快照 100% 还原至初始值（`diff` 0 差异）。

## Wave 40A 实机回填（QA-v18）

- 范围：Odin 3 实机基于 `aurora.wave40a` 执行定向验收（全程未重启 Sway PID `61791`，0 碰 sshd/Wi-Fi，严守零虚报原则；`P02b.05` RGB 页受阻于 `get_rgb` 重试维持受阻、`P02b.06` 外接副屏属物理缺外设边界维持受阻，`P02b` 暂保持开发中）。
- **`P02c.02` / `P02c.03` / `P02c.04` / `P02c.08` 转通过（`P02c` 8/8 升为实机已验证）**：常规服务开关实机读回 `SSH=开 / MTP=关 / 滑动手势=开`（0 碰 sshd/Wi-Fi）；风扇配置 `激进/适中/舒缓` + 充电最低风扇 `0%` + 性能配置二级页完整读回；`启用休眠日志` UI 改写 → 独立回读 `/etc/armada/sleep-debug-hook` 创建与 drop-in 写入 → UI 关闭 → 独立回读 `systemd-suspend.service.d/` 清空 100% 还原。
- **`P02b.03` / `P02b.04` 转通过（`P02b` 4/6 维持开发中）**：`控制器模拟=Steam Deck` 与 `/etc/armada/controller.conf` 一致 + 校准读回；陀螺仪 UI 关闭 → 独立回读 `/etc/armada/gyro.conf: ARMADA_GYRO=0` → UI 开启 → 恢复 `ARMADA_GYRO=1` 100% 还原。
- **`G02a.05` 转通过（`G02a` 7/7 升为实机已验证）**：缺失/失效兼容工具或启动偏好触发清晰 `modal=launch_failure` 报错弹窗，默认焦点「关闭」，干净退回详情页/主页，原设置零篡改、不回退官方 Steam、零崩溃。

## Wave 41A 实机回填（QA-v19）

- 范围：Odin 3 实机基于 `aurora.wave41a` 执行收官实测，严守零虚报原则（未完整通过的 `N07.08`、`P02a.02`、`W40B-01/02` 均维持原状态，不标为通过）。
- **Wave 41A `slot-01`（`Inventory::as_any`）100% 实机 PASS**：纯手柄进入库存不再锁死顶栏 3 图标，0 触控直达 TF2 钥匙与 `重试`。
- **`N07.08` 仍 FAIL（维持原状态）**：掌机侧 `curl` 请求 `priceoverview` 0.66s 返回 HTTP 200，但社区市场出售界面仍报 `无法确认市场手续费，暂时无法出售`。
- **`launch_failure` 根因 100% 实机复现**：确认启动选项被写入 `/usr/libexec/armada/armada-game-launch %command%`，清除后 `TUNIC` 6s 秒启；Wave 41B `a0fccea8` 已白名单接入并编绿上机 `aurora.wave41b`。
- **Wave 40B `W40B-02` 未闭环（当时维持原状态）**：虽已注入 `PROTON_NO_WM_DECORATION=1`，但在 Proton 11 CachyOS 下 `Tunic.exe`（`app_id=steam_app_553420`）顶部蓝色 Wine CSD 标题栏仍存在；[Wave 42A](#wave-42a-实机回填dsh-qa) 撤销自动注入后仍未闭环。
- **Wave 40B `W40B-01` 视觉层 PASS / 输入层待续修（当时维持原状态）**：退游后右侧 QAM 抽屉彻底消失、无双底栏重叠、`org.armada.Power` 自动回退 `Balanced`；但退游后主窗手柄输入响应仍待续修（`PAD_RESPONSIVE_AFTER_EXIT=False`）。该缺陷后续已在 [Wave 42A](#wave-42a-实机回填dsh-qa) 实机闭环。
- **三红线与稳定性记录**：704 `.vdf` 0 改动、正式包 0 改动、活 Sway PID `61791` 与双保活锁全程在线；01:13:58 Home 导航期出现 6 条 `no encoder found for crtc 0`（无黑屏、无 LUT 锁死，已如实记录）。

## Wave 41B 实机回填（DSH QA）

- 范围：qa-dsh1 基于 `aurora.wave41b`（SHA-256 `cc05b11d30173a0da7a122ae50baf696f2788ca24d4bf328a70e60d00ade2414`）执行定向验收；证据根为 `D:\Aurora-Tools\qa-evidence\qa-dsh1\`，结论仅覆盖实际执行路径。
- **`P02a.02` 转通过，`P02a` 7/7 升为实机已验证**：TUNIC 553420 的 `/usr/libexec/armada/armada-game-launch %command%` 启动选项保持不动并直启成功；QAM Performance 逐游戏 override 实测 Performance，退游恢复 Balanced，`perf_profiles.json` 最终还原基线。
- **`P02b.05` 维持受阻，`P02b` 4/6 维持开发中**：会话信任后 RGB 页只读加载成功，30 秒审阅窗在 28 秒仍可见、35 秒过期，未批准的 `set_ssh_enabled(false)` 未派发；这些仅构成部分证据。官方条目是“屏幕刷新率”，本轮未进入/验证对应弹窗，不能计 PASS；sticky 顶栏亦未独立复测滚动驻留。`P02b.06` 仍是物理缺附屏边界。
- **`D04.10` 与 `D04.12` 转通过，`D04.11` 转失败，`D04` 维持开发中**：`agy-test-dummy` 1.0.0 → 2.0.0 升级成功；坏 v3 升级删除 v2 后导入失败且未自动回滚，手工 DOWNGRADE 不算失败回滚；`agy-test-crash` 崩溃隔离时 Loader MainPID 1892 与 9 个真实插件保持在线。
- **异常披露**：P02b 期间一次 InputPlumber `CompositeDevice.SendEvent` 探测产生 2 条 `tokio-runtime-worker` panic；服务保持 active、同 PID、`InterceptMode=0`，无重启、无 DPU 错误，该探测路径已停止，不据此虚报输入路径已修复。
- **末态与红线**：DPU/LUT/enc35 增量 0；704 份 VDF、4085 份 userdata、421 份 remote saves diff=0；正式包 84 文件及 SDDM/Loader manifest diff=0；Sway PID 61791 不变，测试插件与临时授权已清零。

## Wave 42A 实机回填（DSH QA）

- 范围：qa-dsh2 在 `aurora.wave41b` 与 `aurora.wave42a` 上定向复核，最终以 wave42a（源码 `46b57ddd`，SHA-256 `3f35eec92ea95efe61b37611507dd8ec36971fa2634f4c2a77986dd1ef4118a5`）为准；证据根为 `D:\Aurora-Tools\qa-evidence\qa-dsh2\`。
- **`P06d.05` 转通过，`P06d` 维持开发中**：TUNIC 运行中 `status-553420.json` 在 wave41b 与 wave42a 均取得原生/输出成对读数；wave42a 为 `native_fps≈60.09`、`output_fps≈120.18`，`fg_active=true`、`multiplier=2`、`dll_loaded=true`，`actual_gen_frames` 递增。`P06d.04` 独立逐游戏配置/读回未做，不升级场景。
- **`W40B-01` 已实机闭环**：wave42a 上 Alt+F4 退游后 `InterceptMode=0`、`ProfileName=Default`、Armada Power 与 powerd 均回退 Balanced，`PAD_RESPONSIVE_AFTER_EXIT=True`，QAM 视觉仅单底栏。本轮未抓到 `game_idle: controller released` 日志，但总线、输入与视觉结果均为正向；`W40B` 整体因 `.02` 未闭环而不计完成。
- **`W40B-02` 仍 FAIL，不计 PASS**：三个装饰相关 env 已不再自动注入，`PROTON_ENABLE_WAYLAND=1` 保留，但 TUNIC 顶部 0–28px 仍显示“Secret Legend” CSD 标题栏；UseXwayland 受控对照未执行，不能把撤注入等同于标题栏消除。
- **`P02b.05` 保持受阻**：Armada Control 设置页报“确认已超时”，重试后“未批准”，未见刷新率/显示/校准行，`PanelCalibrationModal` 未打开且 0 写入；`set_companion_locked` 弹窗已拒绝。官方屏幕刷新率口径仍未验证。
- **`N07.08` 保持受阻**：导航未进入库存，0 交易、0 市场读取，费用确认没有新增实机证据。
- **LSFG 镜像漂移与还原**：发现持久化配置与 `/tmp`/cache 派生 live mirror 的既有漂移；测试仅同步派生镜像以验证热加载，持久化配置未改，结束后两个派生镜像已按快照逐字节还原。此记录不单独构成产品代码 PASS/FAIL。
- **末态与红线**：wave42a PID 160079、Sway PID 61791 不变，state Home、`modal=null`、`running_game=null`；DPU/LUT/enc35=0，VDF 704、remote saves 421、正式包 84 文件与默认开机项均 0 差异，相关配置基线已恢复。

## Wave 42A 二轮实机回填（DSH QA）

- 范围：qa-dsh3 基于 `aurora.wave42a`（SHA-256 `3f35eec92ea95efe61b37611507dd8ec36971fa2634f4c2a77986dd1ef4118a5`，03:02–03:36）定向复核；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh3\`（`00-session-summary.json` + `manifest/N07.08.json`、`manifest/W40B-02.json`、`manifest/P02b.05.json`）。本轮 0 新 PASS，未实机项不升 PASS。
- **`N07.08` 受阻转失败**：已进入真实库存出售预览（Team Fortress 2「曼恩公司供应箱钥匙」，详情显示可交易/可在市场出售），但只有「重试」没有「上架出售」；按重试后截图与重试前逐字节相同（SHA-256 `A83865C1…`）。临时脱敏 `RUST_LOG=client::market=debug` 显示钱包证据字段类型为 string、full quote `authenticated=true` HTTP 200，却无 `market parsed fee rules` 行（count 0），wave42a 的十进制手续费修复仍未产出可用 fee rules；未提交出售、0 写入。
- **`W40B-02` 仍 FAIL**：原生 UI 已持久化 `display.proton_driver=use_xwayland`（`553420.json` SHA-256 `3613e149…`），但 Tunic.exe 相关进程无 `PROTON_ENABLE_WAYLAND` / `PROTON_USE_WAYLAND` / `WINE_GRAPHICS_DRIVER` 三 env；Sway 窗口仍是 `xdg_shell`（非 xwayland），顶部 0–28px 仍见“Secret Legend”蓝色 CSD。Aurora 进程 `^DISPLAY=` count 0 且无 Xwayland 进程，`odin_display.rs` 在 `DISPLAY` 未设时提前返回，偏好被静默忽略；测试创建的 `553420.json` 已删除并重启 aurora 服务，回到 Home。
- **`P02b.05` 保持受阻**：Decky「插件请求」确认循环（`get_initial_config []` → `set_companion_locked [false]`），会话信任/仅允许一次后仍反复弹同两窗；始终未加载 Armada Control 设置页、未见刷新率/屏幕/校准行、`PanelCalibrationModal` 未打开、0 面板写入。
- **红线与末态**：DPU/LUT/enc35 增量 0；VDF 704、userdata 4085、remote saves 421、正式包 84、boot manifest 均 0 差异（QA manifest 记录 rc=0）；Sway PID 61791 全程未变、私有 `libwlroots-0.20.so` 仍映射；末态 Home、`modal=null`、`running_game=null`；`agy-test` 残留 none，临时 RUST_LOG 已逐字节还原。

## Wave 42B 实机回填（DSH QA）

- 范围：qa-dsh4 基于 `aurora.wave42b`（SHA-256 `ae34faf1ddd27751f4427271866e6f7d9516d3bf63f95cc9b6fc978c5ab3aa39`，03:50–04:06）只测 `D04.10–D04.12`，用 Decky Loader 3.3.1 loopback WS 两阶段确认；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh4\`（`00-session-summary.json` + `manifest/D04.10.json`、`manifest/D04.11.json`、`manifest/D04.12.json`）。本轮 0 新 PASS，计数不变。
- **`D04.10` 复核通过**：`agy-test-dummy` 1.0.0 → 2.0.0 正常升级；`get_plugins`、`package.json` 与 heartbeat v2 独立一致，Loader PID 1892 active。
- **`D04.11` 仍 FAIL**：坏 v3 升级（2.0.0 → 3.0.0，`main.py` 导入即抛 RuntimeError）后 v2 已卸载、无 `agy-test-dummy` 进程、heartbeat 停在 v2、`get_plugins` 仍列 3.0.0，无自动回滚到 v2；Loader 日志中的 “Installed/Loaded v3.0.0” 与 import 失败矛盾，不能当健康证据。**Aurora 新的 `ReloadWrittenHealthUnknown` UI partial 回执本轮未直接验证，不记为 UI-partial PASS**。
- **`D04.12` 复核通过**：`agy-test-crash` 1.0.0 崩溃只影响自身 `_main` 任务；Loader MainPID 1892 active、9 个真实插件进程 PID 集合不变，隔离生效。
- **QA 事件（已解决，非产品缺陷）**：① hot-switch 时 QA `os.replace` 使 `run-aurora.sh` 变为 mode 644 → systemd 203/EXEC；已 `chmod 755` 并仅重启 `agy-qa-aurora.service`，Sway PID 61791 全程未动；② QA WS harness 用低数字 request id 撞上 Decky Loader WSRouter 全局回复缓存，拿到陈旧 `get_plugins` 列表；改用微秒 epoch id + RECEIVED_RESPONSE ack 后正常（11/12 为被取代尝试，有效回执从 21 起）。
- **红线与清理**：DPU/LUT/enc35=0；VDF 704、userdata 4085、remote saves 421、正式包 84、boot 10 均 0 差异；Sway 61791 未变；`agy-test-*` 测试插件/日志/设置数据/进程与 18081 端口清零，恢复 9 个真实插件与 Loader PID 1892。

## Wave 42D 实机回填（DSH QA）

- 范围：qa-dsh5 基于 `aurora.wave42d`（SHA-256 `1b3e7419306d610edd7a3de219fce9aa9467582c78dd1abbbdaad7a795ecdadc`，84,535,248 B，04:09–04:18）只测 `W40B-02`、`N07.08` 两个小单；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh5\`（`00-session-summary.json` + `manifest/W40B-02.json`、`manifest/N07.08.json`）。该制品由成功 CI [51155942968](https://github.com/54pkp/Aurora-ARM64/actions/runs/51155942968) 的代码提交 `60dd01de` 构建；其后 `f419c1b4` 为 docs-only，不是本次代码 SHA。本轮 0 新 PASS，计数不变。
- **`W40B-02` 整体仍 FAIL（Xwayland/CSD 未修，不升 PASS）；仅「可用性提示」子项 PASS**：原生 UI 显示“已保存 · 使用 Xwayland（X11）”“当前会话: 不可用”“本次会话未提供 X11 显示。Aurora 不会请求切换到 Xwayland。”，无“下次生效”承诺。经原生 Compatibility → Game display 切到 Use Xwayland（X11）后持久化 `553420.json`（SHA-256 `3613e149…`），测后已删除并回到基线 ABSENT（app-config 目录 hash `581f33e7…`）；未启动 TUNIC，未改 `DISPLAY`/env，未声称标题栏消失。旧 `app.ron` 的 `odin_display_per_app:{553420:xwayland,658780:xwayland}` 为 qa-dsh3 遗留，baseline 与 final 均在、未改；仅备注，不修。
- **`N07.08` 场景仍 FAIL（手续费仍不可用，parsed fee rules=0，无出售/写账户）；仅「诊断」子项 PASS**：临时脱敏 `RUST_LOG=client::market=debug` 在只读库存出售预览同一笔报价路径 4 次取得相同固定 `reason_code=wallet.assignment_unavailable`（19 个候选之一）；`market full quote authenticated=true` 后即被拒，无 `market parsed fee rules` 行（count 0）。只按「重试」，未上架/未确认/未出售、0 账户写入。不写 N07.08 已修复或 SSoT 通过，场景状态仍失败、计数不变。
- **QA 事件（已解决，非产品失败）**：两次 W40B-02 导航探针 exit 1 为测试脚本焦点断言（焦点在 Play、随后 DOWN 直接到属性行，未写配置），恢复原生路径后成功。
- **红线与末态**：DPU/LUT/enc35 增量 0；VDF 704、正式包 84、remote saves 421、boot 10 均 `rc=0`；Sway PID 61791 全程未变（未重启），仅重启 `agy-qa-aurora.service` 热换；最终进程 215730 运行 `aurora.wave42d`（SHA-256 同上），末态 Home、`running_game=null`、`modal=null`、TUNIC 进程 0；临时 RUST_LOG 已逐字节还原（runner `baf9dc2b…`，mode 755，RUST_LOG 0），`553420.json` 已删回 ABSENT，正式包与默认开机项 0 改动。

## Wave 42E 合入待验（P08 扩围）

- 范围：slot-04 `0445f585` 的 P08 Tech Collections 原生审核与原子成员替换实现已合入（merge `5b22b0c5`）；i18n 集成修正 `ca1fd04f` 为 es/fr/ru/zh-CN 补齐 3 个键（`Create local collection` / `Before` / `After`），共 7 个允许文件 + 4 个 locale 文件。CI [51162892009](https://github.com/54pkp/Aurora-ARM64/actions/runs/51162892009)（head `ca1fd04f`）的 `linux-arm64-tests` 与 `linux-arm64` 双 Job 全绿；`aurora.wave42e`（86,370,256 B，SHA-256 `2fe40c1ebae5d7eea3da3ecda2c02177dabb9d9fff90f330af0f5594861d95be`）已原子热推到 `.aurora-qa-fast/`，保留 `42b/42d/42e` 三版。
- **待实机 QA；不改任何 SSoT 状态与计数**：本轮只记录合入、制品与部署红线，不宣布 `P08` PASS；`P08` 及其子项状态维持原样。部署前后快照一致：DPU/LUT/enc35 计数 0；VDF 704、userdata 4085、正式包 84、boot 10 的摘要不变；Sway PID 61791 未变，活进程 215730 仍为 `aurora.wave42d`，未重启、未动正式包与默认开机项。实机验证后再按 QA 证据回填。

## Wave 42F 合入待验（N07.08 钱包提取诊断 v2）

- 范围：slot-05 `8f5ff910` 的 N07.08 钱包提取诊断 v2 已合入（merge `11c79594`），仅 `crates/client/src/market.rs`（+359/−41）；按同次报价的进程内 ordinal 关联 listing / market_home，只输出脱敏聚合（HTTP/认证/币种匹配、提取阶段、字段类型与既有 validation/result code），不输出原值/URL/账号/Token；解析、请求、手续费与交易行为不变。CI [51166014850](https://github.com/54pkp/Aurora-ARM64/actions/runs/51166014850)（head `11c79594`）的 `linux-arm64-tests` 与 `linux-arm64` 双 Job 全绿；`aurora.wave42f`（86,108,072 B，SHA-256 `1bb4c849e3a335437b910fc0f6cb613e08210b53d88f3b7c66f9f287954c5183`）已原子热推到 `.aurora-qa-fast/`，保留 `42d/42e/42f` 三版。
- **待实机 QA；不改任何 SSoT 状态与计数**：`N07.08` 仍 FAIL（不因诊断 v2 转 PASS），其他状态不动。部署前后快照一致：DPU/LUT/enc35 计数 0；VDF 704、userdata 4085、正式包 84、boot 10 的摘要不变；Sway PID 61791 未变；部署时活进程 228177 仍为 `aurora.wave42e`，未重启、未动正式包与默认开机项。实机验证后再按 QA 证据回填。

## Wave 42E 实机回填（DSH QA）

- 范围：qa-dsh6 基于 `aurora.wave42e`（SHA-256 `2fe40c1ebae5d7eea3da3ecda2c02177dabb9d9fff90f330af0f5594861d95be`，86,370,256 B，04:43–05:02）只测 `P08.04`、`P08.05`、`P08.06`；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh6\`（`00-session-summary.json` + `manifest/P08.04.json`、`P08.05.json`、`P08.06.json`）。commit `ca1fd04f`（P08 merge `5b22b0c5`，特性 `0445f585`）。本轮 0 新 PASS，三项均 BLOCKED。
- **`P08.04` / `P08.05` / `P08.06` 均 BLOCKED（入口输入归属缺陷，另修中）**：临时显露 Tech Collections 并允许本次打开后，UI 确实渲染「审核本地收藏夹」（`p08-open`），但手柄 UP 焦点不动、A 落到旧插件「预览游戏库」（只读预览 12,251 项），指针 hover 高亮（`focused_id 0x680d7446d2b1f405`，`focused_label` 仍为预览游戏库）后单击/连击/双击均无跳转，DOWN/UP 后焦点卡住——原生 review 面板打不开，因此未做任何导入/修改/删除（`P08.04` 混合改、`P08.05` 重复导入幂等、`P08.06` 删除回执均未执行）。收藏 shelf 字节不变（SHA-256 `e16a0927a4bfaf358cf34ef3c5e4a72da5e12b1299980159b704e244d37e5708`，`groups=[]`、`generation=5`），未尝试绕过。
- **红线与清理**：DPU/LUT/enc35 增量 0；VDF 704、正式包 84、remote saves 421、boot 10 均 `rc=0`；`hiddenPlugins` 已还原 `["Tech Collections"]`（loader.json SHA 与基线一致 `5bceaa98…`），runner 还原为 `aurora.wave42d`（`baf9dc2b…`，mode 755，末进程 239044），Sway PID 61791 全程未变、未重启；末态 Home、`modal=null`、`decky_plugin=null`，app-config 553420 ABSENT，旧 `app.ron` 条目未变。
- **QA 事件（已解决，非产品缺陷）**：WS settings 首用 id=1 撞上 Decky WSRouter 全局回复缓存（重跑用微秒 epoch id 成功，loader.json 已还原）；新 uinput 手柄首击被吞（1.5s 预热后 DOWN×2+A 选中 Allow）。

## Wave 42F 实机回填（DSH QA）

- 范围：qa-dsh7 基于 `aurora.wave42f`（SHA-256 `1bb4c849e3a335437b910fc0f6cb613e08210b53d88f3b7c66f9f287954c5183`，86,108,072 B，05:02–05:06）只测 `N07.08` 诊断 v2；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh7\`（`00-session-summary.json` + `manifest/N07.08.json`）。commit `11c79594`（特性 `8f5ff910`，其后 `ff6754a1` 为 docs-only）。本轮 0 新场景 PASS。
- **`N07.08` 场景仍 FAIL（手续费仍不可用，根因未定位）；仅「诊断 v2」子项 PASS**：只读 TF2 库存出售预览（「曼恩公司供应箱钥匙」）点 1 次「重试」，新日志给出同一笔报价固定标签证据：`authenticated=true source="market_home"`，listing 与 market_home 的 requests 均为 `[Some(response { http_status: 200, login_redirect: false }), None]`，两页 `extraction_stage` 均为 `no_candidate`，`reason_code="wallet.assignment_unavailable"`；parsed fee rules=0。未提交出售/上架/确认，0 账户与市场写入；**未放宽或改解析**，`stage=no_candidate` 说明两页均无候选，根因仍未定位。
- **日志与清理**：临时 `RUST_LOG=client::market=debug` 仅在 QA fast runner，已逐字节还原（runner `ec84a024…`，mode 755，536 B，0 RUST_LOG）；新日志 9 行 / 2398 B（`05b-aurora-market.log`），4 次拒绝事件、0 条 parsed fee rules，脱敏检查无 URL/账号/Token/原值；Sway PID 61791 全程未变，仅重启 `agy-qa-aurora.service`，末进程 242069 为 `aurora.wave42f`，末态 Home。
- **备注（非 QA 编辑）**：qa-dsh7 期间运行中的 app 于 05:05:39 自行持久化 `app.ron`（`be1ebdf2…` → `93234751…`，+103 B），legacy `odin_display_per_app:{553420:xwayland,658780:xwayland}` 条目未变；`553420.json` 仍 ABSENT（app-config 目录 hash `581f33e7…`）；DPU/LUT/enc35 0，VDF 704、正式包 84、remote saves 421、boot 10 均 `rc=0`。

## Wave 42G/42H 合入待验（P08 审核入口输入归属 + N07.08 HTML 结构探针）

- 范围：Wave 42G（slot-06 `3ab0a7b0`，merge `44b10e86`，3 文件：`quick_access.rs` / `decky.rs` / `host.rs`）修复 P08 审核入口的原生输入归属：仅已披露、租约活跃且实际渲染可见的入口拥有 A/Enter/Move，Down 不穿透 Web，B 关闭后恢复入口焦点，不改 Shelf/VDF/授权写入路径；Wave 42H（slot-07 `8400f735`，merge `ce5fc77e`，仅 `crates/client/src/market.rs`）为 N07.08 增加有界脱敏 HTML 结构探针（仅 `no_candidate` 分支，正文最多 2 MiB、每页最多 64 次 JSON 观察 / 每次 16 KiB；不记录 HTML、原值、URL、账号或凭据；不改解析/请求/手续费/交易）。
- 两 merge 文件零重叠；CI [51173979897](https://github.com/54pkp/Aurora-ARM64/actions/runs/51173979897)（head `ce5fc77e`）的 `linux-arm64-tests` 与 `linux-arm64` 双 Job 全绿；`aurora.wave42g`（86,501,288 B，SHA-256 `4a606dac8d2ceb8499fc711a786613b21052920cdb8a22a39f92007ab1b9f9a0`）已原子热推，保留 `42e/42f/42g` 三版。
- **待实机 QA；不改 SSoT 状态与计数**：不宣布 `P08`/`N07.08` PASS。部署前后快照一致：DPU/LUT/enc35 计数 0；VDF 704、userdata 4085、正式包 84、boot 10 摘要不变；Sway PID 61791 未变；部署时活进程 242069 仍为 `aurora.wave42f`；未重启、未动正式包与默认开机项。

## Wave 42G 实机回填（DSH QA）

- 范围：qa-dsh8 与 qa-dsh9 基于 `aurora.wave42g`（SHA-256 `4a606dac8d2ceb8499fc711a786613b21052920cdb8a22a39f92007ab1b9f9a0`，86,501,288 B，05:35–05:57）分别只测 `P08.04–.06` 与 `N07.08`；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh8\`、`D:\Aurora-Tools\qa-evidence\qa-dsh9\`（各 `00-session-summary.json` + manifest）。commit `ce5fc77e` / `44b10e86` / `3ab0a7b0`（`a9930150` docs-only）。本轮 0 新场景 PASS，计数不变。
- **P08 入口输入归属修复子项 PASS**：Allow 后 `p08-open`「审核本地收藏夹」成为原生首焦点（`focused_id 0x680d7446d2b1f405`），D-pad A 打开原生 Tech review 面板（`06_review_panel.png`：候选 Deck Playable / Deck Verified、p08-import 等），不是旧 Web「预览游戏库」。原生 import 成功建测试 shelf：Deck Verified → id 69 / 2770 成员 / generation 6；Deck Playable → id 70 / 3900 成员 / generation 7（ids `[69,70]`，shelf SHA `739af6e0…`）。
- **`P08.04` / `P08.05` / `P08.06` 仍 BLOCKED（不因入口子项 PASS 升级）**：receipt editor 的 egui TextEdit 文本输入无正规通路（指针点击后无原生焦点/caret/OSK、state `focused_id` 不变，VKeyboard `Ctrl+A`+键入被全局快捷键消费并切到 Notifications tab，导致 Tech 视图与内存 receipts 丢失，两次）；混合 add/rename/remove 与 Before/After 单次确认未完成，重复导入幂等未确认，删除回执未执行。已按基线逐字节恢复 shelf（`e16a0927…`，groups=[]、generation=5）/loader（`5bceaa98…`）/runner（`ec84a024…` → `aurora.wave42f`，PID 264190）。
- **`N07.08` 场景仍 FAIL；仅「诊断 v3」子项 PASS**：同一次只读重试的同报价日志在 listing 与 market_home 均含 `html_structure`：`scan_complete=true, limit_reached=false, legacy_candidates=0, script_tags=10/9, marker_in_body=false, marker_in_script=false, shape=NoKnownObject, wallet_keys_same_object=false`；HTTP 200 / login_redirect=false、`authenticated=true`、`source=market_home`、`reason_code=wallet.assignment_unavailable`、parsed fee rules 0；未提交出售/上架/确认，0 账户写入。旧 `no_candidate` 现由完整 HTML 扫描佐证，下一步查响应来源/page-shape/account-region gating；根因仍未定，未改解析。
- **备注与红线**：qa-dsh8 期间 app 自写 `app.ron`（`552ab229…` → `e56d7967…`）、qa-dsh9 期间 `7bf0b5e2…` → `778a7249…`，legacy `odin_display_per_app` 条目未变，非 QA 编辑；`553420.json` ABSENT（app-config 目录 hash `581f33e7…`）；DPU/LUT/enc35=0；VDF 704、正式包 84、remote saves 421、boot 10 均 `rc=0`；Sway PID 61791 全程未变；临时 RUST_LOG 已逐字节还原（`a3d4d7a8…`，755，536 B，0 RUST_LOG），末进程 266469 为 `aurora.wave42g`。

## Wave 42J 合入待验（P08 receipt editor 原生文字输入）

- 范围：slot-08 `0cebe792` 的 P08 receipt editor 原生文字输入实现已合入（merge `43ef928b`），4 文件：`quick_access.rs`、`quick_access/decky.rs`、`mod.rs`、`odin.rs`（+590/−11）；名称/可见游戏 App ID 各为原生可聚焦行，D-pad+A、Enter 或指针按下/抬起共用草稿入口；草稿绑定 owner/view token/receipt/字段，Done 仅回填表单、B/Esc 取消，同帧防透传；Shelf/确认/授权路径未改；5 项合成测试仅源码检查（NOT_RUN）。
- CI [51184234764](https://github.com/54pkp/Aurora-ARM64/actions/runs/51184234764)（head `43ef928b`）的 `linux-arm64-tests` 与 `linux-arm64` 双 Job 全绿；`aurora.wave42h`（84,666,280 B，SHA-256 `57fe446305690574202b4172fcafcbb41c065f7cc49100340e6a39e25ef60f3a`）已原子热推，保留 `42f/42g/42h` 三版。
- **待实机 QA；不改 SSoT 状态与计数**：不宣布 `P08` PASS（`P08.04–.06` 仍受阻）。部署前后快照一致：DPU/LUT/enc35 计数 0；VDF 704、userdata 4085、正式包 84、boot 10 摘要不变；Sway PID 61791 未变；部署时活进程 273321 仍为 `aurora.wave42g`；未重启、未动正式包与默认开机项。

## Wave 42G N07.08 外部受阻回填（qa-dsh10）

- 范围：qa-dsh10 基于 `aurora.wave42g`（SHA-256 `4a606dac8d2ceb8499fc711a786613b21052920cdb8a22a39f92007ab1b9f9a0`，06:06–06:11）做只读三路来源对照（Aurora listing / market_home、Aurora 本人库存 HTML、官方 Steam 预览）；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh10\`（`00-session-summary.json` + `manifest/N07.08.json`）。commit `ce5fc77e`（`b815914f` 为 docs-only）。**N07.08 仍 FAIL，整体 EXTERNAL_BLOCKED，无新 PASS，不出售。**
- **Aurora 报价仍无候选**：一次只读「重试」后同报价 listing 与 market_home 均 HTTP 200 / login_redirect=false、`authenticated=true`、`source=market_home`、`reason_code=wallet.assignment_unavailable`、parsed fee rules=0；两页 `extraction_stage=no_candidate`、`shape=NoKnownObject`、`script_tags=10/9`、`scan_complete=true`、`marker_in_body=false`、`marker_in_script=false`、`wallet_keys_same_object=false`、`legacy_candidates=0`、`limit_reached=false`；`currency_match` 未评估，`types`/`validation_code` 不存在。
- **本人库存 HTML 只有 1 条 wallet shape（已知钱包对象，非同源）**：`wallet_currency=number`、`wallet_fee_minimum/base/percent=string`（仅 4 类型；完整规则/币种/校验/发行商默认费率未知）。它来自 `inventory_apps_with_wallet` 的独立库存 HTML 读取，与 listing/market_home 不是同一 HTML 来源；服务器身份未记录、币种不可比，不能证明同账号/同币种/完整费率/上限语义。
- **官方 Steam 预览 BLOCKED**：`steam`/`steamwebhelper`/`gamescope` 进程均 0，live 仅 QA Sway（61791）/Aurora；未启动/安装/替换/重启 Sway。同会话同商品；官方预览需另行授权只读时段。
- **Wave 42L #2 双路结论：EXTERNAL_BLOCKED、N07.08 FAIL、无编码 allowlist**：不得用旧全局规则或库存候选静默回退；官方预览可达且获授权、同账号/币种/商品对照前不再开费率 coding。无出售、无账户/市场写入；`app.ron` 由运行中 app 自写（`499445a4…` → `987191e9…`，legacy 条目不变，非 QA 编辑）；`553420.json` ABSENT；Sway 61791 未变；DPU/LUT/enc35=0，VDF 704、正式包 84、remote saves 421、boot 10 均 `rc=0`；临时 RUST_LOG 已逐字节还原（`a3d4d7a8…`，755，536 B，0 RUST_LOG），末进程 273321 为 `aurora.wave42g`。

## Wave 42H 实机 QA 回填

- 范围：qa-dsh11 基于 `aurora.wave42h`（SHA-256 `57fe446305690574202b4172fcafcbb41c065f7cc49100340e6a39e25ef60f3a`，84,666,280 B，06:27–06:40；commit `43ef928b`，源 `0cebe792`，CI [51184234764](https://github.com/54pkp/Aurora-ARM64/actions/runs/51184234764)）只测 `P08.04`、`P08.05`、`P08.06`；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh11\`（`00-session-summary.json` + `manifest/P08.04.json`、`P08.05.json`、`P08.06.json`）。**3 项新 PASS（受阻→通过，700→703），4 fail / 125 blocked / 13 untested 不变；场景 79/118 不变。**
- **`P08.04` PASS（原生 OSK 文本输入 + 混合改）**：`收藏夹名称` / `可见游戏 App ID` 两个原生字段经 A 打开本地 OSK，VKeyboard 文字只入草稿（未漏 QAM tab，视图/receipts 保持）。中文名称为拼音 preedit，物理 Enter 只提交原文不提交表单；Backspace 清残余 preedit，摇杆导航到「完成」+A 后显式 `p08-rename` 才落盘。草稿期 shelf 不变：gen6 `Deck Verified` 2770 → gen7 rename `qa-dsh11-shelf` → gen8 +41900（2771）→ gen9 −70（2770）= 原集 −70 +41900；重载后 sha `07642c529fcfec870e292df4a328dfa6cb28b0e0439fc948e0f1fcc4c5bc1758` gen9 ids[69]、名字/成员/计数一致，70 未复活、41900 在、无部分写。
- **`P08.05` PASS（重复导入幂等）**：`p08-refresh` 后同一候选（Deck Verified，同 2770 appids）连续两次 `p08-import`，sha `1ba021e0…` / gen11 / ids[69,73] / mtime 均不变（无新 shelf、无重复成员、无 revision、无写）；重载仍一致；非成员 remove no-op 亦 sha `133110af…` gen7 不变。
- **`P08.06` PASS（删除测试收藏）**：当前视图 receipt id73 经一次确认删除（`p08-delete`→确认 A）：gen11 [69,73] → gen12 [69]，group 69 JSON 逐字节不变；重载后消失且无 receipt 行。**子项「未签发/跨视图删除」未构造、BLOCKED（不算新场景、不增 PASS）**；按 QA 判定主场景 PASS。
- **清理与红线**：shelf 回基线 `e16a0927…` gen5；`hiddenPlugins` 回 `["Tech Collections"]`（`5bceaa98…`）；runner 回 `aurora.wave42g`（`a3d4d7a8…`，末 PID 287820）；Sway PID 61791 未变（未重启）；DPU 0、VDF 704、正式包 84、remote saves 421、boot 10 均 `rc=0`；`553420.json` ABSENT；`app.ron` 由运行中 app 自写（`f41767ee…`→`3cb6ba9d…`，legacy 条目未变，非 QA 编辑）；保留 `42f/42g/42h` 三版。
- **QA 事件**：两次重复导入导航探针 rc=3 为设计性自检（旧候选未刷新不可选，0 变更）；首次 App ID 加改误落 `p08-remove` 对非成员 41900 为 no-op；指针点 OSK EN 未切拼音布局，未依赖。

## Wave 42H qa-dsh12 回填

- 范围：qa-dsh12 基于 `aurora.wave42h`（SHA-256 `57fe446305690574202b4172fcafcbb41c065f7cc49100340e6a39e25ef60f3a`，84,666,280 B，07:03–07:11；commit `43ef928b` / `0cebe792`，CI 51184234764）只测 `P08.02`、`P08.03`；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh12\`（`00-session-summary.json` + `manifest/P08.02.json`、`P08.03.json`）。**`P08.03` 新 PASS（受阻→通过，703→704），`P08.02` 仍受阻/PARTIAL；4 fail / 124 blocked / 13 untested；场景 79/118 不变。**
- **`P08.03` PASS（候选分组级手选）**：原生审核候选只有分组级按钮、无逐游戏 toggle；手选 Deck Playable（3900）+ Deck Verified（2770）两组，UI selected candidates=2 / unique=6670（视觉复核确认）；清选回 0 且 shelf 不写（`e16a0927…` gen5 不变）；再选后 `p08-import` 写入本地 shelf `dfafdacafd7214c1c4daabc50fed4973a37f16b6f7985e178cc6967e3335316a` gen7 ids[69,70]，union 6670、overlap 0；refresh 与关闭/重开读回同 sha/gen/计数；测后恢复基线。
- **`P08.02` 仍受阻 / PARTIAL（数据覆盖限制）**：`p08-next-category` / `p08-next-min` / `p08-hide` 三个原生筛选控件均操作生效、基线扫描全程不写 shelf（结束 All/min0/hide off，`e16a0927…` gen5 字节一致）；post-import `p08-hide` 有证 2/2→0/2→2/2（existing=2，shelf sha/gen 不变）。但现场仅 Deck Playable / Deck Verified 两个同类别（Steam Deck）候选，next-min 上限 50，category/min 无法让 visible 计数下降，不能判 PASS；未注入测试数据、未用 TextEdit 路径。
- **清理与红线**：shelf 回 `e16a0927…` gen5；`hiddenPlugins` 回 `["Tech Collections"]`（`5bceaa98…`）；runner 回 `aurora.wave42g`（`a3d4d7a8…`，末 PID 296567）；Sway 61791 未变；DPU 0；VDF 704、正式包 84、remote saves 421、boot 10 均 `rc=0`；`553420.json` ABSENT；`app.ron` 由运行中 app 自写（`8d5e317f…`→`c34659bd…`，legacy 条目未变，非 QA 编辑）。

## Wave 42H qa-dsh13 回填

- 范围：qa-dsh13 基于 `aurora.wave42h`（SHA-256 `57fe446305690574202b4172fcafcbb41c065f7cc49100340e6a39e25ef60f3a`，84,666,280 B，07:13–07:29；commit `43ef928b` / `0cebe792`，CI 51184234764）只测 `W21.04`、`P06d.04`；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh13\`（`00-session-summary.json` + `manifest/W21.04.json`、`P06d.04.json`）。**`W21.04` 未测→通过（704→705），`P06d.04` 仍受阻；4 fail / 124 blocked / 12 untested；场景 79/118 不变。**
- **`W21.04` PASS（限定：global 2×，非逐游戏 override）**：TUNIC（pid 299335）运行中 LSFG `fg_active=true, fg_backend=lsfg, multiplier=2`，native≈60.03–60.04 / output≈120.07–120.09，actual_gen_frames 34→94→124→184→245→607→969 递增；同窗 odin3-planes 30/30 采样单一主 plane47 / CRTC257 `stable=true`（FB 267↔264 flip、XR24、qcom_compressed），无其他 plane、DPU/LUT/enc35=0、无 blank-frame。SGSR 未激活（native 1080p，skip_reason native_res）；直出判定为只读 DRM 采样，未跑 odin3-scanout-test.py 物理试。
- **`P06d.04` 仍受阻**：游戏内 QAM→Decky→LSFG-VK+SGSR→`get_panel_state[553420]` 仅「拒绝 / 仅允许这一次」权限提示，无持久授权；允许一次后页面仍「正在连接实时状态服务…」，<1s 又弹同提示（1s poll）。逐游戏 override 入口不可达，未创建/未读回，`profiles/553420.json` ABSENT；`global.json` 未被改写。
- **清理与红线**：LSFG 配置 35 profiles sha 全回基线（`global.json` `007bfbf1…`）、两个 live mirror 回 `f10e43e4…`（测试时只从持久化 global 同步派生镜像以触发热重载，测后逐字节还原）；runner 回 `aurora.wave42g`（`a3d4d7a8…`，末 PID 304804），state Home；DPU 0、VDF 704、正式包 84、remote saves 421、boot 10 均 `rc=0`；`553420.json` ABSENT；Sway 61791 未变；`app.ron` 由运行中 app 自写（`e24a505d…`→`abfa266c…`，legacy 条目未变，非 QA 编辑）。

- **Wave 42L/42M 两路只读复核注记（P06d.04）**：`get_panel_state[553420]` 只有「拒绝 / 仅允许这一次」是当前 non-readonly getter 策略下的 **EXPECTED**（allow once 只授权单个 pending 一次；LSFG 插件 1s 轮询每次新 id，所以会再弹），不是 allow-once 失效 bug。未证明 session trust 能解；**本轮不开 session-trust 编码 lane**（LSFG 插件 root，`get_panel_state` 会 `_ensure_vela` / 可能写盘，响应未 redaction）。P06d.04 仍 BLOCKED；下一步若要开 lane，先补脱敏证据：请求 id 结果 Ok/Err、<1s 下一弹窗 id 是否不同、view_gen 是否同代。P02b.05 不同根因（Armada `get_initial_config` 已有 session 例外），LSFG allowlist 不能解。

## qa-dsh14（网络受阻，S08.08/G01c.05 仍受阻）

- 范围：qa-dsh14 基于 `aurora.wave42h`（SHA-256 `57fe4463…`，84,666,280 B，07:50–08:08；commit `43ef928b` / `0cebe792`，CI 51184234764）只测 `S08.08`、`G01c.05`；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh14\`（`00-session-summary.json` + `manifest/S08.08.json`、`G01c.05.json`）。**两场景均 BLOCKED，无新 PASS，计数不变。**
- **设备端外部网络同样 TLS 失败**：`curl` exit 35（`SSL routines::unexpected eof while reading`）对 `api.steampowered.com` / `steamcdn-a.akamaihd.net` / `store.steampowered.com`；`ss` 查 aurora tcp = 0；无法建立下载，`appmanifest_1281930.acf` 始终 ABSENT，无下载行/字节。
- **S08.08 仍受阻**：安全构造旧确认（Steam 左菜单→电源→切换账号→ConfirmSignOut，默认焦点「取消」，DPAD_DOWN 到「退出登录」后仅按 B 取消；未按 A、未确认任何退出/电源操作）；经 links socket 进入 tModLoader 1281930 安装页（`focused_label=安装`），ENTER + pad A×4 后 screen 仍为 Install；100s + 80s 轮询无 invalidation（`INVALIDATION_EVENT NONE`），未启动下载，故无「下载开始后旧确认失效」可验。
- **G01c.05 仍受阻**：无下载中窗口（manifest None、无下载行/字节、aurora tcp 0），无法验证下载中在线/响应；按要求停止，未强制重试。`appmanifest_1281930.acf`、`steamapps/common/tModLoader`、`steamapps/downloading/1281930` 均 ABSENT。
- **清理与红线**：runner 回 `aurora.wave42g`（`a3d4d7a8…`，末 PID 315876）；state Home（`focused_id 0x1da68acaae1fd8bf`、`modal=null`）；Sway 61791 未变；DPU 0；VDF 704、正式包 84、remote saves 421、boot 10 均 `rc=0`；`553420.json` ABSENT；`app.ron` 由运行中 app 自写（`e5e59650…`→`f7b93364…`，legacy 条目未变，非 QA 编辑）；loader/LSFG 配置摘要不变。

## Wave 42H qa-dsh15 回填

- 范围：qa-dsh15 基于 `aurora.wave42h`（SHA-256 `57fe4463…`，84,666,280 B，08:08–08:23；commit `43ef928b` / `0cebe792`，CI 51184234764）只测 `G11.01`、`G11.02`；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh15\`（`00-session-summary.json` + `manifest/G11.01.json`、`G11.02.json`）。**两项仍受阻，无新 PASS，计数不变。**
- **未找到真实文本输入字段**：133 个已装 appmanifest（22 internal + 111 SD）中探测两款已知有角色命名流程的游戏——Monster Hunter: World 582010 / Mewgenics 686060 的 `rungameid` 启动均先弹 `launch_dialog`「要打开官方 STEAM 客户端吗？…需要 Steam DRM…」；均只用 B 取消，未确认。MHW 未运行。
- **真启动 Mewgenics 但未到文本字段**：Mewgenics（686060）仍经 Proton 真启动（Sway `app_id steam_app_686060`，PID 319548，1920×1080 focused）：Unity 启动→中文主菜单（开始游戏等）→ uinput 虚拟鼠标点击「开始游戏」→ 三槽存档界面（小路 完成0% / 没有数据 ×2 / 终结）；全程无命名/聊天文本字段、无 OSK，未开存档、未输入任何消息。约 100 步到限后停止。
- **`G11.01` / `G11.02` 保持受阻**（注：编号是 `G11`，不是 `GH11`）：`G11.01` 缺真实命名框样本、OSK 未触发；`G11.02` 无安全离线聊天框可达（外网 TLS 不通，未尝试 multiplayer/online chat）。
- **清理与红线**：游戏已退出（Alt+F4），686060 compatdata/userdata 回基线，runner 回 `aurora.wave42g`（`a3d4d7a8…`，末 PID 322155），state Home；Sway 61791 未变；DPU 0；VDF 704、正式包 84、remote saves 421、boot 10 均 `rc=0`；`553420.json` ABSENT；`app.ron` 由运行中 app 自写（`31ad8fb3…`→`a61e39e1…`，legacy 条目未变，非 QA 编辑）。

## Wave 42H qa-dsh16 回填

- 范围：qa-dsh16 基于 `aurora.wave42h`（SHA-256 `57fe4463…`，84,666,280 B，08:33–08:44；commit `43ef928b` / `0cebe792`，CI 51184234764）只测 `G11.01`；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh16\`（`00-session-summary.json` + `manifest/G11.01.json`）。**仍受阻，无新 PASS，计数不变；`G11.02` 未测、不得加测。**
- **Toukiden 2（551730）未启动**：`rungameid` ack ok 后弹 Steam DRM `launch_dialog`「Toukiden 2 需要 Steam DRM…」；仅按 B 取消（默认焦点取消），未确认「仅本次打开 Steam」，90s 轮询 `running_game=null`、无游戏进程。
- **The Bard's Tale（41900）真启动但无文本字段**：经 Proton 真启动（PID 326552，Sway `app_id steam_app_41900`，1920×1080 focused）；uinput 键盘 ENTER 进 `Generate Your Character` → `Choose a Talent` → 过场（storybook），各屏均无文本输入框/命名栏/OSK；uinput ENTER/DOWN 有效。未输入任何文本、未 mock/loopback；到限后退出（uinput LALT+F4）。
- **清理与红线**：41900 compatdata 快照还原（596 文件 / sha 全匹配），551730 compatdata/userdata 字节不变；runner 回 `aurora.wave42g`（`a3d4d7a8…`，末 PID 329250），state Home；Sway 61791 未变；DPU 0；VDF 704、正式包 84、remote saves 421、boot 10 均 `rc=0`；`553420.json` ABSENT；`app.ron` 由运行中 app 自写（`39f9eb8b…`→`12e84a8b…`，legacy 条目未变，非 QA 编辑）。

## Wave 42H qa-dsh17 回填

- 范围：qa-dsh17 基于 `aurora.wave42h`（SHA-256 `57fe446305690574202b4172fcafcbb41c065f7cc49100340e6a39e25ef60f3a`，84,666,280 B，08:54–09:10；commit `43ef928b` / `0cebe792`，CI 51184234764）只测 `S08.08`、`G01c.05`；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh17\`（`00-session-summary.json` + `manifest/S08.08.json`、`G01c.05.json`）。**两项均 PASS：`S08.08` 受阻→通过、`G01c.05` 受阻→通过（705→707）；4 fail / 122 blocked / 12 untested；场景 79/118 不变。** 场景级按规则不随细项自动变更：`S08` 原已实机已验证；`G01c` 仍开发中（`G01c.06` 仍受阻，未全部通过前保留未完成状态）。
- **`S08.08` PASS（旧确认自动失效，焦点自动移到取消且同一对话框仍开）**：初始 08:54:40 curl 仍失败（rc 35/28），08:54:59–08:56:07 只读重试恢复（steamcdn TLS OK、api/store 200）后继续。先在库行选中 `home`（主游戏库·home，41.0 GB）；未选时 `安装` 按钮为 Muted 禁用，是 qa-dsh14 无反应的第二个原因。pad A 在已启用的 `安装` 上（09:03:46.4）启动真实 tModLoader 1281930 下载请求：页面回到 Tab/Home、`downloads.json` sha `c62b0f6c…`→`e68e01021031`（1281930 条目居首）、toast 已请求下载。1.087s 后出现旧 ConfirmSignOut（退出当前账号，body 下载: 1，warning 有下载正在进行，可能会中断。），焦点 `退出登录`。轮询 +5.26s（09:03:52.9）焦点自动 `退出登录`→`取消`（`focused_id 0xfe00bde89b760d9e`→`0x16d4ffcd04073895`），`modal` 仍 `left_menu`、同一对话框仍开；同秒 depot::cdn 活动、`stage.json` mtime 09:03:52.205、ss aurora ESTAB 4→18→21。前后截图经 vis-b 确认（退出登录 focused → 取消 focused）。失效后只按 B×3（取消→睡眠→主页→modal null）；全程从未对 退出登录 或任何电源项按 A/Enter，不推及真实退出/电源操作。
- **`G01c.05` PASS（独立会话下载中保持在线）**：独立 Aurora 会话真实 tModLoader 1281930 下载 29%→42%（23.9 MB / 82.1 MB，Downloads 行显示 网络 66.7 KB/s · 磁盘 488.9 KB/s · 剩余 15 分钟，vis-a 复核）。下载中：CM ESTAB `103.10.124.5:27018`，18–21 条 ESTAB Steam content-server :80 连接；curl api.steampowered.com 200（0.725s）/ store.steampowered.com 200（1.145s，09:07:20）；90s 内 73 个 staging 文件写入。下载中手柄仍响应：DPAD_DOWN 0.050s、HOME 0.070s、DPAD_RIGHT 0.050s，state 文件持续更新。`appmanifest_1281930.acf` 全程 ABSENT（完成时才写）；未等下载完成，仅签下载中在线/响应范围。
- **清理与红线**：经 Downloads 行 取消 → CancelDownload 确认页 → DPAD_DOWN → A 取消下载（ss aurora 21→1）；app 留下 389 空目录（0 文件）与 19 B `.aurora-install-1281930`，已删除；`downloads.json` 从基线还原为 `c62b0f6c5d9e5df338a84db7b4fb9290f193b9a7d4b440f0c7eb77627506e6a9`；`appmanifest_1281930.acf`、`common/tModLoader`、`downloading/1281930`、`.aurora-install-1281930` 均 ABSENT；appmanifests 22+111=133 `rc=0`。runner 回 `aurora.wave42g`（runner `a3d4d7a8…`，exe `4a606dac…`，末 PID 340322），Sway 61791 未重启；DPU 0；VDF 704 rc0、prod 84 rc0、remote saves 421 rc0、boot 10 rc0；`553420.json` ABSENT；app-config 目录 sha `581f33e716568c117e26ea756add985aee8b2c9a915e98ab34cb67ff80b5ffee`、loader.json `5bceaa98553f5b1676c1b486a7d67de3ed03effe9ed2219a1f61225186e2925d`、LSFG config tar `ee546e5812e4fa51ead4bfeb1926b85b63a062eefca9f7798e7e3936d7da6f5a` 均未变；`app.ron` 由运行中 app 自写（`4b0e4d8b…`→`520fc05c…`→`75dff194…`，legacy `odin_display_per_app` 未变，非 QA 编辑）。

## Wave 43-A 合入待验（P08 最低数量过滤手柄断点）

- 范围：slot-09 `fc6246d7` 的 P08 最低数量过滤手柄断点修复已合入（merge `81f1b04b`），1 文件：`apps/desktop/src/bigpicture/quick_access/decky.rs`（+68/−2）。`next_p08_min_games` 在固定档位外追加候选数 +1 断点（限制 1..4096），同文件 3 条测试覆盖固定/候选断点、手填值与范围边界、preview 过滤且不选择/导入；权限、选择、导入、shelf、VDF 路径未改。P08.02 仅最低数量子项可交 QA 复验，类别仍缺异类样本，整项仍 BLOCKED。
- CI [51219074466](https://github.com/54pkp/Aurora-ARM64/actions/runs/51219074466)（head `81f1b04b`）的 `linux-arm64-tests` 与 `linux-arm64` 双 Job 全绿（3 条 `p08_min_games_*` 测试均 ok）；`aurora.wave43`（84,862,888 B，SHA-256 `46714403c290e4f9cc0415a04125bdfc0f5da83a874c865ee92f719f3e424aa7`）已原子热推，保留 `42f/42g/42h`（现 4 版）。本地 w194/prepush/progress/scanout/qa-suite gates exit 0。
- **实机 QA 子项结果（qa-dsh18，见下节回填）**：最低游戏数手柄断点子项 PASS；整项 `P08.02` 仍 BLOCKED（类别缺异类样本），不改 SSoT 状态与计数，不宣布整项 PASS。合入时部署快照：DPU/LUT/enc35 计数 0；VDF 704、userdata 4085、正式包 84、boot 10 摘要不变；Sway PID 61791 未变；部署时活进程 340322 仍为 `aurora.wave42g`；未重启、未动正式包与默认开机项。README 重算：小功能 707/845（83.7%），4 fail / 122 blocked / 12 untested；场景 79/118 不变。

## Wave 43-A qa-dsh18 回填

- 范围：qa-dsh18 基于 `aurora.wave43`（SHA-256 `46714403c290e4f9cc0415a04125bdfc0f5da83a874c865ee92f719f3e424aa7`，84,862,888 B，2026-12-23 09:43–09:51；特性 commit `fc6246d7` / merge `81f1b04b`，CI 51219074466）只测 `P08.02` 最低游戏数手柄断点子项与同屏回归；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh18\`（`00-session-summary.json` + `manifest/P08.02.json`；关键 raw `07-p0802-min-breakpoints.txt`、`ocr-p08-states.txt`）。**仅「最低游戏数手柄断点子项」PASS；整项 `P08.02` 仍 BLOCKED（类别筛选缺异类样本，不预记整项 PASS）；无新场景 PASS，README 重算计数不变：小功能 707/845（83.7%，4 fail / 122 blocked / 12 untested），场景 79/118。**
- **`p08-next-min` 最低游戏数手柄断点子项 PASS**：uinput 虚拟手柄实测 0→1→2→5→10→25→50→2771→3901→0。可见候选 0–50 均 2/2；2771 → 1/2（仅 Deck Playable），3901 → 0/2，回 0 → 2/2（Deck Playable + Deck Verified）。全程 All / 无搜索词 / hide off / 未选组 / 未按导入。**限制**：底栏「符合条件 2 个」在 2771/3901 仍显示 2，本批按屏幕「显示 x/2」的可见行与 focus path 判定，不把底栏数字当可见行计数。
- **同屏回归 PASS（仅响应）**：category All→Steam Deck→All、hide 关闭→开→关闭均响应（`focused_label` 关闭→开→关闭；空 shelf 基线无已存在组可隐藏，可见仍 2 行）；最终 All / min 0 / hide off / 未选组，2 行。两候选组均为 Steam Deck，类别切换可见行不变；不构成 `P08.02` 全量验收。
- **shelf / runner / 红线**：shelf 全程 `e16a0927a4bfaf358cf34ef3c5e4a72da5e12b1299980159b704e244d37e5708`、generation 5→5，未选组、未导入。runner wave42g→wave43（PID 355554）→wave42g（PID 358189，runner sha `a3d4d7a8…`）；Sway PID 61791 全程未变、未重启，最终 Home；loader 回 `5bceaa98…`、`hiddenPlugins=["Tech Collections"]`。DPU/LUT/enc35 0→0；VDF 704 rc0、正式包 84、remote saves 421、boot 10、userdata 4085、appmanifest 22 / downloads 1 与基线一致；`553420.json` ABSENT；inhibit active；QA 残留 0，远端临时目录已清。`app.ron` 由运行中 app 自写（`83e459…`→`3d71e0…`，legacy `odin_display_per_app` 未变，app-config 目录 `581f33e7…` 与 210970 sha 未变，非 QA 编辑）；`01-baseline` rc=2 仅末尾可选 helper 探测 `ls /tmp/qa_nav.py` 不存在，其余基线/红线/操作脚本 rc=0；appmanifest/downloads 额外基线在 wave43 热切后、面板操作前采集，最终与其逐字节一致。
- **限制**：整项 `P08.02` 仍 BLOCKED——live library 只有同类别 `Steam Deck` 的两个候选，类别筛选仍缺异类样本；同屏 category/hide 仅确认手柄响应，不预记整项 PASS、不虚增通过。计数以 `python -B tools/odin3-progress.py` 重算为准：小功能 707/845（83.7%），4 fail / 122 blocked / 12 untested；场景 79/118 不变。

## Wave 43-A qa-dsh19 回填

- 范围：qa-dsh19 基于 `aurora.wave43`（SHA-256 `46714403c290e4f9cc0415a04125bdfc0f5da83a874c865ee92f719f3e424aa7`，84,862,888 B，2026-12-23 09:56–10:09；merge `81f1b04b`，CI 51219074466）只测 `S07.11` 下载中休眠/唤醒恢复；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh19\`（`00-session-summary.json` + `manifest/S07.11.json`；关键 raw `31-sleep-press2-reconnect.txt`、`87-precise-suspend-timestamps.txt`、`41-rearm-inhibit-and-sample.txt`、`85-final-audit-after-online-restore.txt`）。**`S07.11` 受阻→通过（707→708）；4 fail / 121 blocked / 12 untested；场景 79/118 不变。S07 场景保持开发中（S07.09 扬声器听感、S07.12 存档完整性仍受阻），不误改场景级。**
- **`S07.11` PASS（真下载中 s2idle 睡眠/自动唤醒，同一任务继续）**：选中库行后启用「安装」启动真 tModLoader 1281930 下载（downloads.json c62b0f6c…→e68e0102…，stage `.aurora-stage-1281930-d07968e9d39fbeb7.sirpart`，appmanifest 始终 ABSENT）。睡前 UI 4%（3.2/82.1 MB，10:02:08）→17%（14.1 MB，10:03:13）；10:04:22.529 在已核对的确认框「让此设备进入睡眠？」（含「有下载正在进行，可能会中断。」，焦点橙色 睡眠）按 A，按前已分配块（不含 stage.json）121,962,496 B。内核 10:04:23.202779 `PM: suspend entry (s2idle)`→10:05:00.277562 `PM: suspend exit`，37.074783 s；suspend_stats success 0→1、fail 0（failed_* 全 0），wakeup_count 97→99。WakeSystem 用户计时器 10:04:57（wake3.service 10:05:00.319668 启动；wake4 10:05:37 兜底已醒）唤醒，10:05:14 SSH 回连。
- **醒后同任务继续（非从零重下）**：10:05:25 恢复 SSH 后 state 仍 Tab/Downloads、focus 暂停、modal null，Aurora PID 363750（wave43）未重启；downloads.json sha 仍 e68e0102…、同一 stage 目录（stage.json mtime 未变，10:05:25 age 203 s）。已分配块（不含 stage.json）121,962,496→133,308,416→139,599,872→142,745,600 B；UI 10:06:00 81%（66.5/82.1 MB），持续增长。
- **取消、清理与 runner 恢复**：10:06:00 后经 Downloads UI 取消（醒后新 VirtualPad：DPAD_RIGHT→取消、A→CancelDownload、DPAD_DOWN→A）；81% 主动取消，未等下载完成，appmanifest 1281930 始终 ABSENT。清理 389 个空目录/0 文件与 `.aurora-install-1281930`，staging 消失，downloads.json 还原 c62b0f6c…，appmanifests 22+111 rc0；1281930 的 appmanifest、common/tModLoader、downloading、staging 与 marker 均 ABSENT（既有 `.aurora-retained-1281930-…` 未动）。runner wave42g→wave43（PID 363750）→wave42g；回退首启遇 4× CM TlsWebSocket TlsFailure 离线（Wi-Fi/curl 已通），一次 agy-qa-aurora.service-only 重启（10:08:30）→PID 368922、10:08:33 TlsWebSocket Complete 在线；Sway 61791 全程未重启，最终 Tab/Home。
- **shelf / 红线**：shelf `e16a0927…` gen5 不变；loader `5bceaa98…`、LSFG config tar `ee546e58…` 不变；DPU 0（含睡眠窗 dpu-in-sleep-window=0）；VDF 704 rc0、正式包 84 rc0、remote saves 421 rc0、boot 10 rc0；`553420.json` ABSENT；为进入睡眠临时停止会阻止睡眠的 QA inhibitor agy-qa-inhibit-full，醒后按原描述重建 active（PID 367327；agy-qa-kde-inhibit 全程保持）；无 wake timers 残留；app.ron 由运行中 app 自写（`d4f3d3…`→`9dab33…`→`9c251e…`，legacy odin_display_per_app 未变、app-config 目录 `581f33e7…` 未变，非 QA 编辑）。
- **限制与事件**：同一虚拟手柄跨睡连续性未证——按键脚本退出时 pad 被销毁（10:05:00.627 disconnected；10:05:08.668 rebind budget exhausted pads=0），醒后 10:06:21.664 新 VirtualPad 输入有效；未测实体手柄。首次 10:03:40.777 的睡眠确认 A 失效（新 pad 30 ms 后才被检测，状态未变、suspend_stats 0、wakeup_count 97→98）；第二轮在 pad 稳定 1.6 s 后于 10:04:22.529 按同一已核对确认框 A 成功。UI 进度只在截图时刻（4/17/81%）可得，按前瞬间仅采样后端已分配块；下载在 81% 取消，未完成。20-goto-sleep-confirm rc=1 仅焦点未到睡眠（21 续走成功），睡眠中 SSH rc=255 为预期断连，其余脚本 rc=0；wave43 aurora.log 被后续 wave42g 重启轮转，保留 `raw-aurora.wave43-postwake-excerpts.txt`，内核日志/state/截图/后端样本完整。

## Wave 44-D 合入待验（下载重连票据绑定原 Held 任务）

- 范围：slot-10 `7b667c4d9d90a6baa1e32688441c02ad4972307c` 修复下载重连票据（merge `e75c30eab5c40191d1cce15918cd893d53d98a7a`），仅 3 文件：`apps/desktop/src/builtin/downloads.rs`、`crates/client/src/download/held.rs`、`crates/client/src/session.rs`（+466/−86，无 app.rs）。重连重试绑定原 worker job 与断开代际；手动 GoOffline 清除批次；全屏不 tick 时由状态广播/有界状态唤醒驱动；保留人工确认、账号、visit、目录、版本、存储、策略与持久化回滚门禁。新增 6 个 aarch64-only 真实 `HeldDownload` handler 入口测试 + 2 个 `ReconnectSweep`/UI 边界测试（1 新 + 1 扩展）。**本修复尚无真机验证：L08.11 仍受阻，不记 PASS；SSoT 仍 708/845（4 fail / 121 blocked / 12 untested），场景 79/118。**
- CI 过滤补丁：`f299ec21557cbb22bc068f57e7c347a6dc40da6b` 仅改 `.github/workflows/linux-arm64.yml`（+1/−1），把 `session::w44_held_entry_tests::` 加入 ARM64 `core_filters`；初始 run 51231233260 虽绿但 6 条 handler 测试被白名单过滤未执行。最终 [51233059833](https://github.com/54pkp/Aurora-ARM64/actions/runs/51233059833)（head `f299ec21`）的 `linux-arm64-tests` 与 `linux-arm64` 双 Job 全绿；日志确认 6/6 `session::w44_held_entry_tests::*` ok（client 551 passed / 0 failed），2/2 个 ReconnectSweep/UI 边界测试 ok。
- 本地 6 gates 全 exit 0：w194 shared-target check（`check exit=0`，91.1s）；HOST_CHECK_ROOT/LAUNCHER/BRIDGE/JS 路径均存在；`odin3-prepush-check.ps1`（static/i18n/Decky host/4a resume compile/cross workspace/Python 全 PASS；4b Linux loopback DEFERRED）；progress 15 tests OK；scanout 66 tests OK（skipped=1）；qa-suite 28 tests OK。
- 部署：`odin-scp.ps1` 上传 `.tmp` → 远端 sha256/size 校验 → chmod 755 → `os.replace` 原子落到 `/var/home/armada/Applications/.aurora-qa-fast/Aurora-Linux-aarch64/aurora.wave44`（84,731,816 B，SHA-256 `e71dfd8e94b497dd45c5dd2465c452ad7226de33e26c47509bfa8e6ba5103c7c`；tar.gz SHA-256 `c3d046e59a8e556ca8d112066756e02e4789214ea6fe8ae4c592414a0367f791`）。未切 runner：PID 368922 `aurora.wave42g`、Sway 61791（starttime 668271）、fast aurora symlink `aurora.wave36b` 均未变。清理仅 unlink 无进程引用的 `aurora.wave42f`/`aurora.wave42h`，保留 `aurora.wave42g`/`aurora.wave43`/`aurora.wave44` 三版。前后快照：DPU/LUT/enc35 0→0；VDF 704、userdata 4085、正式包 84、boot 10 摘要一致；未重启设备、未动正式包与默认开机项。README 由 `python -B tools/odin3-progress.py` 重算，无计数改动。

## Wave 44 qa-dsh20 回归回填

- 范围：qa-dsh20 于 2026-12-23 11:12:03–11:23:55 基于 `aurora.wave44`（SHA-256 `e71dfd8e94b497dd45c5dd2465c452ad7226de33e26c47509bfa8e6ba5103c7c`，84,731,816 B；merge `e75c30ea`，CI 51233059833）只做 A 下载控制 / B S07.11 睡眠恢复回归；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh20\`（`00-session-summary.json` + `manifest/wave44-regression.json`）。**A PASS / B PASS；这是 wave44 对已通过的 S07.11 与下载控制的回归验证，不新增 SSoT 计数（仍 708/845；场景 79/118），不把 L08.11 记为通过，features 状态行不变。**
- **A PASS（真 tModLoader 1281930 下载/手动暂停/继续）**：安装后进入下载，`downloads.json` `c62b0f6c…`→`e68e0102…`，stage `.aurora-stage-1281930-d07968e9d39fbeb7.sirpart` inode `31745316`、942 files，manifest absent。11:14:34.106803 pad A 点「暂停」，`focused_label` 暂停→继续 0.020269 s；在途 flush 4,136,960 B 后 alloc（不含 stage.json）稳定在 **44,404,736 B**，+2.7s/+4.2s/恢复前均不变，UI 网络/磁盘均 0 B/s（暂停态 dlsha `ed6057cb…`）。11:14:38.426362 pad A「继续」，0.201321 s 后 继续→暂停，dlsha 回 `e68e0102…`；同一 stage/inode，alloc 44,556,288→49,524,736 B（44.5→49.5 MB，+4,968,448 B），不重下。
- **B PASS（真 s2idle 睡眠/唤醒恢复）**：kernel 11:18:18.548279→11:18:58.103782 = **39.555503 s**；suspend_stats success 1→2、fail 0（failed_* 0），wakeup_count 105→107；`agy-qa-dsh20-wake1` WakeSystem timer 11:18:58.117474 唤醒（exit 后 13.692 ms），wake2 醒来后触发。醒后 Aurora PID 396070 wave44 未变；dlsha `e68e0102…` 前后不变，同 stage/inode、942 files；alloc（不含 stage.json）158,474,240→175,398,912→197,246,976 B（醒后 175.4→197.2 MB）；UI 97% 79.9/82.1 MB（网络 435.7 KB/s、磁盘 1.1 MB/s），focused 暂停，manifest absent。
- **清理/红线/限制**：醒后经 Downloads UI 取消，dlsha `e68e0102…`→`909792ea…`，`download 1281930 failed: cancelled`，stage_dirs=0；清理 389 空目录/0 文件与 19 B marker，`downloads.json` 还原 `c62b0f6c…`，appmanifests 22+111 rc0，tModLoader 相关残留均 ABSENT（既有 Dec22 retained 未动）；runner 回 `aurora.wave42g` PID 400657（sha `4a606dac…`），runner sha `a3d4d7a8…`=基线，state Tab/Home、在线；Sway 61791 未变。红线：DPU 0；VDF 704 rc0、prod 84 rc0、remote saves 421 rc0、boot 10 rc0；`553420.json` ABSENT；shelf `e16a0927…` gen5 不变；app-config dir `581f33e7…`、loader、LSFG config 不变；无 wake timers/残留；`app.ron` 由运行中 app 自写（`e5d37a…`→`5dbf59…`，legacy `odin_display_per_app` 未变）。**限制/事件**：仅 VirtualPad（未测实体手柄、不主张跨睡同一虚拟手柄连续）；下载在 UI 97%（79.9/82.1 MB）取消，未跑完 100%，manifest 始终未出现；首次恢复命令 11:20:25 的 sed 为 no-op（wave42g→wave42g），使 service 再启动 wave44 一次至 PID 400317，11:20:46 修正后仅重启 agy-qa-aurora.service 回 wave42g PID 400657；未触碰 Sway 61791、无错误电源/重启/关机操作；未改 SSoT 状态或计数。

## Wave 44 qa-dsh21 L08.11 安全预检 BLOCKED

- 范围：qa-dsh21 于 2026-12-23 11:25:17–11:27:54 只做 `L08.11` 的严格网络隔离安全预检，证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh21\`（`00-session-summary.json`、`manifest\L08.11.json`、`README.txt`；raw `00-capability-preflight.txt`、`01-privilege-and-timer-probe.txt`、`02-final-readonly-audit.txt`、`03-wave44-readonly.txt`、`04-iptables-readonly-probe.txt`，SHA-256 与摘要一致）。**判定 BLOCKED（安全预检失败），`L08.11=NOT_RUN_BLOCKED`；未施阻、未创建 nft 表、未热切 runner、未启动下载，也没有 Link Offline→Reconnecting→Online、网络票据/确认或续传证据。SSoT 不变：708/845（4 fail / 121 blocked / 12 untested），场景 79/118；`L08.11` 保持受阻，不记 PASS/FAIL。**
- **权限预检（raw 00/01/04）**：`nft` v1.1.6 与 `iptables` v1.8.11（nf_tables）存在，但均无 file capabilities；`armada` uid 1000 的 `CapEff=0000000000000000`，非特权 `nft list tables` rc=1（Operation not permitted），`iptables -S`/`ip6tables -S` rc=4（Permission denied）；`sudo -n` 需密码（rc=1），NOPASSWD 列表不含 nft/systemd-run；`systemd-run --system` 被拒（requires interactive authentication，rc=1，未创建 root timer）。用户 systemd-run 的 2s 无害 timer 确实触发（11:26:48），但 user manager `CapEff=0000000800000000` 仅 `CAP_WAKE_ALARM`，`AmbientCapabilities=CAP_NET_ADMIN` 探测 rc=218/CAPABILITIES。**没有可用且已核实的、独立于 SSH 会话的 root 自动回滚路径**，故未做任何断网/建表尝试。
- **下一步所需的独立管理/回滚条件**：须先由管理员提供并实测可用的非交互 root/管理路径（例如仅授权 `nft` 与 `systemd-run --system` 的免密 sudo，或预置 root service），以及不依赖被断 WAN 或当前 SSH 会话的独立回滚（预置 root timer 或带外管理通道），并在真正断网前验证其会触发、能恢复网络与 SSH；还需只读核对既有 nft/iptables 规则（本轮无权限，未看到）。满足后才可重跑 `L08.11`：真实 tModLoader 1281930 下载中只断 WAN → Link Offline→Reconnecting→Online → 网络票据/确认 → 同任务续传。
- **红线（11:27:21 最终只读审计，raw 02）**：DPU 0；VDF 704 rc0、正式包 84 rc0、remote saves 421 rc0、boot 10 rc0；`553420.json` ABSENT；shelf `e16a0927a4bfaf358cf34ef3c5e4a72da5e12b1299980159b704e244d37e5708` gen5 不变；Sway 61791 未变；运行中仍 `aurora.wave42g` PID 400657（sha `4a606dac…`，runner sha `a3d4d7a8…`=基线），state Tab/Home，inhibit active（agy-qa-inhibit-full PID 399763，agy-qa-kde-inhibit active）；`downloads.json` `c62b0f6c5d9e5df338a84db7b4fb9290f193b9a7d4b440f0c7eb77627506e6a9`（0 tModLoader 条目）；appmanifests 与 qa20 基线一致（22 internal + 111 SD），tModLoader appmanifest/common/downloading/marker/staging 全 ABSENT；`app.ron` 当前 `f88ac9b9…`（运行中 app 可能自写；`odin_display_per_app` 未变，本轮无 app-config 写入）；无 reboot，无 QA 残留（qa-dsh21 units 0，`/tmp/qa-dsh21-*` 探针已清）。
- **wave44 状态（不越级）**：`aurora.wave44` 只读 SHA-256 核对 `e71dfd8e94b497dd45c5dd2465c452ad7226de33e26c47509bfa8e6ba5103c7c`、84,731,816 B，未执行、未热切；Wave 44 重连票据修复目前仍只由 ARM64 CI [51233059833](https://github.com/54pkp/Aurora-ARM64/actions/runs/51233059833) 的 6 条真实 `HeldDownload` 入口测试证明，尚无真机验证，**L08.11 仍受阻**。

## Wave 45-C 合入待验（过期 Decky 肯定手势不再转成 Deny）

- 范围：slot-10 `bc28616b0711dce1939540c1d8d764d147a64ed0`（父 `2b021584`）只改 `apps/desktop/src/bigpicture/quick_access/decky/host.rs` 1 文件（+177/−71），新增 4 项回归测试；merge `4aaebb3535cee4a4b1e8c4df3e3b29a3d0adb800`（Merge Wave 45-C）。#2 两路只读门禁 APPROVE：过期 Allow/Remember/TrustSession 不再转成 `Decide(false)`（避免清 session trust），只关闭当前审批单/清手势/不发动作，保留 `focused_review` 防串单；显式 Deny/Back、未过期资格检查、默认 deny、LocalBridge 独立时限不变。Dot 侧未跑 Cargo，由 #3 gates 与 CI 补验。**`P02b.05` 真机因果未证实，QA 仍 BLOCKED，不记 PASS；SSoT 仍 708/845（4 fail / 121 blocked / 12 untested），场景 79/118。**
- **CI**：[51244145181](https://github.com/54pkp/Aurora-ARM64/actions/runs/51244145181)（head `4aaebb35`）的 `linux-arm64-tests` 与 `linux-arm64` 双 Job success。日志确认 4/4 新增 host.rs 测试真实执行且 `ok`：`affirmative_gestures_send_only_before_the_review_deadline`、`expired_always_allow_does_not_deny_or_activate_another_review`、`explicit_deny_and_back_still_refuse_an_expired_review`、`local_bridge_keeps_its_separate_expired_decision_behavior`（各 1 次）；aurora 套件 `3977 passed; 0 failed; 2 ignored; 359 filtered out`，client `551 passed; 0 failed`。既有 `bigpicture::` filter 已覆盖，无需改 workflow。
- **本地 6 gates 全 exit 0**：w194 shared-target check（`check exit=0`，49.9s）；HOST_CHECK_ROOT/LAUNCHER/BRIDGE/JS 均 exists；`odin3-prepush-check.ps1`（static/i18n/Decky host/4a resume compile/5 cross workspace/6 Python 全 PASS；4b Linux loopback DEFERRED）；progress 15 tests OK；scanout 66 tests OK（skipped=1）；qa-suite 28 tests OK。
- **部署（仅 SCP、原子）**：CI artifact `Aurora-Linux-aarch64.tar.gz` 41,744,084 B / SHA-256 `742ebcde3c70154d8ae1656e1100615b87328d20d0a5e1cc3935adee46f1d857`；解出 `aurora` 84,731,816 B / SHA-256 `f2e4f3bf7e62e615c79ceac6d278219b12698a526f93505274d25c144ee9641f`。`odin-scp.ps1` 上传 `aurora.wave45.tmp` → 远端 tmp sha/size 核对 → chmod 755 → `os.replace` 到 `/var/home/armada/Applications/.aurora-qa-fast/Aurora-Linux-aarch64/aurora.wave45`；`TMP_ABSENT=True`，最终 mode 755。
- **清理/红线**：核对 hash 且 `OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave43`；保留 `aurora.wave42g`（`4a606dac…`）、`aurora.wave44`（`e71dfd8e…`）、`aurora.wave45`（`f2e4f3bf…`），无 `.tmp` 残留。runner 仍 `aurora.wave42g` PID 400657，Sway 61791（starttime 668271），state Tab/Home，inhibit active；DPU 0；VDF 704 rc0、正式包 84 rc0、remote saves 421 rc0、boot 10 rc0（userdata 4085 同）；`553420.json` ABSENT；shelf `e16a0927…` gen5、`downloads.json` `c62b0f6c…`、app-config dir `581f33e7…` 不变；无重启、未切 runner、未碰正式包。

## Wave 45-D 合入待验（本地 bridge 强制退役优先 Expired）

- 范围：slot-11 `22eb2bcbed0d246d0fc5e879fa0da623c4056133`（父 `020c7fc6`）仅改 `apps/desktop/src/bigpicture/quick_access/decky/host/runtime.rs` 1 文件（+179/−16），3 条 runtime 回归（扩展 `full_close_queue_aborts_its_bridge_instead_of_leaving_io_live`，新增 `account_switch_and_closed_bridge_channel_expire_once_before_status`、`queued_close_and_no_bridge_manager_emit_no_retirement_notice`）；merge `56adbaa0f70f4c786432debe385dca9da055f626`（Merge Wave 45-D）。#2 两路只读门禁 APPROVE：本地 bridge 强制退役（切号/上下文失效/bridge_close）先发 `Notice::Expired(local_bridge::REVIEW_ID)`，通知队列仅一格时 Expired 优先、Disconnected 尽力，不发 `Decide`、不改授权/截止/世代门禁。Dot 侧未跑 Cargo，由 #3 gates 与 CI 补验。**防御性修复未真机验证、无 SSoT PASS；QA pending，SSoT 仍 708/845（4 fail / 121 blocked / 12 untested），场景 79/118。**
- **CI**：[51248147246](https://github.com/54pkp/Aurora-ARM64/actions/runs/51248147246)（head `56adbaa0`）的 `linux-arm64` 与 `linux-arm64-tests` 双 Job success。首次 attempt 1 的 `linux-arm64-tests` 在 step 8 `Exercise suspend and resume with a private D-Bus peer` 失败于既有 `bigpicture::system::armada_power::tests::post_wake_armada_profile_drift_reasserts_and_rejects_npu_prefix`（`armada_power.rs:2627`，left Some(Eco)/right Some(Balanced)）；该 fixture 只复制 `armada_power.rs` 等，不含 `runtime.rs`，失败模块相对上次绿 run `4aaebb35` 无 diff，`LAST_REQUESTED_PROFILE` 静态量被并行测试覆盖的既有竞争；用 `gh run rerun 51248147246 --failed` 重跑一次后 attempt 2 恢复全绿。重跑日志确认 3 条 runtime 回归各 1 次 `ok`：`full_close_queue_aborts_its_bridge_instead_of_leaving_io_live`、`account_switch_and_closed_bridge_channel_expire_once_before_status`、`queued_close_and_no_bridge_manager_emit_no_retirement_notice`；aurora core `3979 passed; 0 failed; 2 ignored; 359 filtered out`，private D-Bus resume fixture `100 passed; 0 failed`。`bigpicture::` filter 已覆盖，无需改 workflow。
- **本地 6 gates 全 exit 0**：w194 shared-target check（`check exit=0`，3.0s）；HOST_CHECK_ROOT/LAUNCHER/BRIDGE/JS 均 exists；`odin3-prepush-check.ps1`（static/i18n/Decky host/4a resume compile/5 cross workspace/6 Python 全 PASS；4b Linux loopback DEFERRED）；progress 15 tests OK；scanout 66 tests OK（skipped=1）；qa-suite 28 tests OK。
- **部署（仅 SCP、原子）**：CI artifact `Aurora-Linux-aarch64.tar.gz` 41,612,488 B / SHA-256 `e695f024e41cf07687c2b678064fd88f16f093b055271cadebc5e68442345156`；解出 `aurora` 84,338,600 B / SHA-256 `9be03c67e72c7883c4b1e2fe0ddf4bf365c62e313af0535aa856299de4e14359`。`odin-scp.ps1` 上传 `aurora.wave46.tmp` → 远端 tmp sha/size 核对 → chmod 755 → `os.replace` 到 `/var/home/armada/Applications/.aurora-qa-fast/Aurora-Linux-aarch64/aurora.wave46`；`TMP_ABSENT=True`，最终 mode 755。
- **清理/红线**：核对 hash 且 `OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave44`；保留 `aurora.wave42g`（`4a606dac…`）、`aurora.wave45`（`f2e4f3bf…`）、`aurora.wave46`（`9be03c67…`），无 `.tmp` 残留。runner 仍 `aurora.wave42g` PID 447292，Sway 61791（starttime 668271），state Tab/Home，inhibit active；DPU/LUT/enc35 0→0→0；VDF 704、userdata 4085、正式包 84、boot 10（mismatch=[]）前后摘要一致；`553420.json` ABSENT；无重启、未切 runner、未碰正式包。

## Wave 45 qa-dsh23/24/25 回填

- 范围：2026-12-23 qa-dsh23（12:20:49–12:37）、qa-dsh24（12:37:57–12:49:06）、qa-dsh25（12:50:30–13:02）在 `aurora.wave45` 上复测 9 个 UNTESTED 项；**9/9 均 BLOCKED（无 PASS/FAIL）**。原状态仍为「未测」，不改 SSoT：小功能 708/845（4 fail / 121 blocked / 12 untested），场景 79/118。
- **qa-dsh23（P09a.07–.09，均 BLOCKED）**：P09a.07 精确模式——Vela 0.25.1 无字面「精确模式」UI，仅 FSR4/Fast 低延迟，未打开 Vela 面板、无 exact 日志。P09a.08 实际 NPU 超分——WS 直调 `apply_npu_sr` 回执 `ok` 并写状态，但 TUNIC 无 `VELA_NPUSR` env、无 `libVkLayer_VELA*`、无 npusr log，diag `loaded_graphs=[]`/`total_jobs=0`，非 UI 入口不能算 PASS。P09a.09 实际补帧——仅只读 `fg=false`，未 apply。共同根因：游戏内 layer-shell QAM 不写 QA state；Aurora QAM Decky rail 图标可聚焦但未切到 Decky；改 localconfig 后 TUNIC 未拿 VELA env。终态 runner 回 `aurora.wave42g`；DPU 0、VDF 704、prod 84、remote 421、boot 10；compatdata 已从完整 tar 恢复 624 文件 manifest diff0。
- **qa-dsh24（P09a.10–.12，均 BLOCKED）**：已用 F2→QAM→RB→Decky→鼠标刷新→Vela 行→允许本次视图→拒绝更新探测打开真 Vela 面板（Home 上下文无游戏→无控件）；TUNIC 链接后 F2 为 in-game layer QAM，不写 QA state。未执行暂停/恢复、重置或 `window_fix`。最终 runner `aurora.wave42g` PID 447292、Sway 61791、state Tab/Home；DPU 0、VDF 704、prod 84、remote 421、boot 10 不变；compatdata 624 文件恢复 diff0。
- **qa-dsh25（P04a.08、P04b.05/.06，均 BLOCKED）**：P04a.08 无安全失败安装样本，未安装/卸载/替换/重试；P04b.05 Store 原装面板 root 权限提示反复、一次确认超时，未稳定进入可操作菜单，未触发 reload，Decky PID 1976 未变；P04b.06 无已核实隔离可运行 Store 条目/真实启动结束回执，未点切换桌面。终态 runner `aurora.wave42g` PID 455989、Sway 61791、state Tab/Home；DPU 0、VDF 704、prod 84、remote 421、boot 10 不变。
- **限制**：decky-grants 文件 hash 被 app 权限交互重写，内容仍只有既有 Tech Collections dataset 记录（无 Armada Store），baseline 字节未留存、无法逐字节还原该 epoch。qa-dsh23 首次 settings 恢复曾误删子目录，已从备份恢复，675 文件 manifest 与基线一致；vela-live 31 文件一致。

## Wave 46 qa-dsh27 回填

- 范围：qa-dsh27 于 2026-12-23 13:30:12–13:56:46 在 `aurora.wave46`（SHA-256 `9be03c67e72c7883c4b1e2fe0ddf4bf365c62e313af0535aa856299de4e14359`，84,338,600 B）上只验 `L11.06`–`L11.09`；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh27\`（`00-session-summary.json`、`manifest/L11.06.json`–`L11.09.json`、`SHA256SUMS.txt`，63/63 条 SHA-256 核对一致）。**`L11.06` PASS、`L11.07` PASS（限部分下载）、`L11.08` BLOCKED、`L11.09` PASS（限部分本地内容）；小功能 708→711/845（4 fail / 118 blocked / 12 untested），场景 79/118 不变。**
- **样本安装**：免费 `1281930 tModLoader` 经 Aurora Install 页实装完成（13:37:04 +08:00）：`StateFlags=4`、942 files、207,047,510 B、buildid 27054496。
- **`L11.06` PASS（依赖完整性，只读）**：真实父项 `#2824688072 Calamity Mod`（385.7 MB）显示「必需项目 1 个（缺少 1 个，0 个未确认）」，缺必需 `#2824688266 Calamity Mod Music`；子项详情未缓存未打开（只在父项详情依赖行看到，未按 A 进入、无子项 Hub Item 请求）。
- **`L11.07` PASS（实际订阅；范围受限：订阅成立 + 已落盘部分下载）**：父项详情按 A 订阅后 UI 头部 `#2824688072 · 已订阅`、toast「已订阅」、操作变「取消订阅」；私有 `…/workshop-records/e511908a…/workshop/content/1281930/2824688072` 13:47:42 创建，5 个文件落盘，du 6→108→122 MiB，`2026.4/CalamityMod.tmod` 13:54:43 转正式（119,920,773 B）。**未完成完整安装：无 `appworkshop_1281930.acf`、UI 仍「未安装」、必需子项 #2824688266 未下载完。**
- **`L11.08` BLOCKED（实际更新）**：唯一订阅项仍在首次下载（122 MiB partial，无 ACF 记录），没有完整旧版可比较、无可用更新候选，未观察更新提示；未伪造旧 manifest，Sync-now 不计更新，未执行更新动作。**不记 PASS/FAIL。**
- **`L11.09` PASS（退订保留本地内容；范围受限）**：退订确认默认焦点「取消」，DPAD_DOWN 选第二项「取消订阅并保留本地文件」按 A 后 UI 显示已取消订阅、本地文件已保留，操作回「+ 订阅」；同 5 文件 122 MiB 仍在（1 个正式 `.tmod` + 4 个 `.sirpart`），随后人工清理测试记录树。**仅证非删除，内容仍是部分初始下载。**
- **终态/红线**：runner 回 `aurora.wave42g`（SHA-256 `4a606dac8d2ceb8499fc711a786613b21052920cdb8a22a39f92007ab1b9f9a0`，PID 488532），Sway PID 61791 未重启，state Tab/Home（`focused_id 0x1da68acaae1fd8bf`、`modal=null`）；DPU/LUT/enc35=0；VDF 704 rc0、userdata 4085 rc0、remote saves 421 rc0、正式包 84 rc0、boot 10 rc0、既有 workshop 527 rc0、steamapps-state 1493 rc0、cloud-backups 2 rc0 均基线；`downloads.json` `c62b0f6c…`、`app.ron` `ce7bfb45…` 基线；tModLoader 安装/清单、common/downloading/compatdata、workshop-records、userdata/326024970/1281930、`.aurora-install` marker 全 ABSENT，appmanifests 22，仅既有 retained_1281930（943 rc0）与 librarycache_1281930（6 rc0）留。
- **限制/事故（如实）**：wave46 Workshop 页 QA state 的 `focused_id`/`focused_label` 持续 null，改用截图/像素判断 + 3 个串行一次性审图子代理（最大并发 1）、直接读图 4 张，**偏离「导航截图 0」目标**；385.7 MB 下载约 0.3 MB/s，13:48 系统采样已 151 步、触预算后中止，L11.07/.09 仅覆盖部分下载；`systemctl --user stop` 后瞬态 `agy-qa-aurora.service` 消失，用 `systemd-run --user --unit=agy-qa-aurora --collect /run/user/1000/agy-qa-sway/run-aurora.sh` 重建并核实 wave42g active，仅动 runner unit，Sway 61791 未动。

## Wave 46-B 路线 B 合入待验（4 修复 + 4 QA harness）

- 范围/合入：Wave 46-B 路线 B 八路均基于 `0935250c`，逐 commit `--no-ff` 合入：slot-01 `deb39689c317d426651d9785fbdf4ec021f9566c`（merge `1901e5021679a87e9da0208245781b7c16053bac`）、slot-02 `ae71106922074a43ecbc1970011ddad33c54b391`（merge `3828a16ee6713fa10877fb0b662ada4d9cbb7fb8`）、slot-03 `de844e8f994b62ccb1c189fe3b0d046823b3a965`（merge `af2cc9e25ebaf81e1f10521caa93d679e485bb93`）、slot-04 `0c147cab3de5bf51c55a36dc33029a7419b4a7b8`（merge `95a8c43134b5a2a1e7b57baac34bc57bd72c579e`）、slot-05 `31a7f0224fe47e99e4b40d9eacd39e727ad58b0e`（merge `3b81731987442693689937e281efef1193a5f5ed`）、slot-06 `d7082f0bb932e95cc12ad1d68f39cd7c53536e7d`（merge `3261af6d63828afcd19af36f36040d6d946adbfc`）、slot-07 `c125d17bd20de8be5ef4cf4891de394990507374`（merge `31175418b283dcda49223f31b6667fd7ac32dd43`）、slot-08 `d46a6bed49abbdefb48791729391cfcc00649039`（merge `b705204c36297a4bad436e88159c94ab4f297c9b`）。白名单范围核对：slot-01 仅 `apps/desktop/src/bigpicture/{mod.rs,odin.rs}` 2 文件（+453/−20，7 测试）；slot-02 仅 `quick_access.rs`（+211/−14，3 测试）；slot-03 仅 `crates/client/src/{launch.rs,session.rs}` + `crates/local/src/lib.rs`（+339/−6，4 测试）；slot-04 仅 4 个 Decky 文件（+253/−12，3 测试）；slot-05..08 仅各自 `tools/odin3-qa-suite/<dir>/**`（clash_mock 10 / fixtures 10 / w40b02_display 12 / hdr_lab 15 测试）。零冲突，未删测试。
- slot-04 安全边界本地复核（**PARTIAL**）：`0c147cab` 只实现 verified local read 默认免重复提示 + `AURORA_DECKY_STRICT_CONSENT` 默认关（`strict_consent=false`）；**未实现用户要求的全量 root/写自动放行，也未移除 `is_forbidden_npu_write`；后续续修**。复核未见必须停报的安全问题：仅 6 个精确 read 方法（`get_catalog/get_status/get_rgb/get_fans_state/get_core_status/get_version`）、`session_eligible` 精确参数、Loaded + loaded_version + binding/fingerprint、每次 fresh inventory verify、epoch/generation/时限 revalidate、`reviewed_power` 不走该路径，默认 strict 关闭 fail-closed。集成修复（不删保护）：`1946a364bb26e39175767a17ed2da7015a55f6d4` 给 host-check/wire-only 补 fail-closed stub（`policy_reads=false`/`local_read_permit=None`）修 slot-04 导致的 Decky host gate 编译失败；`15178bf0eb93ab88e6d0c0e3d24f7edd0632ea35` 永久补 `.github/workflows/linux-arm64.yml` 4 条 Vela launch 测试过滤（原 core filter 漏掉）。
- CI：初次 [51263508738](https://github.com/54pkp/Aurora-ARM64/actions/runs/51263508738)（head `1946a364`）`linux-arm64` success，`linux-arm64-tests` 仅 1 条新测试失败：`local_policy_epoch_distinguishes_verified_absence_and_revocation_without_creating_records`（grants.rs:1542 left None / right Some(None)；aurora 3991 passed / 1 failed），根因是新测试把 tempfile 3.27 默认 0755 的 tempdir 当 config_root，grant store 正确 fail-closed；产品行为正确。test-only `0bf095dc9320b3d94bd2a03a9cf98239e2c88364` 改用私有 `tmp.path().join("config")`（0700），全部断言不变。最终 [51265267575](https://github.com/54pkp/Aurora-ARM64/actions/runs/51265267575)（head `0bf095dc`）的 `linux-arm64-tests` 与 `linux-arm64` 双 Job success；日志确认新增 17 条 Rust 测试全 17/17 ok：aurora 13（slot-01 7 + slot-02 3 + slot-04 3）、client 3、local 1；aurora `3992 passed; 0 failed; 2 ignored; 359 filtered out`，client `554 passed; 0 failed`、local `87 passed; 0 failed`；private D-Bus resume fixture `100 passed; 0 failed`。新 harness 4 目录 README 命令本地全 exit 0：clash_mock 10、fixtures validate-sample/rehearse-restore + 10、w40b02_display 12、hdr_lab 15。
- 本地 6 gates 全 exit 0（修后复跑）：w194 shared-target check（`check exit=0`，16.1s）；HOST_CHECK_ROOT/LAUNCHER/BRIDGE/JS 均 exists；`odin3-prepush-check.ps1`（static/i18n/Decky host/4a resume compile/5 cross workspace/6 Python 全 PASS；4b Linux loopback DEFERRED）；progress 15 tests OK；scanout 66 tests OK（skipped=1）；qa-suite 28 tests OK。
- 部署（仅 SCP、原子）：CI artifact `Aurora-Linux-aarch64.tar.gz` 41764714 B / SHA-256 `fea4c3ad16a6370290d0abb41560b227a5ed77e07dd832d8800360cdc999af52`；解出 `aurora` 84732016 B / SHA-256 `9fe357106c09005bb7e4de1b6118916ba55d934b0d479d5b4c1d1fa58aa9b59a`。`odin-scp.ps1` 上传 `aurora.wave47.tmp` → 远端 tmp sha/size 核对 → chmod 755 → `os.replace` 到 `/var/home/armada/Applications/.aurora-qa-fast/Aurora-Linux-aarch64/aurora.wave47`；`TMP_ABSENT=True`，最终 mode 755。
- 清理/红线：核对 hash 且 `OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave45`；保留 `aurora.wave42g`（`4a606dac…`）、`aurora.wave46`（`9be03c67…`）、`aurora.wave47`（`9fe35710…`），无 `.tmp` 残留。runner 仍 `aurora.wave42g` PID 488532（starttime 5693528），Sway 61791（starttime 668271），state Tab/Home，inhibit active；DPU/LUT/enc35 0→0→0；VDF 704、userdata 4085、正式包 84、boot 10（mismatch=[]）前后摘要一致；`553420.json` ABSENT；无重启、未切 runner、未碰正式包。
- 风险/未验：**四项修复（slot-01..04）与四个 harness 均尚未真机验证，QA pending，不记 SSoT PASS**；slot-04 仅 partial（全量 root/写自动放行与移除 `is_forbidden_npu_write` 未做）；SSoT 仍 711/845（4 fail / 118 blocked / 12 untested），场景 79/118 不变（qa-dsh27 已于 `f1702731` 回填 711/845）。

## Wave 47-C Decky 全量免确认（默认能力授权）合入待验

- 范围/提交：`0a74ee8974c9e1fe65f15ee94cea015dcd2e30a2`（实现）+ `fbd22a10ed7668e459a584097e8e4535458d92b9`（只更新 `tools/odin3-decky-keyboard/check.py` 的 bridge.py PIN）。仅改 Decky 边界与对应测试：grants.rs 新增编译期五插件能力清单（Armada Control 0.1.0 root、Armada Store 0.2.0 root、Armada Emulation 0.1.2、Vela 0.25.1、Decky Clash ARM64 1.3.4）与 `LocalActionPermit`；`Approval::LocalAction`→`Dispatch::LocalAction`→Loader worker 执行点 `revalidate`+`commit` 单次消费；`GrantState::policy_action` 只在默认（非 strict）真实本地视图签发；`is_forbidden_npu_write` 退役，由 `reserved_npu_method` + `has_forbidden_npu_path_arg` + 受保护终止 RPC 拒绝取代；bridge.py 锁定唯一宿主顶层文档 + 每文档随机 token；host.jsx/keyboard.js 在桥注入 token 时随消息附带。新增 3 条 Rust 回归（已进 `REQUIRED["aurora"]`）、3 条 bridge 回归与 1 条 host token 回归。
- 授权边界：默认 `strict_consent=false`（未设/0/false）五插件本机自身 Loader 调用按能力清单免确认；`AURORA_DECKY_STRICT_CONSENT=true/1/非法值` 仍严格（policy_epoch 不签发）。`reviewed_power` 跳过；NPU 保留方法（含 benign 状态探针）全部不走能力票，typed NPU 路径未改且 `call_npu` 只认 `ExplicitConfirm`；越权例外保持：outbound report、update/upgrade、受保护终止、`/run/vela-npu/power` 路径、`set_companion_locked` 与 `get_initial_config` 仍逐次原生确认；Legacy v0 kwargs 路径不接受 action ticket。Clash `get_config` 仍只经宿主替换的 `get_core_status`（默认读票按替换方法签发）；Clash 控制类方法在 clash 守卫中接受 LocalAction。host-check/wire-only 补 fail-closed `LocalActionPermit`/`local_action_permit` stub。（此五插件清单/默认边界已被 Wave 51 用户纠偏取代：默认 strict=false 全量本机 Allow；见文末 Wave 51。）
- 本地 6 gates 全 exit 0（复跑）：w194 shared-target check `check exit=0` 20.1s；HOST_CHECK_ROOT/LAUNCHER/BRIDGE/JS exists；`odin3-prepush-check.ps1` static/i18n/Decky host/4a resume compile/5 cross workspace/6 Python 全 PASS（4b DEFERRED）；progress 15 tests OK；scanout 66 tests OK（skipped=1）；qa-suite 28 tests OK；4 个 harness 目录全 exit 0；`node --test` 240 tests pass；`python -B -m unittest test_bridge_lifecycle` 22 tests OK。aarch64 `cargo test --no-run` 编译通过（46 warnings，无本次 Decky 文件）。
- CI：初次 [51276816638](https://github.com/54pkp/Aurora-ARM64/actions/runs/51276816638)（head `0a74ee89`）两个 job 同因失败：`tools/odin3-decky-keyboard/check.py` 的 PIN 仍固定旧 `bridge.py` 摘要（`package-revision-bridge.py`），非产品测试失败；`fbd22a10` 只更新该 PIN 为 `0653de40…`。最终 [51278319273](https://github.com/54pkp/Aurora-ARM64/actions/runs/51278319273)（head `fbd22a10`）`linux-arm64` 与 `linux-arm64-tests` 双 success；aurora `3995 passed; 0 failed; 2 ignored; 359 filtered out`（+3 新测试 3/3 ok）；client 554、local 87、resume 100 均 0 failed。
- 部署（仅 SCP、原子）：CI artifact `Aurora-Linux-aarch64.tar.gz` 42752199 B / SHA-256 `64ad12d85e0430b85a29805ce71ee523302e26a766e3291c6d05e4be685e4c5c`；解出 `aurora` 87943280 B / SHA-256 `ca155c528f55e4e132551d904770f6c5683d89d0d9e867716275fdd669716df0`。上传 `aurora.wave48.tmp` → 远端校验 sha/size → chmod 755 → `os.replace` 到 `.aurora-qa-fast/Aurora-Linux-aarch64/aurora.wave48`（mode 755，TMP_ABSENT=True）。同批把新 `libexec/decky/bridge.py`（16642 B，`0653de40…`）与 `host.js`（322668 B，`81213c40…`）经 tmp → sha 校验 → os.replace 替换（保留 `.pre-w50.bak`）；`start-host`/`NOTICE` 摘要不变未动。`aurora` 符号链接与 runner 未切换。
- 清理/红线：核对 hash 且 `OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave46`；保留 `aurora.wave42g`（`4a606dac…`）、`aurora.wave47`（`9fe35710…`）、`aurora.wave48`（`ca155c52…`），无 `.tmp` 残留。runner 仍 `aurora.wave42g` PID 519613（starttime 6080669），Sway 61791（starttime 668271），inhibit active；DPU/LUT/enc35 0→0→0；VDF 704、userdata 4085、正式包 84、boot 10（mismatch=[]）前后摘要一致；无重启、未切 runner、未碰正式包。
- 风险/未验：**本波（默认全量免确认 + 网页隔离）尚未真机/真实 WebKit QA，QA pending，不记 SSoT PASS**；SSoT 仍 711/845。`get_initial_config` 与 `set_companion_locked` 仍逐次确认（Armada Control 初始化配置走原生 Allow-once 路径）；`update_state(true)`、`get_settings`、Clash `get_config`（宿主替换为 `get_core_status`）按能力清单免确认，待真机确认。`host.test.mjs` 原不在 CI 的 node 测试清单内（本地已跑 16/16）；Wave 48-A 已把它补入 `linux-arm64` job 的 `node --test` 清单（见 Wave 48-A 记录）。QA-dsh29 的 Vela env FAIL（`VELA_NPUSR_*` 未全量进 TUNIC）与本波无关，仍待后续 QA。

## Wave 47 实机回填（qa-dsh29）

- 范围/口径：qa-dsh29 于 2026-12-23 14:44:33–15:01:43 +08 在 `aurora.wave47`（SHA-256 `9fe357106c09005bb7e4de1b6118916ba55d934b0d479d5b4c1d1fa58aa9b59a`）上做 3-slot 实机复核；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh29\`（`README.txt`、`00-session-summary.json`）。仅读 `/tmp/aurora-qa-state.json` 与 Sway IPC `send_tick aurora-*`，**0 截图、0 视觉子代理，未用实体手柄/uinput 做成功入口**。本轮 **+0 PASS**；回填后 711/845（84.1%），5 失败 / 118 受阻 / 11 未测，场景 79/118（66.9%）。
- **slot-01（W12/W12.01 回归补证，不改状态）**：TUNIC（`553420`）running+focused 时，layer-shell 游戏内 QAM 可打开并保持 `InGameQam`；`aurora-rb` 经 System→Performance→Media→Decky→Notifications→Friends→System，`21` 显示 Decky tab 仍 `InGameQam`。证据 `12-relaunch-720p-qam.log`、`14-ingame-qam-rb-tabs.log`、`21-ingame-qam-decky-tab.log`。W12/W12.01 既已通过，仅补回归链接，不重判 W12.02–.04/G10 等。限制：06 的 F2 未开 QAM；07 的临时 VirtualPad Guide+A 后 TUNIC 崩溃（Player.log Crash!!!，疑虚拟手柄热插拔，不计 Vela 失败）；成功入口是配置绑定的 Sway IPC，不是物理手柄/uinput。
- **slot-02（仅回归记录）**：Decky rail 上 `aurora-accept`（Press::A）只把焦点移入 body `刷新`（`focused_label="刷新"`、`decky_plugin=null`），0.5/1/1.5/3s 后均未自动打开插件（仅既有 Wine Cellar 进程）；`aurora-back` 从 picker 直接关 QAM 回 Tab/Home，未返回 rail。证据 `21`/`22`/`23`。D01/D03 既有 PASS，无独立 rail-A feature，不改 D01.04/D03.01–.09/G08/G10；**B 关闭是根 picker 合约，不是「B 返回 rail PASS」**；A 是 Sway tick 的 Press::A 路径，非物理/uinput。
- **slot-03（P09a.08 未测→失败）**：正常 per-game LaunchOptions 只把 `VELA_NPUSR=1`（另有 `DISABLE_GAMESCOPE_WSI=1`）送进 TUNIC；`VELA_NPUSR_MODEL/RES/SHARP/EDGEAA/IN_RES/LIVE_FILE/LOG_FILE` 均未进入。TUNIC maps 有 `libVkLayer_VELA_npusr.so`，但 `/tmp/vela-live/npusr-553420.log` 仅 254 B `Bypassing near-1080p 1920x1080 -> 1920x1080`；NPU `active_clients=0`、`total_jobs=0`、`loaded_graphs=[]`。前导 env、`/usr/bin/env` wrapper 及编辑后重启 Aurora 重载仍只有 marker 入游戏。**docs/odin3-features.zh-CN.md 的 P09a.08 未测→失败**（引用本次锚点），保留 qa-dsh23 历史 BLOCKED。父 P09a 仍「缺口」（仅补链接不改状态）；P09a.04/.05/.07/.09–.12、G05 通用 Launch Options 等不扩大重判。
- **失败/对照证据**：`04-vela-scope-config-launch.log`、`05-tunic-vela-effect.log`、`15-env-inres-probe.log`、`31`/`32`、`34` 为正常路径失败证据；`27`/`29`/`30`/`36`/`38` 是临时把全量 `VELA_NPUSR_*` 全局 export 进 runner 的正对照（Aurora runner 亦被污染；真实 NPU SR log `cunny4x32_m15x_720_d2s3`、`total_jobs` 498→5163、`total_errors=0`），仅证 Vela/layer/NPU 可工作，**非产品 PASS**、非正常 per-app 路径成功。
- **红线/终态**：`35-restore-redlines.log` 8 份必查 manifests rc=0（另 tunic-compatdata 624、upscale 675、vela-live 31 亦 rc=0）；DPU/LUT/enc35=0；runner 恢复 `aurora.wave42g` PID 519613（sha `a3d4d7a8…`，env 无 VELA），Sway 61791 未重启；state Tab/Home；保留 wave42g/wave46/wave47。非红线 steaminrust-config 8 个动态文件差异已如实记录，不在必查 manifest 内。

## Wave 48-A 合入待验（4 路修复 + CI 补测 + wave49 部署；QA pending）

- 范围/合入：w51 已完成四个 `--no-ff` merge，本轮保留不重做，均基于 `d2db3996`：slot-04 `f66078cec4e738b11db61871b574fbb13d2c2253` → merge `c796a251c0f5bf34698ad17971ed83f2c772ba91`（W09 离线比较器只对可比报告排名；`tools/odin3_compositor_bench.py` + `tools/test_odin3_compositor_bench.py`，+212/−25）；slot-05 `94a88b1e59ab0788d16bb45f4cb8b3f14a4b07cc` → merge `88a78f34ec70acfba464020f7dc06463869dd7e9`（Workshop QA 脱敏焦点投影；`bigpicture/mod.rs`、`screens/workshop.rs`，+253/−16）；slot-06 `f806906c0c560c80470f1f2502db15bc26055836` → merge `95a4df87ee2bc3b7a9c05f31d8539863c45d590c`（armada_power 测试状态隔离，生产语义不改；+44/−2）；slot-07 `e974eaececdb6d2420608da25446fe25176c1336` → merge `5afb57567f3d0813627061ecfaf23659712c2727`（Vela env 六标量白名单；`crates/client/src/launch.rs`，+189/−71）。零文件冲突，未删测试。
- 范围/未做：slot-07 只投影 `VELA_NPUSR`/`MODEL`/`RES`/`SHARP`/`EDGEAA`/`IN_RES` 六个标量，`VELA_NPUSR_LIVE_FILE`/`LOG_FILE` 因无安全证明不投影；保留 `session.rs` 当前账户/AppID/偏好重读，不改父进程 env。slot-05 保留 Wave 46-B in-game QAM 代码与测试；slot-06 仅测试隔离（`parallel_armada_profile_requests_are_isolated`，Barrier 自管并发；`tools/odin3-test-target.py` 的 `--test-threads 1` 不变）。
- CI 覆盖修复：`.github/workflows/linux-arm64.yml` 的 `linux-arm64-tests` 增加 `python3 -B tools/test_odin3_compositor_bench.py`；client core filter 用两条新 Vela 测试名替换已删除的 `vela_launch_token_is_a_single_checked_assignment`；`tools/odin3-core-results.py` 的 `REQUIRED["aurora"]` 加 3 条（`bigpicture::qa_state::workshop_qa_tests::workshop_qa_respects_private_and_overlay_gates`、`bigpicture::screens::workshop::tests::workshop_qa_focus_tracks_confirm_and_return`、`bigpicture::system::armada_power::tests::parallel_armada_profile_requests_are_isolated`），`REQUIRED["client"]` 加 2 条 Vela 测试。`linux-arm64` job 的 `node --test` 清单补 `host.test.mjs`（原漏跑；本地 16/16）。
- SSoT：qa-dsh29 按交接回填，仅 P09a.08 未测→失败（slot-01 W12/W12.01、slot-02 D01/D03 仅回归链接，不改状态；不重判 P09a 其他子项/G05 等）。`python -B tools/odin3-progress.py` 写两份 README、`--check` exit 0；**711/845（84.1%），5 失败 / 118 受阻 / 11 未测，场景 79/118（66.9%）**；`git diff --check` exit 0。+0 PASS。
- 本地门禁（共享 target，未 cargo clean、未用 slot target）：w194 `check exit=0 elapsed=86.4s`；HOST_CHECK_ROOT/LAUNCHER/BRIDGE/JS 均 exists；`tools/odin3-prepush-check.ps1` exit 0（static/i18n/Decky host/4a resume compile/5 cross workspace/6 Python 全 PASS；4b Linux loopback DEFERRED）；`test_odin3_progress.py` 15 tests OK；`test_odin3_scanout.py` 66 tests OK（skipped=1）；`odin3-qa-suite` 28 tests OK；4 个 harness 目录 exit 0；`test_odin3_compositor_bench.py` 33 tests OK；`test_odin3_core_results.py` 7 tests OK；aarch64 `cargo test --no-run`（aurora bin + client lib）exit 0，并核对 5 条新测试全名在编译产物中。
- CI：[51324471096](https://github.com/54pkp/Aurora-ARM64/actions/runs/51324471096)（head `da5453171d9370ca938982352248d2e3d9eeb369`）**双绿**：`linux-arm64` success、`linux-arm64-tests` success。日志确认 `test_odin3_compositor_bench.py` Ran 33 tests OK、`host.test.mjs` 用例实际执行（`node --test` 全量 240 pass / 0 fail）；新测试逐条 `ok`：workshop 2、armada_power 1、Vela 2；aurora `3998 passed; 0 failed; 2 ignored; 359 filtered out`（3995→3998，+3）、client `555 passed; 0 failed; 658 filtered out`（554→555，+1；旧 Vela 测试被两条新测试替代）、local 87 passed、resume 101 passed。
- 部署（仅 SCP、原子）：CI artifact `Aurora-Linux-aarch64` zip 42,205,859 B（zip sha256 `1ecbd67e…`）；`Aurora-Linux-aarch64.tar.gz` 42,338,506 B / SHA-256 `d36faa486f7c0fada90a821924a7cd11a8f697ad92d530da7869f7b08a257d65`；解出 `aurora` 86,632,560 B / SHA-256 `c490cd4a9e8eac605a96e77866ca2c5e1f3365bf73b9795a6301e5d45bee8c7a`。上传 `aurora.wave49.tmp` → 远端校验 sha/size → chmod 755 → `os.replace` 到 `.aurora-qa-fast/Aurora-Linux-aarch64/aurora.wave49`（mode 755，TMP_ABSENT=True）。未切换 runner，未改 Sway/正式包。
- 清理/红线：核对 hash 且 `OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave47`；保留 `aurora.wave42g`（`4a606dac…`）、`aurora.wave48`（`ca155c52…`，qa-dsh31 在用，未动）、`aurora.wave49`（`c490cd4a…`），无 `.tmp` 残留。runner 仍 `aurora.wave42g` PID 630285（starttime 7759781，unit active；未杀/未重启）；Sway 61791（starttime 668271，wlroots maps=4）；state Tab/Home。DPU/LUT/enc35 0→0→0；VDF 704、userdata 4085、正式包 84、boot 10（mismatch=[]）前后摘要一致。
- 风险/未验：**四路修复均尚未真机验证，QA pending，不记 SSoT PASS**；SSoT 仍 711/845（5 失败 / 118 受阻 / 11 未测），场景 79/118。Vela `LIVE_FILE`/`LOG_FILE` 未投影；`P09a.08` 已为失败、待修复合入后真机重测；既有 D04.11 FAIL/NO-GO 等阻断不变。

## Wave 50 实机回填（qa-dsh31 LSFG 三提示）

- 范围：qa-dsh31 于 2026-12-23 19:28–19:41 +08 在 `aurora.wave48`（SHA-256 `ca155c528f55e4e132551d904770f6c5683d89d0d9e867716275fdd669716df0`，87,943,280 B；runner 624742；`strict_consent=false`）做 P06d.04 等实机复核；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh31\`（`00-session-summary.json`、`logs/17–31`、`refs/lsfg-index.js`、`refs/lsfg-main.py`、`refs/lsfg-live_settings.py`）。
- **P06d.04 仍 BLOCKED（不升 PASS）**：游戏内 QAM→Decky→`LSFG-VK + SGSR` 在 `strict_consent=false` 下 `get_panel_state[553420]` 首次打开即弹「插件请求 …（拒绝 / 仅允许这一次）」；Allow once 后页面加载（`tab=信息 focused_label=信息`），重开又弹、同次再弹，共观察 3 次；第三次允许后 14s 时间线 + 90.1s / 125 张截图哈希监视未再弹（未证明 1s 轮询稳定免弹，不称无限循环）。**未做 UI 写入，`~/.config/lsfg-vk-sgsr/profiles/553420.json` ABSENT**，不能称逐游戏独立配置可建/可读回；P06b.02–.04 未执行（BLOCKED）。红线 DPU/LUT/enc35=0；704/4085/421/84/10 摘要一致；LSFG config 树 sha `ee546e58…`、global sha `007bfbf1…` 前后不变；非红线 `app.ron` 变化已披露；终态 runner `aurora.wave42g`，Sway 61791 未重启。
- 只读审计（Wave 49-B C1/C3）：根因 `decky/grants.rs::LOCAL_ACTION_CAPABILITIES` 五插件清单不含 LSFG；`get_panel_state` 非纯读（`_ensure_vela`、可能持久化 `vela_active_hint`、`get_global` 触发旧全局/其他 profile 迁移、DLL 扫描、返回其他游戏 override_details），`is_non_readonly_getter` 保留。结论：不把 LSFG 并入排除式全方法表，另做正向方法/参数契约切片（见下）。

## Wave 50 实机回填（qa-dsh32 P09a.08 PASS）

- 范围：qa-dsh32 于 2026-12-23 20:21:34–20:26:26 +08 在 `aurora.wave49`（SHA-256 `c490cd4a9e8eac605a96e77866ca2c5e1f3365bf73b9795a6301e5d45bee8c7a`，86,632,560 B，mode 755，CI run 51324471096）复核 P09a.08；证据根 `D:\Aurora-Tools\qa-evidence\qa-dsh32\`（`00-session-summary.json`、`README.txt`、`logs/00–08`、`remote/agy-qa-dsh32`）。
- **P09a.08 转 PASS（仅此一项）**：`VELA_NPUSR=1 VELA_NPUSR_MODEL=cunny VELA_NPUSR_RES=game VELA_NPUSR_SHARP=0 VELA_NPUSR_EDGEAA=2 VELA_NPUSR_IN_RES=720p %command%` 写入 553420 后，TUNIC PID 650355 六键逐字读回完全一致；runner 649190、父进程、未配置 TUNIC 对照与另一游戏 Megabonk 的 Vela env 均为 0。Vela layer `libVkLayer_VELA_npusr.so` maps=4，非 bypass 实际 `ACTIVE! Virtual 1920x1080 -> NPU(1280x720->1920x1080) @fsr4npud_cunny4x32_m15x_720_d2s3`；NPU jobs 5163→9014，total_errors 0→0，loaded_graph `cunny4x32_m15x_720_d2s3`。退出后 localconfig 恢复原 sha `4104b043…`，runner 回 `aurora.wave42g` PID 652731，Sway 61791 未重启；DPU/LUT/enc35=0，704/4085/421/84/10 mismatch 0。非红线 `app.ron` 变化已披露（非必查清单）。

## Wave 50 合入：LSFG `get_panel_state` 宿主只读快照（默认非 strict；无自动写）

- 范围（G2/G3 审计后修订）：唯一新增的默认自动通道是 **`get_panel_state([current_game])` 的宿主只读快照** —— 不调用插件 getter、不铸 Loader 票。两个 auto setter（`set_section_override`/`update_settings`）已撤回：插件的 setter 内部仍组合副作用 `get_panel_state`（`_ensure_vela`、hint 持久化、旧 schema 迁移、跨 override 枚举），事后投影收不回；`local_action_permit` 对 LSFG 不再出票（`LOCAL_ACTION_CAPABILITIES` 仍五插件）。写仍走原生逐次确认；host 窄写另开 wave 评审。（Wave 51 用户纠偏已删除五插件清单：默认 strict=false 全量本机 Allow；strict 仍严格；见文末 Wave 51。）
- 快照资格：`LSFG-VK + SGSR / 1.0.4-motion862.research.2 / API 1 / root=true` 编译期 pin + live Loader `Status::Loaded`、`version == loaded_version`、API、root、owner、`matches_binding`，并且 **live `bundle.grant_fingerprint() == self.fingerprint == scope.code`**（view 授权时记录的本地 Loader 安装内容指纹；换包/未知拒绝）与 `scope.policy_epoch() == policy_epoch`。默认非 strict（policy_epoch 存在）才走；strict/preview/owner 不符拒绝。**必须 `running_appid == viewed_appid == Some(game) != 0`**：仅浏览（viewed only）、仅 running、两 id 不同或 0 都不行（无 `or` 回退）。
- 异步边界：`spawn_blocking(lsfg_snapshot)` await 返回后重验 view generation、owner、active game、policy epoch、live fingerprint（`lsfg_snapshot_still_current`），任一变化不回旧快照；**eligible 的 get_panel_state 若快照构建失败（缺 global / schema<3 / 不可读 / 符号链接）→ 直接 `Aurora service unavailable`，不再回落原生 confirm→旧 getter**。非 canonical 形状与 strict 仍走原路径。
- 纯快照：只读 `~/.config/lsfg-vk-sgsr/global.json`（要求 schema 3，不迁移）与 `profiles/<appid>.json`，按插件 sanitize / section override 语义得当前游戏有效值；不写盘、不扫 DLL、不跑 Vela helper、不读他游 profile。`runtime` active.json/manifest、`dll` 文件存在性、`vela` 简化只读、`telemetry` 仅取当前 appid 且 `lsfg_project_telemetry` 逐字段白名单（数值/布尔/限定 token 字符串；未知 key、名字、路径全丢弃；app_id 必须严格等于当前 game，否则 null）、`system_opt` 仅 `/proc/meminfo`。`project_lsfg_state` 对原生确认响应做同形投影（只当前游戏 detail；app_name 与 detail name 不从 raw 取）。`panel`/`thermal`/`cpu_boost` 为 `supported:false` 占位（硬件读数未移植）。
- 测试（5 条入 `tools/odin3-core-results.py` 的 `REQUIRED["aurora"]`，未删旧测试）：`grants::tests::wave50_lsfg_snapshot_identity_is_exact`、`host::runtime::tests::wave50_lsfg_snapshot_is_current_game_only`、`wave50_lsfg_snapshot_policy_is_strict_and_context_bound`、`wave50_lsfg_snapshot_revalidates_after_await`、`wave50_lsfg_telemetry_is_field_whitelisted`。
- CI 记录：首次 run 51334823008（head 6d74cc3b）`linux-arm64` success、`linux-arm64-tests` 1 failed（旧夹具 `policy_epoch` 硬填 `Some(Some(1))` 与 scope 的 `Some(None)` 不一致，`permit.revalidate()` 断言）—— 该版已被本次修订取代，不记绿。修订后 CI 见下。


## Wave 50 CI、部署记录（QA pending）

- CI：run [51338826888](https://github.com/54pkp/Aurora-ARM64/actions/runs/51338826888)（head `db034c854186d0f33424d4d5efabd452f36cf3f3`）`linux-arm64` 与 `linux-arm64-tests` 双 success；aurora 套件 `test result: ok. 4003 passed; 0 failed; 2 ignored; 0 measured; 359 filtered out; finished in 78.17s`，5 条 Wave 50 新测试逐条 ok。此前 run 51334823008（`6d74cc3b`）唯一失败是旧夹具 `policy_epoch` 硬填与 scope 的 `Some(None)` 不一致（`permit.revalidate()` 断言），该版已被快照-only 修订取代，不记绿。
- 本地：6 gates 全 exit 0（w194 check 2.7s；prepush 7/7 PASS；progress 15 tests OK；scanout 66 tests OK (skipped=1)；qa-suite 28 tests OK；4 harness 全 0）；aarch64 `cargo test --no-run` 编译 exit 0。
- artifact：`Aurora-Linux-aarch64.tar.gz` 42,096,484 B / SHA-256 `e2d087c335c213b95dd1a6b56b6a47cf921b7caaa49797c7d569430eb4190945`；解出 `aurora` 85,059,696 B / SHA-256 `3123ad1f5218c6ebbe1874af853ef9ed5f39755aea23d7051c91e74dd0232a38`。SCP `aurora.wave50.tmp` → 远端 sha/size 校验 → chmod 755 → `os.replace` 到 `.aurora-qa-fast/Aurora-Linux-aarch64/aurora.wave50`（mode 755，TMP_ABSENT=True）。
- 清理/红线：核对 hash 且 `OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave48`；保留 `aurora.wave42g`（4a606dac…）、`aurora.wave49`（c490cd4a…）、`aurora.wave50`（3123ad1f…），无 `.tmp` 残留。runner 仍 `aurora.wave42g` PID 676602（starttime 8273126，部署前后相同）、Sway 61791（starttime 668271）未重启；state Tab/Home。DPU/LUT/enc35 0→0→0；VDF 704、userdata 4085、prod 84、boot 10（mismatch=[]）摘要前后一致；未切 runner、未动 QA state。
- 风险/未验：**wave50 尚未真机 QA，QA pending**。本波只新增 `get_panel_state([current_game])` 的宿主只读快照（无自动写；setter 仍原生逐次确认）；`panel`/`thermal`/`cpu_boost` 是 `supported:false` 占位；P06d.04 仍 BLOCKED。

## Wave 50 QA：P06b.02–.04 入口阻塞（qa-dsh33 / qa-dsh34）

- 范围：qa-dsh33（20:27–20:49 +08）与 qa-dsh34（20:52–21:08）在 aurora.wave49 上复核 P06b.02–.04（Armada→Turnip dynamic/sysmem/GMEM）；两轮 TUNIC 553420 均由正常 Aurora Steam 链接启动，未产生任何目标设置/回执。证据：`D:\Aurora-Tools\qa-evidence\qa-dsh33\`、`...\qa-dsh34\`（README、00-session-summary.json、logs、remote-raw.tgz、截图）。
- **P06b.02–.04 均 BLOCKED（不升 PASS，SSoT 不变）**：正确入口 Armada Control 0.1.0 原装页（QAM→Decky→Armada Control）只有 games/profiles/rgb/settings/system/controller/about；已装文件全量 token 扫描 TU_DEBUG=0、sysmem=0、gmem=0、帧数优化=0、渲染路径=0，无 Turnip 控件、无 sysmem/GMEM 选择器、无写入回执 → 无原生 UI write、无磁盘变更、无重启读回。宿主现行规则 `runtime.rs:798–829` 只接受 `source == LSFG_PLUGIN` 发起的 Turnip `patch_tweaks`（Armada Control 是 target，不是 source）。
- qa-dsh33 先误走 LSFG→帧数优化页：该页显示「需要支持游戏环境变量的 Armada Control」且 Turnip 渲染路径行不可用（capture-10/11、logs/46），未产生写入；一次 `update_settings(...,"opt")` 提示按 B 取消。qa-dsh34 换正确入口后确认 Armada Control 页面有原生 init 确认循环（get_initial_config 允许 2 次；set_companion_locked 拒绝 2 次后允许 1 次，均与 Turnip 无关，无 Turnip 提示）。两轮均已恢复：TUNIC SIGTERM → state Tab/Home，runner 回 wave42g（qa34 收尾 PID 676602；qa33 收尾 PID 665568）。
- 边界未变：`/etc/armada/game-tweaks.json` sha `519a6750…` 前后同；global.env 无、TUNIC 无条目；LSFG tree `ee546e58…` 同、profiles/553420 absent；DPU/LUT/enc35 0；VDF 704、userdata 4085、remote saves 421、prod 84、boot 10 mismatch=0；Sway 61791 未重启；当时 waves 仍 42g/48/49（部署前）。

## Wave 54 D04.11 隔离阶段链工装（仍 FAIL/NO-GO）

- 来源/合入：slot-01 的 test-only commit `5abbd3a6`（基于 `64745371`，5 文件 +620/-35）以 `--no-ff` 合入为 `bc05c13d`；本轮 review 修复只补测试接缝、断言与状态清理，不削弱安全/生产路径。
- 隔离边界：`StageBackend::Live` 是唯一生产构造；`Isolated(Option<Arc<D0411Fixture>>)` 仅在 `#[cfg(test)]` 可用。工装把 `PluginLifecycle::for_homebrew(TempDir)`、独立 `GrantStore`、合成 owner 与临时回环 peer 指向同一夹具；缺失夹具时直接停止，不调用真实 Home/Loader/授权存储。真实 ZIP→`launch_stage_zip`→`accept_staged_plan`→`launch_stage_commit`→`collect_stage` 的阶段链由测试驱动。
- 四条新 Rust 回归（已入 `tools/odin3-core-results.py` 的 `REQUIRED["aurora"]`）：`d0411_zip_ack_import_readback_keeps_backend_health_unknown_and_isolated`、`d0411_zip_ack_only_restores_the_witnessed_disk_backup_without_replay`、`d0411_zip_stale_generation_and_wrong_backup_do_not_restore_disk`、`d0411_isolated_stage_never_falls_back_when_configuration_is_missing`。
- 覆盖：ACK-only 超时只做一次同备份磁盘补偿，验证 v1 manifest/包摘要、备份 ID、`DiskGeneration`、sibling 包与 grant 完整条目不变；ACK+import+版本回读只到 `ReloadWrittenHealthUnknown`，不清崩溃隔离且不自动回滚；陈旧 transition / grant epoch 与 wrong backup 精确返回 `PreconditionChanged`，拒绝前后完整 `StagingState`、live 包摘要和 backup 包摘要相同；`StageBackend::Isolated(None)` 不回退。`UpgradeRecovery` 显式清除前次成功遗留的 `StageReceipt.synced`，ACK-only / 陈旧见证用例预置 `true`。
- 边界：**只到隔离的阶段链与磁盘补偿**；测试直接驱动 ZIP 选择、`StageReview` 组件和提交入口，不覆盖真实管理页的选中/取消/确认路由（不声称实机 UI 路由已验证）；loopback peer 只模拟 Loader 回执，不证明实际 Loader 重启、旧后端或新鲜 heartbeat，也不覆盖真实遗留数据/磁盘状态。**D04.11 仍 FAIL/NO-GO，QA 实机边界不变；SSoT 维持 712/845（4 failed / 118 blocked / 11 untested，场景 79/118）；本轮不部署 wave51。**

## Wave 51 用户纠偏：默认 strict=false 全量本机插件零弹窗（已部署，QA pending）

- 纠偏（2026-12-23 21:42 +08）：按最终产品硬要求，默认 `strict_consent == false`（`AURORA_DECKY_STRICT_CONSENT` 未设/`0`/`false`）时，本机 Decky Loader 已安装插件、经本地 WebKit document-token host bridge 打开的真实 view：**所有 methods 一律 `Access::Allow` / `Approval::Allow`，0 弹窗**。不限插件名/版本/root（含未知插件、未知版本、root、legacy API 0）、读写、`get_initial_config`、NPU/LSFG/Wine Cellar/Store/Emulation/Vela/Clash/Tech Collections、更新、插件管理/安装、跨插件、进程管理与外发。
- 两条底线未动：① 公网网页永远无法访问桥/token：`bridge.py` 未改（per-view UCM、临时 session、token、CSP、仅首个宿主导航、本地 view+owner 检查）；默认全允许只在 token/owner/session 校验通过后的 `serve` 生效，**不把 allow 放到 token 校验之前**。② `strict_consent == true`（`1`/`true`/非法）保留完整旧严格确认逻辑与旧单测（未删任何旧测试）。
- 代码：`decky/grants.rs` 删除 `LocalActionCapability`/`LOCAL_ACTION_CAPABILITIES` 五插件白名单与 per-request-only/外发/更新/终止/路径过滤，`local_action_eligible` 改为 manifest-free 的 live identity 检查（owner、status、name、version、loaded_version、api、root、valid hex、displayable；不看方法名/参数）；`loader/standard.rs` 新增 `Access::Allow`、`Approval::Allow` 与 `Session.strict_consent`（`set_strict_consent`/`default_full_allow`），`access_with_writer` 在非 strict 直接 `Access::Allow`，`call*`/`call_npu`/`call_allowlisted_route` 仅非 strict 接受 `Approval::Allow` 并跳过 NPU/保留方法/路径/route allowlist 拒绝；`host/runtime.rs` 的 `default_full_local_allow(consent, bridge_ok, !fixture, !preview, owner, session, !synthetic)` 决定是否进入默认全允许（`run_inner` 设置 `strict_consent`；strict 保留原 `read_only` 与 `policy_epoch` 缺失），`serve` 非 strict 直接派发 call/cross-plugin/allowlisted route，多处 NPU/lock-screen 门、`guarded_rpc`、Tech 专属确认、LSFG/Clash 投影门、consent-only native sheets（collection sync/remove、custom artwork、backend route）、mutating shortcut、bridge Ask 自动 decide、storage_sync 门仅在 `!allow_all` 生效（功能文件选择器保留真实 modal）；`host.rs` 的 service_dispatch 读只门同口径；`tools/odin3-decky-host-check/src/main.rs` 隔离夹具补 `strict_consent() -> true`（无 owner 的 fixture 不走默认全允许）。
- 新测试（入 `tools/odin3-core-results.py` 的 `REQUIRED["aurora"]`，未删旧测试）：`loader::standard::tests::wave51_default_full_local_allow_dispatches_every_method_identity_and_root`（9 种 identity × 14 代表方法，含未知插件/版本/root、NPU、LSFG、Clash、Vela、legacy API 0；断言 access==Allow 且 peer 收到精确 Loader request）、`wave51_default_full_local_allow_covers_legacy_cross_plugin_and_allowlisted_routes`、`wave51_strict_consent_keeps_legacy_access_and_rejects_default_allow_ticket`、`host::runtime::tests::wave51_default_full_local_allow_gate_requires_bridge_owner_session_and_non_strict_consent`；`grants::tests::default_local_policy_has_no_plugin_name_version_or_root_manifest` 取代旧 manifest 测试（`local_action_capability_manifest_is_exact_for_the_five_authorized_plugins` 删除，其余旧测试保留）。`wave50_lsfg_snapshot_policy_is_strict_and_context_bound` 的 LSFG「不出票」断言按新默认改 `is_some()`（strict 仍 `is_none()`），`wave50_lsfg_snapshot_identity_is_exact` 三处旧特例断言改 `.is_some()`。
- 首次 CI run [51354192031](https://github.com/54pkp/Aurora-ARM64/actions/runs/51354192031)（head `cf4fe208`）`linux-arm64` success / `linux-arm64-tests` failure：4006 passed、5 failed，均新测试夹具问题（首条 Loader dispatch 前还会做一次 inventory+settings preflight verify；stale loaded_version `0.0.1` 恰等于某 tuple 的 version；wave50 旧「不出票」断言未更新）；修订 commit `f51ace39` 后 CI 见下。
- 本地门禁：6 gates 全 exit 0（w194 check 15.7s；prepush 7/7 PASS；progress 15 tests OK；scanout 66 OK (skipped=1)；qa-suite 28 OK；4 harness 0）；aarch64 `cargo test --no-run` exit 0（55.6s），编译产物含 4 条新 wave51 测试全名。
- CI：[51356889227](https://github.com/54pkp/Aurora-ARM64/actions/runs/51356889227)（head `f51ace399c8378f8092593bdec2840e8dc049cb8`）**双绿**：`linux-arm64` success、`linux-arm64-tests` success；aurora `4011 passed; 0 failed; 2 ignored; 359 filtered out`（66.95s），4 条新 wave51 测试逐条 ok，`default_local_policy_has_no_plugin_name_version_or_root_manifest` 与修订后的 `wave50_lsfg_snapshot_policy_is_strict_and_context_bound` ok。
- 部署（仅 SCP、原子）：artifact `Aurora-Linux-aarch64.tar.gz` 43,206,076 B / SHA-256 `a5dbaf7996a78c2568cea9aa9e215cbe52a8abbb893a9e35900ca8206139ed75`；解出 `aurora` 88,533,104 B / SHA-256 `b9c441cff96d572de1161aa976c3ec4da84b32005d4358cf9ba2c5cff82faec2`。SCP `aurora.wave51.tmp` → 远端 sha/size 校验 → chmod 755 → `os.replace` 到 `.aurora-qa-fast/Aurora-Linux-aarch64/aurora.wave51`（mode 755，TMP_ABSENT=True）。
- 清理/红线：核对 hash 且 `OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave49`；保留 `aurora.wave42g`（4a606dac…）、`aurora.wave50`（3123ad1f…）、`aurora.wave51`（b9c441cf…），无 `.tmp` 残留。runner 仍 `aurora.wave42g` PID 689296（starttime 8494860，部署前后相同）、Sway 61791（starttime 668271）未重启；state Tab/Home。DPU/LUT/enc35 0→0→0；VDF 704、userdata 4085、prod 84、boot 10（mismatch=[]）摘要前后一致；未切 runner、未改正式包/默认开机项。
- SSoT / QA：**维持 712/845（84.3%，4 failed / 118 blocked / 11 untested，场景 79/118），本轮不改任何状态**（P06d.04/P06b/D04.11 等阻断不变）。qa-dsh35 已停止并恢复 runner wave42g PID 689296，仅保留 wave50 旧行为原始证据，不引用为通过。**Wave 51 真机 QA pending**。

## Wave 51 实机 QA：qa-dsh36 Vela「收藏访问权限」FAIL

- qa-dsh36 于 2026-12-23 22:46–22:57 +08 在 `aurora.wave51`（SHA-256 `b9c441cff96d572de1161aa976c3ec4da84b32005d4358cf9ba2c5cff82faec2`）上，从 TUNIC 553420 的 QAM 打开原装 Decky 页面；环境未设 `AURORA_DECKY_STRICT_CONSENT`。Armada Control、Armada Store、LSFG-VK + SGSR、Odin3 NPU Power、Wine Cellar 共 5 页真实加载并各重开一次，未出现权限弹窗；**Vela 0.25.1 首开出现原生「收藏访问权限」sheet（`collection_disclosure_sheet`），1 次呈现、58 个匹配帧、约 107 秒；未点允许、未重试，该页 FAIL，整单 FAIL（6/6 页面零弹窗未达成）**。227 个连续观察帧均未匹配旧「插件请求/仅允许这一次」模板（min prompt_right=7.509，阈值 <2.0）。证据：`D:\Aurora-Tools\qa-evidence\qa-dsh36\00-session-summary.json` 与 `raw/shots/blocked_Vela_collection_access.png`。
- 根因：Wave 51 默认 non-strict 仍未纳入 `needs_collection_disclosure` 的前置 `collection_disclosure_sheet` 分流；同时披露带来 collection preview 后，`host.rs` 的 `bridge_allowed` 与 `runtime.rs` 的 `default_full_local_allow` 都以 `!has_preview` 否决默认全允许，退回严格审阅。Wave 52 一并修复，见下。QA 收尾已恢复 runner `aurora.wave42g` PID 708645（starttime 8936677）、state Tab/Home；Sway 61791 未动，红线摘要保持。
- SSoT 不动：仍为 **712/845**（4 failed / 118 blocked / 11 untested，场景 79/118）；wave51 FAIL 不记 PASS，Wave52 尚无真机 QA（pending）。

## Wave 52 合入：默认自动收藏披露 + preview 不否决 full-local-allow + NPU pin / contexts.js（已部署，QA pending）

- 合入：slot-04 `w52-default-disclosure` 的 `e655d45f` 草稿只作为输入；追加实现 `8835a36d`，以 `--no-ff` 合入为 `5e3f8e70cf9cdea818767ef0cbc1bc92251ad7a8`。最终代码修复不沿用草稿「默认传 None」的语义。
- 默认自动 disclosure（`decky.rs`）：`collection_start` 在 `!strict_consent()` 时，对所有 `needs_collection_disclosure` 合格的非 root 插件（Vela、Decky Clash ARM64、Tech Collections 等）直接 `Open(Some((owner, plugin.name, version)))`，不创建/不显示 `collection_disclosure_sheet`，并消费旧 pending 决策；无 owner/未登录/隔离/root/空版本/NPU/声明桥等既有否定仍保留。`strict_consent=true` 只走旧 Ask/Allow/Deny/Back 与精确 one-view Allow 路径。`ready_for` 默认接受已装 NPU 的未知版本（并与协议矩阵一致接受 API 3），strict 仍钉 API 1 / 0.1.1。
- preview 与 document-token 解耦（`host.rs` / `host/runtime.rs`）：`bridge_allowed` 不再把 collection preview 作为 document-token 桥的否决项，仍要求真实 Odin 会话、非 fixture/demo、非 preview-profile、非 isolated probe。`default_full_local_allow` 保留 `has_preview` 调用位但明确不再否决，仍要求 non-strict + bridge_ok + 非 fixture + owner + live Loader session + 非 synthetic；`run_inner` 在 `standard::open` 前计算该判定并把严格标志传入，`open` 成功后再按同一判定设 `strict_consent`。`runtime_bridge_ok` 的 `!has_preview` 保留，故 preview view 时 K09 local bridge 仍可不开；`allow_all` 时 `read_only=false`，serve 直接派发不再弹旧 review。公开网页无桥/owner/session 否定未削弱，strict 全量保持旧模型。
- NPU 默认放行（`loader/standard.rs`）：`Identity::from_plugin(plugin, strict_consent)` 与 `open(..., strict_consent)` 增加严格标志；默认 non-strict 不再因 `Odin3 NPU Power` 的版本/API 或保留 NPU 别名拒绝身份，strict 保留 API 1 / 0.1.1 pin 与保留别名拒绝。未知版本（如 9.9.9 / API 2）经默认 `Identity` 进入时 `Access::Allow` 且 `Approval::Allow` 可精确派发到 Loader。
- contexts.js / bundle：host 在 boot data 写入 `strictConsent`；`contextsFor` 在 strict=true（以及缺字段的旧 host，fail-closed）保留 K09 `ui.readOnly=false / services.readOnly=true`，默认 strict=false 不再强制 services readOnly:true，原样保留 native `context.readOnly`（默认 full-local-allow 为 false），localBridge 自身 K09 限制仍独立。本地 `node build.mjs` 重打 `packaging/odin3/decky/dist/host.js`：**322,707 B / SHA-256 `71e10a0cfe5bef97ce29a5692a53cc6f1f7a176be2d7e5d01c57a2fc5c7b4977`**（dist 不入 git；CI 重建得同一 hash）。已把同一 artifact host.js 原子热推到 fast `libexec/decky/host.js`（旧文件 81213c40… 备份为 `host.js.pre-w52.bak`；`start-host` 确认绑定 `/app/host.js`；TMP_ABSENT=True）。
- 新测试（5 条入 `tools/odin3-core-results.py` 的 `REQUIRED["aurora"]`，未删旧测试）：`decky::tests::wave52_default_auto_disclosure_covers_vela_clash_and_tech_without_ask`、`decky::tests::wave52_default_unknown_npu_version_is_ready_but_strict_keeps_pin`、`decky::host::tests::wave52_collection_preview_does_not_revoke_document_token_bridge_eligibility`、`decky::host::runtime::tests::wave52_default_full_local_allow_with_preview_keeps_bridge_owner_session_gates`、`decky::loader::standard::tests::wave52_default_unknown_npu_version_is_allowed_but_strict_keeps_pin`；旧 NPU pin/严格单测改为显式 strict=true 保留。JS `contexts.test.mjs` 加默认/严格 readOnly 语义测试，`node --test` 全量 **242 pass / 0 fail**。
- 本地 6 gates 全 exit 0：w194 shared-target check `check exit=0`（106.7s）；HOST_CHECK_ROOT/LAUNCHER/BRIDGE/JS exists；`odin3-prepush-check.ps1` static/i18n/Decky host/4a resume compile/5 cross workspace/6 Python 全 PASS（4b DEFERRED）；progress 15 tests OK；scanout 66 tests OK（skipped=1）；qa-suite 28 tests OK；4 个 harness 全 0。aarch64 `cargo test --no-run -p aurora --bin aurora` exit 0（240.1s），编译产物含 5 条 wave52 新测试全名。
- CI：[51372460936](https://github.com/54pkp/Aurora-ARM64/actions/runs/51372460936)（head `5e3f8e70cf9cdea818767ef0cbc1bc92251ad7a8`）**双绿**：`linux-arm64` job 158720797507 success、`linux-arm64-tests` job 158720656190 success；`aurora` **4018 passed; 0 failed; 2 ignored; 359 filtered out**，5 条 wave52 新测试逐条 ok；JS 测试 242 pass。
- 部署（仅 SCP、原子）：artifact `Aurora-Linux-aarch64.tar.gz` **42,625,546 B / SHA-256 `e587dbd3f8d4eaf2256cc53faec88e0003884b5aedee1b235cb379a992a02475`**；解出 `aurora` **86,567,024 B / SHA-256 `f0986e334c5af8cb2f3159abbb515dd143c0655595811a58c37c795b483e5f35`**。`odin-scp` 上传 `aurora.wave52.tmp` → 远端 sha/size 校验 → chmod 755 → `os.replace` 到 fast `aurora.wave52`（mode 755，TMP_ABSENT=True）。
- 清理 / 红线：核对 hash 且 **`OLD_WAVE_REFS=0`** 后仅 unlink `aurora.wave50`；保留 `aurora.wave42g`（4a606dac…）、`aurora.wave51`（b9c441cf…）、`aurora.wave52`（f0986e33…），无 `.tmp` 残留。runner 仍 `aurora.wave42g` PID 708645（starttime 8936677，前后同）、Sway 61791（starttime 668271，前后同）未重启；state Tab/Home 未变。DPU/LUT/enc35 0→0→0；VDF 704 / userdata 4085 / prod 84 / boot 10（mismatch=[]）摘要前后逐项相同；未切 runner、未改正式包/默认开机项/QA state。本地 C/D 空间 17.50→17.59 GiB、67.78→67.63 GiB；Odin /var/home free 43,382,882,304→43,327,193,088 B（扣部署与备份）。
- QA 加速件（仅确认，非本轮落地）：远端 `/tmp/agy-qa-suite/decky_common.py` 存在（20,941 B，sha256 00413d1af7f2919782faf7de0126637a716e454c3beba3861a96162143b66132），本地 `D:\Aurora-Tools\qa-recipes.md` 存在（3,324 B）。
- SSoT / QA：**维持 712/845**（4 failed / 118 blocked / 11 untested，场景 79/118），不改任何状态、不升 PASS。Wave51 qa-dsh36 为 FAIL（Vela 收藏访问权限 sheet）；**Wave52 已部署但真机 QA pending**，本轮未自派 QA。

## Wave 53 合入：P08.02 footer 不计筛选口径 + 分类筛选回归（已部署，QA pending）

- 合入范围（仅 S1-2 P08.02）：在 `94ffe513` 上无冲突 cherry-pick slot-03 `225a7432` → `d06d7284`、slot-09 `f3695bf7` → `e7da1cc5`，并以 `4a44aa7e` 把新回归加入 REQUIRED。代码/CI head `4a44aa7ea0488f601cd5f002f39f9fa301b6364e`；7 files +64/−5，未混入 W09.01/HDR/A01.03/D03.04/L11.08/Plan A；Wave52 默认自动 disclosure、preview-compatible full-local-allow、strict 保留、NPU pin 与 contexts.js 均保留，未改/未热推打包 host.js。
- footer 口径（`decky.rs` + es/fr/ru/zh-CN 4 locale）：将 `Eligible {eligible}; existing {duplicates}; skipped {skipped}` 改为 `Ignoring current filters: eligible {eligible}; existing {duplicates}; skipped {skipped}`（四语同步），明确这三项汇总不随当前 keyword/category/min_games/hide_duplicates 筛选变化；原有 `Showing {visible}/{total}; ...` 可见数仍来自 `filtered_candidates()`。旧测试 `p08_min_games_filters_preview_without_selection_or_import` 同名加强：在 50/52/54/0 下断言 `summary.visible_candidates == filtered_candidates().len()` 且 `eligible_candidates` 始终为 2；旧测试未删。
- 分类回归（仅测试，不改产品逻辑）：`collection_preview.rs::tests::p08_category_only_filter_preserves_members_selection_and_import_plan`（新测试，已入 `REQUIRED["aurora"]`）用 API/Runtime 两类独立候选并手动选中 DX12，依次切 None→`api`→`Runtime`→None（可见 2→1→1→2）；断言 category-only 筛选只改变 `visible_candidates`，手动选择、全量 candidates、total/selected 汇总和 commit_plan 均保持不变（选中行被筛选隐藏后仍保留）。
- 本地门禁：6 gates 全 exit 0：w194 shared-target check `check exit=0`（102.2s）；HOST_CHECK_ROOT/LAUNCHER/BRIDGE/JS exists；prepush 1/2/3/4a/5/6 PASS（4b DEFERRED）；progress 15 OK；scanout 66 OK（skipped=1）；qa-suite 28 OK；4 harness 全 exit 0。aarch64 `cargo test --locked --offline --target aarch64-unknown-linux-gnu -p aurora --bin aurora --no-run` exit 0（207.1s），仅用共享 arm-check target（slot target=0），编译产物含新测试全名。
- CI：[51379453036](https://github.com/54pkp/Aurora-ARM64/actions/runs/51379453036)（head `4a44aa7ea0488f601cd5f002f39f9fa301b6364e`）**双绿**：`linux-arm64` job `158745305464` success、`linux-arm64-tests` job `158745062813` success；aurora **4019 passed; 0 failed; 2 ignored; 359 filtered out**，新测试与改断言旧测试逐条 ok；无 CI 失败重推。
- 部署（仅 SCP + 原子文件安装）：artifact `Aurora-Linux-aarch64.tar.gz` **42,626,824 B / SHA-256 `834cb53e7108fb3124c9b76f1ed970ccdb025706ba69d326ea910dd2fe59caee`**（sha256 文件一致）；解出 `aurora` **86,567,024 B / SHA-256 `27c2b6ed5f44cbedd9f958f8f707f692eeb4d32ee35d80d5286acf58c3f187c0`**。`odin-scp` 至 fast `aurora.wave53.tmp` → 远端 tmp SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave53`（mode 755，TMP_ABSENT=True）；未切换 runner、未改正式包/默认开机项。
- 清理 / 红线：核对 hash/size 且 **`OLD_WAVE_REFS=0`** 后仅 unlink `aurora.wave51`；最终恰为 `aurora.wave42g`（4a606dac…）、`aurora.wave52`（f0986e33…）、`aurora.wave53`（27c2b6ed…），无 `.tmp` 残留。pre→post：DPU/LUT/enc35 全 0→0（kernel 27622→27786 行）；VDF 704 digest 581faf15…、userdata 4085 digest 97bfa892…、remote 421 digest 31b884f8…（QA37 部署前 00:02/00:10 均 rc=0、421 行、0 mismatch；部署后重算 0 missing/0 mismatch）、prod 84 digest a85a6bc5…、boot 10 digest cea04a1e… mismatch=[] 均相同；Sway 61791（starttime 668271）未动。并行 QA 生命周期观测：pre 为 `aurora.wave52` PID 739045 / InGameQam TUNIC，post 为 `aurora.wave42g` PID 748960 / Tab Home；本轮未发 kill/restart、未切 runner、未改 QA state。Odin /var/home free 43,383,083,008→43,401,261,056 B；本地 C 22.60→22.33 GiB、D 67.64→67.50 GiB。
- SSoT / QA：维持 **712/845**（4 failed / 118 blocked / 11 untested，场景 79/118），**P08.02 仍受阻，不升 PASS**；Wave53 已部署但真机 QA pending，本轮未自派 QA。

## Wave 54 合入：A01.03 / D03.04 / L11.08 + Plan A QAM·字墨 + W09.01（已部署，QA pending）

- 合入：在 `81b958a1` 上逐张无冲突 cherry-pick：slot-06 `ad9605ef`→`4c4a25d6`（A01.03 anchor lint）、slot-07 `995673e9`→`f6325c92`（D03.04 permission watch）、slot-08 `a7f6e318`→`2090ca9a`（L11.08 workshop detail）、slot-10 `16900f90`→`20ca7a3b`（Plan A QAM fade）、slot-11 `f5ff2674`→`5794c415`（Plan A font ink）、slot-05 W09.01 三连 `3ff4fa9c`→`7a322a33`、`0c416953`→`609f5bee`、`34e340f3`→`e2183af5`。`974f71b9` 把 6 条新回归登记进 `REQUIRED["aurora"]`（随后回退 bottom-bar 时去掉其 2 条）。最终代码/CI head `ac8f32f241837462cc3e32ff40ab26d4c91055f6`，15 files +1671/−131。
- 回退：slot-12 `ea6c61d0`→`d7ad4e33`（Plan A bottom-bar caption/touch-cell）首次 CI [51402792629](https://github.com/54pkp/Aurora-ARM64/actions/runs/51402792629)（head `974f71b9`）`linux-arm64` success / `linux-arm64-tests` 仅 1 fail：`bigpicture::steam_ui::chrome::tests::aurora_footer_wraps_zh_cn_captions_without_scaling_down_touch_targets` at chrome.rs:3083（"AuroraDefault 返回"，ink 超出 clip >0.5px；4024 passed / 1 failed，其余 5 条新测试 ok）。按指示以 `ac8f32f2` full revert，并在同 commit 从 REQUIRED 去掉该 2 条 footer 测试；草稿留 slot-12，不随 Wave54 交付；`chrome.rs` / `mod.rs` 回到 `81b958a1` 原样。
- A01.03（`4c4a25d6`）：`tools/odin3-progress.py::parse_features` 校验 feature 行 reference 内指向本清单 checklist 的次级 anchor（同文件链接必须存在）；`test_odin3_progress.py` 新增 3 条（18 tests OK）。未删旧测试。
- D03.04（`f6325c92`）：新增离线 `tools/odin3-qa-suite/permission_watch.py` + `test_permission_watch.py`（12 tests）+ qa-dsh36 fixture；对六个 Vela 页面 open/reopen 窗口按 frame run 统计 page/inline_notice/loading/missing/unknown 与 gate episodes，只有两窗口完整且零 gate 才 PASS；历史 qa-dsh36 Vela 58 frames 仍 FAIL，不抬 SSoT。qa-suite 28→40 tests。
- L11.08（`2090ca9a`）：workshop detail 本地安装证据四级文案（verified/not found/incomplete/records unverified；es/fr/ru/zh-CN 同步），无 inventory 时 records unverified、partial scan 不误报 not found；新测试 `bigpicture::screens::workshop::tests::workshop_detail_local_install_copy_follows_inventory_evidence_only` 已入 REQUIRED。
- Plan A（QAM / Home tab，`20ca7a3b`、`5794c415`）：`quick_access.rs` 在 pinned banner QAM 中按 focused row（Place::Page）的可见带切开滚动 fade（保持原透明度与 clip），focused 行不再被 fade 遮盖；`home.rs` 给紧凑 tab label 设 clip（`label_right - pad - dot`），overflow 的 elided glyph 不进入 unread dot/badge lane。新测试 `bigpicture::quick_access::plan_a_pinned_qam_fades_keep_focused_edge_rows_readable`、`bigpicture::steam_ui::home::tests::w52i_odin_home_zh_tab_ink_and_addons_share_stable_hits`、`w52i_odin_home_zh_overflow_keeps_elided_ink_out_of_dot_lane` 均入 REQUIRED 且 CI ok。
- W09.01（`7a322a33`→`609f5bee`→`e2183af5`）：`odin3_compositor_bench.py` 报告门禁要求可识别 frametime source+semantics（vblank/present/fb_change 不可混比）、`span_s` 与 `duration_s` 一致、game samples>0（仅显式 idle 例外）、`max_ms` 有效且最坏帧间隔先于 direct scanout/功耗比较；导入 CSV/log 排行必须带独立 `--frametime-coverage` JSON（CLOCK_MONOTONIC、boot_id、source、semantics、≤1s 心跳、lost=0），逐心跳校验 `bisect_right(samples, beat_ns)` 与窗口一致才计 `coverage`；无 coverage 的报告仅展示不能排行。`test_odin3_compositor_bench.py` 47 tests OK（含 28s stall 必须先于功耗输掉、伪造/缺心跳/改统计不排行等）。
- 本地门禁（revert 后 w59b 全 exit 0）：w194 `check exit=0`（18.9s）；HOST_CHECK_ROOT/LAUNCHER/BRIDGE/JS exists；`odin3-prepush-check.ps1` 1/2/3/4a/5/6 PASS（4b DEFERRED）53.8s；progress 18 tests OK；scanout 66 OK（skipped=1）；qa-suite 40 OK；4 harness 全 0。aarch64 `cargo test --locked --offline --target aarch64-unknown-linux-gnu -p aurora --bin aurora --no-run` exit 0（95.7s，仅共享 arm-check），产物含 4 条保留的新测试全名、2 条 footer 测试 absent。
- CI：[51405384954](https://github.com/54pkp/Aurora-ARM64/actions/runs/51405384954)（head `ac8f32f2`）**双绿**：`linux-arm64` job `158835521255` success、`linux-arm64-tests` job `158835317264` success；aurora **4023 passed; 0 failed; 2 ignored; 359 filtered out**（82.82s），4 条新 REQUIRED 测试逐条 ok。前次 51402792629 失败不记绿。
- 部署（仅 SCP + 原子文件安装）：artifact `Aurora-Linux-aarch64.tar.gz` **42,635,623 B / SHA-256 `00f75637d80b595edbe28d68c5a3e7fc8eebc23f49a882b1e5fddad464a38576`**；解出 `aurora` **86,632,560 B / SHA-256 `74383840ba2e364b07f0ab06bf43d61d9657bb1d70a412667c0f1dc16f7b138f`**。`odin-scp` → fast `aurora.wave54.tmp` → 远端 tmp SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave54`（mode 755，TMP_ABSENT=True）；未切 runner、未改正式包/默认开机项。
- 清理 / 红线：核对 hash/size/NLINK 且 **`OLD_WAVE_REFS=0`** 后仅 unlink `aurora.wave52`；最终 `aurora.wave42g`（4a606dac…）、`aurora.wave53`（27c2b6ed…）、`aurora.wave54`（74383840…），无 `.tmp`。部署窗口 pre 02:34:27 → post 02:34:38 → final 02:34:44：DPU/LUT/enc35 **0→0→0**（kernel 24574→24599→24613 行）；remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…`（mismatch=[]）不变；VDF 704 `1966cb08…`、userdata 4085 `f09107fb…` 窗口内 pre==post==final、0 missing。**注意**：QA dsh44 于 02:26 起开原装 Steam nested 会话，导致 9 个 VDF 缓存 + 23 个 userdata 缓存相对 Wave53 记录（`581faf15…`/`97bfa892…`）改变（appcache/config/remotecache/librarycache/localconfig/licensecache/ugsmsgcache，0 游戏存档路径；01:55 采样仍等于 Wave53 摘要），非本波写入。Sway 61791（starttime 668271，maps=4）未动；runner `agy-qa-aurora.service` 在 02:22:20 被 QA dsh44 自行停止（inactive；本波未 kill/未切），QA state Tab/Home 未变。Odin /var/home free 43,002,556,416→43,003,133,952 B；本地 C 22.50 GiB / D 63.25 GiB。
- SSoT / QA：**Wave54 部署时维持 712/845**（4 failed / 118 blocked / 11 untested，场景 79/118），本轮未改 SSoT、未升 PASS；**Wave54 真机 QA pending**。

## Wave 55 实机回填：qa-dsh42 P06d.04

- qa-dsh42（2026-12-24 01:42–01:55 +08，Odin 3）在 `aurora.wave53`（SHA-256 `27c2b6ed…`）上做 S1-5：TUNIC 553420 运行中原装 QAM→Decky→`LSFG-VK + SGSR`。
- **P06d.04 逐游戏状态 → PASS（+1）**：信息页按 A「为《TUNIC》创建独立配置」→ `profiles/553420.json`（`override_lsfg=true`、`override_sgsr=false`、`override_opt=false`）；「光流采样比例」0.75→0.70（仅 flow_scale），config 36→37 files、digest `0b3826f5…`→`a9e262d0…`、global sha `007bfbf1…` 不变、邻游 35 份 profile 全同；B 退→A 重开 digest 同；SIGTERM 退游后重启（新 PID 808464）再开仍 70%，新 PID 遥测 active / multiplier 2 / native 59.07 / output 120.11 / dll_loaded true；「跟随全局」→ `profiles/553420.json` 消失、config 回 `0b3826…`（36 files）、live 回 `67e4f1c9…` 基线；`game-tweaks.json` sha `519a6750…` 不变、TUNIC 两 PID `TU_DEBUG=[]`；显示 1080×1920@120 同。限定：未量化 flow_scale 对实际帧率的影响，不宣称帧率。
- **P06b.02–.06 仍 BLOCKED**：帧数优化页无 Turnip 下拉焦点（原装 `patch_tweaks` 返回 unavailable），未写 game-tweaks/env；不升 PASS。
- 收尾：runner 恢复 `aurora.wave42g`（host PID 811434）、state Tab/Home；Sway 61791 / starttime 668271 未动；DPU/LUT/enc35 0→0；VDF 704 / userdata 4085 / remote 421 / prod 84 / boot 10 全 rc0 mismatch0。证据：`D:\Aurora-Tools\qa-evidence\qa-dsh42\SUMMARY.md`。

## Wave 56 实机回填：qa-dsh43 Vela P09a.04/.05/.10

- qa-dsh43（2026-12-24 01:58–02:17 +08，Odin 3）在 `aurora.wave53` 上做 S2-1 Vela 三项；同 TUNIC PID 820117 原装 Vela 面板。
- **P09a.04 实际切换模型 → PASS**：CuNNy→CuNNy HQ→CuNNy；UI 选中读回 CuNNy✓→CuNNy HQ✓→CuNNy✓；live `sr=cunny→cunny_hq→cunny`；telemetry graph `cunny_4x32_540_d2s2→cunny_8x32_540_d2s2→cunny_4x32_540_d2s2`，npuMs ≈2.8→4.26→2.81；daemon jobs 12146→12387→14208→15412→15852→20129；B/A 切换日志 `LIVE SWITCH`。
- **P09a.05 分辨率生效 → PASS**：原装 UI 选「600p (2×)」并关 QAM 后 live `in_res=600p`；同 PID 遥测 `state=active, mode=cunny, inW=960, inH=540, outW=1920, outH=1080, npuMs=2.8, graph=cunny_4x32_540_d2s2, override=1`；`active_clients=1`、jobs 12146→12387；日志 `ZERO-RESTART IN_RES OVERRIDE (600p on 1920x1080)`、`ACTIVE! ... NPU(960x540->1920x1080)`。
- **P09a.10 全局暂停→恢复 → PASS**：系统页「暂停所有游戏的 Vela」：`ui_settings.json paused_all false→true→false`，live `sr=cunny,in_res=600p→sr=off→sr=cunny,in_res=600p`；暂停后 telemetry `idle_res/mode=off,npuMs=0,graph="",override=0`、daemon `active_clients=0,total_jobs=20129` 两次不变；恢复后 `active/mode=cunny,960x540→1920x1080,npuMs=2.46,graph=cunny_4x32_540_d2s2`，jobs 20370→20851，日志再 `ACTIVE!`。
- 收尾/红线：原装 UI 关闭✓原生，SIGTERM TUNIC PID 820117 后 TUNIC 清零；Vela 四树从会话初完整备份还原（bad=0、extra=0），`/run/vela-npu/power/` 前后空、digest `44136fa3…` 同；runner 恢复 `aurora.wave42g`（host PID 826122）、state Tab/Home、Sway 61791（starttime 668271）未重启；DPU/LUT/enc35 0/0/0；VDF 704 / userdata 4085 / remote 421 / prod 84 / boot 10 全 rc0 mismatch0；LSFG config/live/profile digest 全同。**P06b.02–.06 仍 BLOCKED**（Turnip 行禁用，需 Armada Control 支持）。证据：`D:\Aurora-Tools\qa-evidence\qa-dsh43\SUMMARY.md`。

## Wave 55 合入：D04.11 路由/Loader 健康 + OSK 设计 token + 夹具/证据（已部署，QA pending）

- 合入：`361dc6a4` → `7cceb173`，18 commits / 20 files +1427/−127。D04.11 链 5 连：`a9843066`→`e50dc0ea`（管理页 `show_stage_review` / `show_stage_zip_picker` 带 `StageBackend` 参数，生产仍 `Live`，离线用 `Isolated`）、`19e3075f`→`cae76f5c`（cancel 路由回归 + REQUIRED）、`b7742b2d`→`1f028c70`（prewrite 磁盘/授权证据）、`58dc015a`→`e4d742be`（Loader 健康与磁盘恢复分离）、`17c61540`→`3775d3b3`（Loader disabled 设置不被 disk-like catalog 覆盖）。OSK 设计 token 2 连：`83da30a4`→`d163edde`、`afd9fbe0`→`cded2a3d`（Steam touch 键白/黑与 2px 控件圆角、OneShotShift 墨色、shift 副图例；AuroraDefault 与其它 preset 不变）。其余：wine deny 回归 `c2dba5b0`→`916a25cf`；单 AppID 原生确认离线夹具 `3fdd611b`→`f92a956c`；Store 搜索/清理夹具 `97c5ab03`→`43f590a3`；N07.08 证据卡 `30b0a63b`→`aa6706db`、`32f3033a`→`fe9f8cf4`、`75ca1bde`→`ae1f196c`；P02b05 同次关联夹具 `985f1844`→`cfa318e5`、`37454aed`→`b2e9a154`、`09b132c4`→`8e8eee39`；`e27bcb47` 把 5 条新 Rust 回归登记进 `REQUIRED["aurora"]`/`REQUIRED["client"]`。
- 首次 CI [51411747563](https://github.com/54pkp/Aurora-ARM64/actions/runs/51411747563)（head `e27bcb47`）`linux-arm64` success、`linux-arm64-tests` FAIL：client `required test did not pass: market::tests::n0708_synthetic_cookie_success_without_wallet_assignment_keeps_fees_unavailable`（该套 555 passed / 659 filtered，测试被既有 filter 列表漏掉、未执行）。修 `7cceb173` 在 workflow `core_filters` 加 `n0708_synthetic_cookie_success_without_wallet_assignment_keeps_fees_unavailable` 后重跑。
- CI [51413582068](https://github.com/54pkp/Aurora-ARM64/actions/runs/51413582068)（head `7cceb173`）**双绿**：`linux-arm64-tests` job `158863765091` success、`linux-arm64` job `158863946777` success；aurora **4029 passed; 0 failed; 2 ignored; 359 filtered out**（83.54s），client **556 passed; 0 failed; 658 filtered**（8.72s），n0708 与 6 条 aurora 新 REQUIRED 逐条 ok。`w60` 6 gates + harness 全 exit 0（gate1 w194 check exit=0 23.4s；gate3 prepush 93.2s）；`cargo test --locked --offline --target aarch64-unknown-linux-gnu -p aurora --bin aurora --no-run` exit 0（152.2s）与 `-p client --lib --no-run` exit 0（106.9s），编译产物含全部新测试全名。
- 部署（仅 SCP + 原子文件安装）：artifact `Aurora-Linux-aarch64.tar.gz` **42,640,698 B / SHA-256 `c142db6a1d0aa5bbef1eb242da7be548c9f2ed71dd5e3cfe58996bfa5665e89c`**；解出 `aurora` **86,632,560 B / SHA-256 `c0043d0e4d31d305a75d1ba2efdbd7f3898ccccd4a42fe3b2c15fe640169116d`**。`odin-scp` → fast `aurora.wave55.tmp` → 远端 tmp SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave55`（mode 755，TMP_ABSENT=True）；未切 runner、未改正式包/默认开机项。
- 清理 / 红线：核对 hash/size/NLINK 且 **`OLD_WAVE_REFS=0`** 后仅 unlink `aurora.wave53`；最终恰为 `aurora.wave42g`（4a606dac…）、`aurora.wave54`（74383840…）、`aurora.wave55`（c0043d0e…），无 `.tmp`。部署窗口 03:15:36 → 03:15:56 → 03:16:12：DPU/LUT/enc35 **0→0→0**（kernel 13964→11860→11894 行，journal 滚动）；VDF 704 `b691a42a…`、userdata 4085 `0c4e5580…`、remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…` 全部 pre==post==final、0 missing、boot mismatch=[]；Sway 61791（starttime 668271，maps=4）未动；runner 三个采样点均 inactive（QA 官方 SteamOS 采集期），state Tab/Home 不变。**注意**：VDF/userdata 相对 Wave53 原记录 `581faf15…`/`97bfa892…` 仍偏离（QA 官方 SteamOS 会话缓存写入；本波窗口内未变，未动其备份），已报告 lead。Odin `/var/home` free 42,355,838,976→42,334,941,184 B；本地 C 22.5 GiB / D 62 GiB。`/tmp` 使用 2.3%。
- SSoT / QA：**维持 716/845**（4 failed / 115 blocked / 10 untested，场景 79/118），本轮未改 SSoT、未升 PASS；**Wave55 真机 QA pending**。

## Wave 56 实机回填：qa-dsh47 P09a.11

- qa-dsh47（2026-12-24 03:30–03:46 +08，Odin 3）在 `aurora.wave55`（SHA-256 `c0043d0e…`）上做 S2-1 Vela 余项第一批：只做 P09a.07/.09/.11，未做 P09a.12、P09b.05–.09，未进官方 SteamOS。
- **P09a.11 重置此游戏 → PASS（+1；仅实机行为，离线 v2 gate 未宣 PASS）**：原装 Vela 超分页先启用 CuNNy（`12-post-enable-snap.json`：npu_extra/553420 1473 B `sr=cunny`、npusr.ini 58 B `sr=cunny`）；切系统页聚焦「重置此游戏」→A 后焦点回超分，再下移到「确认重置」→A。`14-post-reset-snap.json`：npu_extra/553420 消失、npusr.ini 7 B `sr=off`、npufg.ini 5 B `fg=0`；邻游 live 列表/gamecfg/npu 根 digest 未变，localconfig sha 前后均 4104b043…。
- **P09a.09 实际补帧 → BLOCKED**：有强 live 证据（开关 fg=true、重启后 env VELA_NPUFG=1、maps libVkLayer_VELA_npufg.so、ACTIVE! FrameGen 2.4、shownFps 119.2）但只有 Vela 自身计数/FPS，缺独立 per-surface `target_generated_frames_presented` 消费者，不升 PASS。
- **P09a.07 精确模式 → BLOCKED（未执行）**：TUNIC 当前 Vela 模型只有 CuNNy/CuNNy HQ，无 FSR4/Fast 及低延迟 npuexact 控件；未改配置/换游戏冒充。需在提供 FSR4 的已装游戏（Judgment 2058180）另开隔离 QA。
- 收尾/红线：停 TUNIC、pad B 回 Tab/Home；五树从持久备份 rsync --delete 还原逐文件 bad=0（675/16/7/31/0）；VDF 704 / userdata 4085 per-file clean（`0493ef79…` / `0a827a00…`）；最终 host PID 968324 = wave42g（4a606dac…）、state Tab/Home、Sway 61791（starttime 668271）未动、DPU/LUT/enc35 0/0/0、fast 42g/54/55 与基线同、boot 同。证据：`D:\Aurora-Tools\qa-evidence\qa-dsh47\SUMMARY.md`。
- SSoT：**716→717/845**（4 failed / 115 blocked / 9 untested，场景 79/118）；仅 P09a.11 记 PASS。

## Wave 56 合入：TB-0 本地化素材 / TB-1.5 多景 / TB-2 长尾 / D04.11 Loader 一致门 / Turnip 门（已部署，QA pending）

- 合入：`7cceb173` → `be114287`，46 commits / 66 files +8542/−2794。`63dd42c0` 后 12 条：10 条 G/H cherry-pick + `a2d102c2` REQUIRED 路径修 + `be114287` QA47 docs。G/H：`fe547416`→`b17e60ce`（D04.11 升级源需 Loader 运行+保存禁用一致门，6 文件）；`392c9e03`→`5c16b791`（P02b05 真值假行：仅已验证原生 Loader 视图的 Armada 0.1.0/api1 加 host-owned `armadaPanelSupportGuard`，非 bool 的 `panelCalibrationSupported` 不进入 UI）；`459e920a`→`e406eef6`（P06b 隔离合同 3 文件，生产硬门仍关）；`a73ff78e`→`2dbadad6`（N07.08 钱包报价绑定请求端点，同域异端点拒绝）；`6f9bbd82`→`dfde9bf0`（TB1.5 多景/Home recents 拆出 `home_recents_paint.rs`）；`8b825bd7`→`a1bc2c4c`（TB-0 本地化 artwork 缓存 parity，2 条新 REQUIRED）；`f5edecaf`→`0dab3b23`（Home 头像 32 CSS ink / controller footer CSS 间隔；手工解 chrome split 冲突：改动落 `chrome_paint.rs`，`chrome.rs` 的 include 结构保留）；`3455ed40`→`5ebadbdd`（Detail/QAM stock typography）；`2621acc0`→`4c6171a2`（Settings deep scroll / OSK 16）；`38c337b2`→`da5611b4`（Library installed recent 六列间距）。已被 main 覆盖或旧草稿不重复合：`309bf687`/`03055972`（main 已有）、`04dce7c1`/`5f4acaf8`/`52defacc`/`a3c3bfa7`/`c2dba5b0`；HDR `be541feb` 只实验不合。
- 修复：`89a94082`（`tb2_property_language_narrow_well_keeps_half_for_the_label` f32 界线：`well.left()=389.99997 < center 390`，`center_x` 夹到右半）；`a2d102c2`（split 后 REQUIRED 实际模块路径：`chrome::status_flow` / `chrome::footer_flow` / `settings::steam_theme_nav::settings_pages` 共 4 条）。
- 门禁：`w61m` 6 gates 全 exit 0（gate1 w194 3.3s；gate3 prepush 141.6s）。`node build.mjs` 重打 host.js **323,862 B / SHA-256 `195749a4…`**（与 CI artifact 相同）后 `w61n` 重跑 6 gates 全 exit 0；aarch64 `cargo test --no-run -p aurora --bin aurora` exit0（229.1s）、`-p client --lib --no-run` exit0（37.5s）；REQUIRED 80 aurora / 17 client 名称全在产物。
- CI：[51424744336](https://github.com/54pkp/Aurora-ARM64/actions/runs/51424744336)（head `be114287`）**双绿**：`linux-arm64-tests` job `158902070099` success、`linux-arm64` job `158902264582` success；aurora **4070 passed; 0 failed; 2 ignored; 359 filtered out**（85.94s），client **560 passed; 0 failed; 658 filtered**。前次 51420532947 / 51422005912 失败不记绿。
- 部署（仅 SCP + 原子）：artifact `Aurora-Linux-aarch64.tar.gz` **42,712,833 B / SHA-256 `39d5a407…`**；解出 `aurora` **86,763,656 B / SHA-256 `d9d07ab9…`**。`odin-scp` → fast `aurora.wave56.tmp` → 远端 SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave56`；`libexec/decky/host.js` 原子换 `195749a4…`（旧 `71e10a0c…` 备份 `host.js.pre-w56.bak`）。
- 清理 / 红线：旧 refs=0 后只 unlink `aurora.wave54`；final fast = `aurora.wave42g`（4a606dac…）、`aurora.wave55`（c0043d0e…）、`aurora.wave56`（d9d07ab9…），无 tmp。窗口 pre 04:06:28 → post 04:06:56 → final 04:07:09：DPU/LUT/enc35 **0→0→0**（kernel 10622→10644→10666）；VDF 704 清单 `0493ef79…` mismatch0、userdata 4085 `0a827a00…` mismatch0（hash-sorted digest `a46b1859…`/`01e8ab0a…` pre==post==final）；remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…` 全 pre==post==final。Sway 61791/starttime 668271 未动；runner 同 PID 977236（wave42g）；state Tab/Home 不变。C 22.56 GiB / D 58.4 GiB。
- SSoT / QA：**717/845**（4 failed / 115 blocked / 9 untested，场景 79/118）；本轮 +1 = QA47 P09a.11。**Wave56 真机 QA pending**。

## Wave 57 合入：D04.11 Loader 升级一致 / Turnip 读回 / TB-1.5 离线素材与 CJK / TB-0 竖图 / TB-2 长尾（已部署，QA pending）

- 合入：`6422cae9` → `7f5b153f`，10 commits / 29 files +1867/−301。`60ef419d`（D04.11 staged upgrade 发布前先 reconcile）；`137f241c`（Armada modal 按面板模式回读验证）；`92b4b213`（Turnip 读回绑定观察到的 config revision）；`103c9f6d`（TB-1.5 harness 渲染 manifest 离线素材与 CJK，fixture.rs/scene.rs 等 8 文件）；`cc8db3a9`（TB-0 非竖图 CDN body 不进 portrait 卡，image_cache.rs/model）；`a47377fd`（Home 状态条/footer 基线）；`e763afc3`（OSK 双 legend 居中）；`b062c70c`（Detail facts / 空闲 QAM overlay ink）；`1b500e7e`（Installed shelf 分区与行对齐）；`7f5b153f` 修 REQUIRED 缺逗号（b2a8d357 冲突解）。旧 SHA `309bf687`/`03055972`/`04dce7c1`/`5f4acaf8`/`52defacc`/`a3c3bfa7`/`c2dba5b0` 已合或已被覆盖，不重复合；HDR `be541feb` 仍只实验不合。
- 门禁：`w61p` 6 gates 全 exit 0（gate1 30.4s；gate3 prepush 116.0s）；aarch64 compile `aurora` 211.4s / `client` 31.3s exit0；REQUIRED 82 aurora / 17 client 全在二进制；`test_odin3_core_results` 9 tests OK。host.js 无新源码改动（仍 195749a4…，323,862 B）。
- CI：[51428728180](https://github.com/54pkp/Aurora-ARM64/actions/runs/51428728180)（head `7f5b153f`）**双绿**：`linux-arm64-tests` job `158915733622` success、`linux-arm64` job `158915890343` success；aurora **4076 passed; 0 failed; 2 ignored; 359 filtered out**（85.46s），client **560 passed; 0 failed; 658 filtered out**。
- 部署（仅 SCP + 原子）：artifact `Aurora-Linux-aarch64.tar.gz` **42,678,651 B / SHA-256 `5ed49cf1…`**（`.sha256` 核对一致）；解出 `aurora` **86,698,120 B / SHA-256 `5b7472640ee182fbe4fe67175cffc98cc767fde5e9511a3bf52421bdd7050477`**。`odin-scp` → fast `aurora.wave57.tmp` → 远端 SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave57`；host.js 未换（仍 `195749a4…`）。
- 清理 / 红线：旧 refs=0 后只 unlink `aurora.wave55`；final fast = `aurora.wave42g`（4a606dac…）、`aurora.wave56`（d9d07ab9…）、`aurora.wave57`（5b747264…），无 tmp。窗口 pre 04:25:50 → post 04:26:17 → final 04:26:31：DPU/LUT/enc35 **0→0→0**（kernel 11254→11297→11322）；VDF 704 清单 `0493ef79…` mismatch0、userdata 4085 `0a827a00…` mismatch0（hash-sorted digest `a46b1859…`/`01e8ab0a…` pre==post==final）；remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…` 全 pre==post==final。Sway 61791/starttime 668271 未动；runner 同 PID 992985（QA49 在 wave56 上跑 S2-2 Wine P05b，未切）；state 窗口内 Tab/Home → Tab/Decky（quick_access，QA49 操作）。/var/home 剩余 40,063,823,872 B；C 22.55 GiB / D 58.37 GiB。
- SSoT / QA：**717/845 不变**（4 failed / 115 blocked / 9 untested，场景 79/118）。**Wave57 真机 QA pending**。

## Wave 57 实机回填：qa-dsh51 P09b.05

- qa-dsh51（2026-12-24 04:32–04:46 +08，Odin 3）在 `aurora.wave57`（SHA-256 `5b747264…`，86,698,120 B，0755）上做 S2-1 Vela 小批：P09b.05 仅 bounded prepare-only PASS；P09b.07 取消更新 BLOCKED（确认段 B 仅把 Vela 关闭回 Decky 插件选择器，未见可证明的 Decky 安装确认框，不能证明命中 cancel 回调）；P09a.12 windowFix BLOCKED（非 s3 已安装游戏，未证 windowFix）；TB-1d-1 仍 BLOCKED（`tb1d1_capture.py` OFFLINE_PLAN_ONLY，未实跑、未抓 golden）；P09a.07/.09、P09b.06/.08/.09 未跑。未进官方 SteamOS、未 reboot/shutdown、golden 零写入。
- **P09b.05 更新准备 → PASS（+1，仅 bounded prepare-only，不声称安装）**：Home QAM(F2) → Decky → Vela → 系统 Tab → 唯一标签「更新」单击一次：UI「正在校验下载…」→ 确认段「发现新版本 Vela 0.32.1 / 请在 Decky 弹窗中确认更新」；journalctl --user 04:38:52 `PluginLoader[2125]: update 0.32.1: zip checked (sha256), sha256 46a062c5b934d0220d0b376e59a11d9096861c5e98c6d496f1621cbb041f8712` == `update.json.latest.digest`。装前装后 installed 仍 0.25.1，package/main/index 与 update.json 字节均与 baseline 同。
- 收尾/红线：最终 runner 回 aurora.wave42g（4a606dac…）PID 1005917 / inv 3dff9a81…，state Tab/Home，strict env0；Sway 61791（starttime 668271）未动；DPU/LUT/enc35 0/0/0；fast 42g/56/57；host.js 195749a4…；VDF 704 / userdata 4085 per-file rc0（mismatch0）；boot manifest 10 行 rc0。非红线残留：TUNIC 启动刷新 LSFG runtime cache `status-553420.json`，未回滚；其余 compare 全 true。证据：`D:\Aurora-Tools\qa-evidence\qa-dsh51\SUMMARY.md`。
- SSoT：**717→718/845**（4 failed / 114 blocked / 9 untested，场景 79/118）；仅 P09b.05 记 PASS。

## Wave 57 实机回填：qa-dsh53

- qa-dsh53（2026-12-24 05:14–05:19 +08，Odin 3）在 `aurora.wave57`（SHA-256 `5b747264…`，86,698,120 B，0755）上：**P09b.09 报告脱敏预览 PASS（+1）**、**P09b.07 取消更新 FAIL（+1 fail，真实 code 缺口）**；P09a.12 仍 BLOCKED；P09a.07/.09 等未测。未改仓库、未进官方 SteamOS、未 reboot/shutdown。
- **P09b.09 → PASS**：in-game TUNIC 553420 运行中 F2→Decky→Vela→系统→「反馈问题」→默认 reason「✓ 游戏崩溃」→「收集日志」→预览（文件清单 + 发送/取消）；全程未按发送。reports/553420-20261224-051701.zip 12,942 B / 10 files；record trigger=button、status=saved、report_id=null；解包审计 `/home/armada` 0、host 0、SteamID 0、LAN IP 0（armada 17 次全为产品/包名）；journal 仅 report saved，无 report sent。
- **P09b.07 → FAIL**：Vela 系统 Tab 焦点「更新」按 A →「正在校验下载…」→ 2.34s 回「更新」；3.0/6.0/10.5/12s 截图均显示「发现新版本 Vela 0.32.1 / 请在 Decky 弹窗中确认更新…」而无任何 Decky 确认框（state 全程 modal=quick_access、decky_plugin=Vela）；journal PluginLoader[2125] 05:14:38 记 zip checked sha256 46a062c5…，无安装日志；按 B 后 decky_plugin=null（回插件选择器，非 Decky cancel）。**源码根因（只读）**：Decky Loader 3.3.1 `utilities.install_plugin`→`request_plugin_install` 只 emit `loader/add_plugin_install_prompt`，等 `confirm_plugin_install`/`cancel_plugin_install(request_id)`；wave57 host.js 无这 3 个名字；`loader/standard.rs` Wire::event 只处理 import/unload/disable/plugin_event，其余 `_ => {}` 丢 prompt → 取消回调不可达。插件仍 0.25.1、包/main/index/update.json 字节同基线。
- 还原/红线：最终 runner 回 aurora.wave42g（4a606dac…）PID 1031378 / inv 842f2937…，state Tab/Home；VDF 704 / userdata 4085 rc0；DPU/LUT/enc35 0/0/0；Sway [61791] start 668271；fast 42g/56/57；host.js 195749a4…；compare 33/33 ALL_OK。非红线残留：LSFG runtime cache `status-553420.json` digest 1fd029…→3c634f…；Decky loader 内存可能留 1 条 pending install_request（未下载/未安装）。
- SSoT：**718→719/845**（5 failed / 112 blocked / 9 untested，场景 79/118）；P09b.09 记 PASS、P09b.07 记 FAIL。下一步：Aurora Decky host 接 `loader/add_plugin_install_prompt`（显示 confirm/cancel 并调 `utilities/confirm_plugin_install` / `cancel_plugin_install(request_id)`）后重测 P09b.07。

## Wave 58 合入：TB-1.5 真 body painters / 共享 tab band / 多语 DPR / Home Hero / 设置·OSK·手柄·QAM 新 UI（已部署，QA pending）

- 合入：`f6d51046` → `71db70bc`，33 commits / 73 files +7158/−2138。Wave57 后第一批 13 条：`a1615e89`→`f5b6bbb4`（TB1.5 staged scenes）、`4a09950a`→`74d1c362`（i18n/DPR）、`4711a3cb`→`4d9e86a5`（Home backdrop focused Hero）、`d9c2fc7b`→`6aebb6e3`（modern artwork cache）、`25db04ad`→`c5dbe662`（D04.11 disk-only receipts）、`28846311`→`739eb381`（Armada restore live readback gate）、`4943a445`→`a4fc2cef`（turnip fixture selector test）、`e4c7efdb`→`8cfb9d3d`、`1edf4ee3`→`05a7a661`、`a647d513`→`67d281fa`、`2e786e6d`→`67ca9dfe`、`a872f8dc`→`90c30cba`（Track A test）、`091f1e8c`→`8f2d9e49`（TB1.5 real body painters）。新队列 16 条：`873c4d69`→`66caadd6`（bound fixture geometry）、`0b515e63`→`07ed6915`（footer inputs/中文）、`ae87aeba`→`f132232c`（tab bands 共享）、`e59b67a0`→`b329c8aa`（artwork cache keys）、`ce802a9f`→`2a95a52b`（Home Hero after focus）、`8784c296`→`90e0cb6b` + `5cce512f`→`27b61333`（Home playtime caption）、`4a0997f4`→`8ac0d4b7`（settings readouts）、`c0d83937`→`ab393f4b`（Language/Performance properties）、`155de5a1`→`cb25a605`（OSK symbols/emoji）、`360e4e28`→`43f11bf3`（controller calibration）、`5995b593`→`cd436713`（QAM profile）、`89a54daa`→`7c38df5c`（Decky catalog corroboration）、`90ef1ca5`→`f84ef702`（Armada panel trace）、`41000cb9`→`745b92d5`（Turnip scope）、`17cf5f7d`→`af418e33`（presentation observer）。未合 `352ca19b`（I5，依赖 HDR 实验分支 `dsi_hdr_650_available`，main 无；HDR 仍独立实验）。
- 手工解冲突/修：`74d1c362` 并集 (canvas/DPR/language + home_focus)；`6aebb6e3` gap15 CachedArtwork API；`8f2d9e49` real_body + home_focus 并集；`f132232c` 把 Wave57 stock-tab 排字（stock_tabs / 0.5 tracking / detail_stock_tab_label）移植进共享 tab_band_paint，补 headless `paint::line_galley`，`home_focus None` 参数×2；`fd039807` STATS_GAP_PX 导入；`81dbae26` GamePropertiesTab::ROUTES / fonts_mut；`733d4b5e` Shortcut/Feedback 四语言 locale、DETAIL_BODY_WASH_COLUMNS、gap15 Portrait×2、home 测试分号、perf_profile 旧测试；`71db70bc` osk pinyin candidate id 1..=7、perf_profile w41a 改 Move(Right) stepper（A 在 Steam 皮肤为 preset preview）。
- 门禁：`w62c` 6 gates 全 exit 0（gate1 67.1s；gate3 177.1s）；aarch64 test compile aurora 332.9s / client 47.5s exit0；REQUIRED 85 aurora / 18 client 全在二进制；i18n 12 passed。host.js 重打 324,764 B / SHA-256 `c21f791f…` 与 artifact 相同。
- CI：[51442421479](https://github.com/54pkp/Aurora-ARM64/actions/runs/51442421479)（head `71db70bc`）**双绿**：`linux-arm64-tests` job `158962946157` success、`linux-arm64` job `158963295677` success；aurora **4098 passed; 0 failed; 2 ignored; 359 filtered out**（86.41s），client **561 passed; 0 failed; 660 filtered out**（8.73s）。首轮 51440593377（`733d4b5e`）：4096 passed / 2 failed（osk pinyin id、perf_profile w41a），已由 `71db70bc` 修正重跑。
- 部署（仅 SCP + 原子）：artifact `Aurora-Linux-aarch64.tar.gz` **43,293,650 B / SHA-256 `3a1525b3…`**；解出 `aurora` **88,795,560 B / SHA-256 `1b0fbd79d66460c5deaadc1f1e058584aa694d9f61390cb34419886c2b7e7e0f`**。`odin-scp` → fast `aurora.wave58.tmp` → 远端 SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave58`。本次 host.js 有改动：`195749a4…`（323,862 B）→ `c21f791f…`（324,764 B），经 `host.js.tmp` 校验 + `host.js.pre-w58.bak` 备份后原子替换（TMP_ABSENT=True，无运行中 Decky host 进程）。
- 清理 / 红线：旧 refs=0 后只 unlink `aurora.wave56`；final fast = `aurora.wave42g`（4a606dac…）、`aurora.wave57`（5b747264…）、`aurora.wave58`（1b0fbd79…），无 tmp。窗口 pre 05:37:39 → post 05:37:59 → final 05:38:21：DPU/LUT/enc35 **0→0→0**（kernel 11277→11299→11310 行）；VDF 704 `0493ef79…` mismatch0、userdata 4085 `0a827a00…` mismatch0；remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…` 全 pre==post==final；Sway 61791/starttime 668271；runner 同 PID 1040510 = aurora.wave42g；state 全程 Tab/Home；/var/home free 37,397,803,008 B。
- SSoT：**719/845**（5 failed / 112 blocked / 9 untested，场景 79/118）；QA51 P09b.05 PASS、QA53 P09b.09 PASS / P09b.07 FAIL 已回填。**Wave58 真机 QA pending**；P09b.07 真实 code gap（host.js 未接 `loader/add_plugin_install_prompt` 的 confirm/cancel）待下波修。

## Wave 57 实机回填：qa-dsh54（candidate/partial）

- qa-dsh54（2026-12-24 05:34–05:37 +08，Odin 3）在 `aurora.wave57`（SHA-256 `5b747264…`，86,698,120 B）上仅测 Armada Emulation 的 P03a.03 安装、P03a.06 任务取消、P03a.07 卸载 3 项；其余 8 项 NOT_RUN；0 截图 / 0 UI 输入。
- 证据（部署插件 Python 后端 + 沙盒）：`Plugin.install_app` → resolving→done，沙盒 Applications 落盘 0755、sha256 一致、desktop/icon 生成、state `appimages`/`entries`/`pendingShortcuts` 写入、`get_status().installed=true`；慢速流下载到 3%（server 已发 552,960 B）时 `cancel_job` 返回 True → phase cancelled（~0.24 s），无部分 AppImage/.desktop，staging_left=[]；`uninstall_app` → done，AppImage/desktop/icon 全移除，state 清空。`/tmp/agy-qa-dsh54/sandbox` 重定向 DECKY_USER_HOME / DECKY_PLUGIN_DIR / ARMADA_EMULATION_STATE_DIR，127.0.0.1 临时 HTTPS 自签、合成 AppImage、catalog 20→22，32/32 checks=true。
- 未证：未走 Decky UI/RPC、真实目录下载/替换/更新或真实危险确认框，不能替代全 UI 流程验收；P03a.04/.05/.08、P03b.01–.05 未测；旧 QA26 P03b.04/.05 BLOCKED 未变。
- 还原/红线：runner 回 wave42g（4a606dac…）PID 1040510，state Tab/Home；VDF 704 / userdata 4085 rc0；DPU/LUT/enc35 0/0/0；Sway 61791/668271；fast 42g/56/57；compare 25/25 true，ALL_OK。非红线：runner PID / invocation 变化、`/tmp/aurora-qa-state.json` mtime。
- **判定（#3 独立复核）**：上述仅部署插件后端沙盒，无 Decky UI/RPC 与真实目录路径 → 记 **candidate/partial**，不升 PASS、不改 SSoT 计数。P03a.03/.06/.07 仍 受阻（719/845 不变，5 failed / 112 blocked / 9 untested）。待真实 UI 流程补测后再议。

## Wave 58 实机回填：qa-dsh58（0 新 PASS）

- qa-dsh58（2026-12-24 05:54–06:09 +08）在 `aurora.wave58` 上：**0 项新 PASS**；P09a.07 精确/低延迟 BLOCKED（无 live exact 证据；Sora 运行未加载 Vela NPU，active_clients=0）、P09a.09 独立 presenter BLOCKED（observer 仅 offline，target_generated_frames_presented=null）、P09b.06 迁移 / P09b.08 回滚 BLOCKED（未执行，device_acceptance=NOT_RUN）。未改 SSoT。最终 runner 回 `aurora.wave42g` PID1065098，state Tab/Home（focus settle 后 `0xc46e…`）；DPU/LUT/enc35 0/0/0，VDF 704 / userdata 4085 / remote 421 / prod 84 / boot 10 同；Sway 61791/668271 未动。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh58\SUMMARY.md`。

## Wave 58 实机回填：qa-dsh59 / qa-dsh60（Wine P05b 只读门，0 新 PASS）

- qa-dsh59（06:16–06:22）与 qa-dsh60（06:30–06:36）均 **0 项新 PASS**；P05b.01/.02/.03/.04/.07 BLOCKED（P05b.05/.06 既有 PASS 不动）。qa-dsh59 未切波，preflight `WAVE58_RUNTIME_UNPROVEN`（live wave42g、fast 无 wave59）；qa-dsh60 热切到 wave58（PID1078435）后 pin 通过，但 `:8887` backend PID2139/starttime1088 早于新 host starttime11671248，`loader_owned=false`、`write_channel=absent`，preflight `BACKEND_IDENTITY_UNPROVEN` / audit `JOURNAL_GAP_LOADER`（0 写入）。两批红线均 ALL_OK，最终 runner 回 wave42g（qa-dsh60 PID1080810），state Tab/Home（focus `0xc46e…`）；Sway 61791/668271。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh59\SUMMARY.md`、`...\qa-dsh60\SUMMARY.md`。

## Wave 59 合入：w52ac 16 条（素材/主页/深页/证据门）+ P09b.07 审查剔除（已部署，QA pending）

- 合入：`8bcbe043` → `e55c9d38`（16 条 w52ac + 1 条 Home W18 测试适配；51 files +5174/−1061）→ `025c4de2`（CI 并发测试修复；+3/−1）。**`9ebfd430`（slot02 P09b.07）未合**：w52ad 独立审查 NO-GO（旧广播归属、包来源/范围、30s/40s 截止、TTL/view/撤销与结果语义未闭合；QA53 P09b.07 仍 FAIL），已从本地历史剔除、未 push、未部署。
- 旧→新 16 条：`5d0767c6`→`607cc70d`、`38215c11`→`050712ba`、`63902cd7`→`be0a4566`、`bb1ae561`→`b2ecea72`、`fec11ed2`→`4f7d6c38`、`67341454`→`26b27515`、`f2442ed9`→`b9f74c1c`、`9cd17328`→`335ff812`、`02bd7745`→`04195844`、`8a0c430e`→`ddf59abc`、`e1c1aceb`→`ee04578a`、`7c9b888b`→`24054c88`、`04f32a4e`→`94799d9f`、`a83aad04`→`477d5457`、`4cfb0723`→`39cffba4`、`d0da97f1`→`56cb3832`。涵盖本地化/密度素材选择、Home Hero 归属、library 绑定与详情/媒体/设置/OSK/QAM/手柄/属性、D04.11 阶段 review、Turnip 隔离、S4-3 夹具、W05.05 离线证据、opt-in panel trace。
- 手工解冲突：`94799d9f`/`477d5457` headless 合并保留 slot03 的 `paint_bound_library(p, screen, canvas, textures, language)` 与 slot07 的 `CaptureCanvas` 缩放/裁剪，`FixturePresentation` 贯通 `capture_with_measured_fixture`/`capture_inner`/`capture_inner_with_viewport`，`LOCALIZED_KEYS` 与 Detail painter 取并集；`39cffba4`/`607cc70d` 合并后旧 W18 测试仍引用已删 `FocusWashLoader`，`e55c9d38` 改为 Live hero/header focus 断言（未删测试）。
- 首轮 CI [51451827111](https://github.com/54pkp/Aurora-ARM64/actions/runs/51451827111)（head `e55c9d38`）`linux-arm64` success / `linux-arm64-tests` FAIL：4119 passed / 1 failed / 2 ignored / 359 filtered，唯一失败 `w29_library_idle_loaded_portrait_uses_one_quiet_physical_pixel`；原因是 slot01 新测试把全局 art catalog 写 `4_290_129` 与 w29 同 app id 并发相撞。`025c4de2` 仅把该测试的 catalog 段改用私有 `4_290_132`（全部测试保留），w63d 6 gates 全 exit 0。
- 门禁：`w63c`（e55c9d38）6 gates 全 exit0（gate1 15.8s、gate3 161.8s）；`w63d`（025c4de2）6 gates 全 exit0（gate1 16.2s、gate3 55.4s、gate4/5/6 0.4/0.6/0.8s）；aarch64 test compile e55 后 aurora 256.8s / client 45s，025c4de2 后 aurora 55.4s / client 2s，全 exit0；REQUIRED 87 aurora / 18 client 名称全在产物；`node --test` 103 passed / 0 failed（w63 host rebuild 后）。
- CI（最终）：[51453788121](https://github.com/54pkp/Aurora-ARM64/actions/runs/51453788121)（head `025c4de2`）**双绿**：`linux-arm64-tests` job `159001607098` success、`linux-arm64` job `159001912466` success；aurora **4120 passed; 0 failed; 2 ignored; 359 filtered out**（95.44s），client **561 passed; 0 failed; 663 filtered out**（8.72s），w29 ok。
- 部署（仅 SCP + 原子）：artifact `Aurora-Linux-aarch64.tar.gz` **43,744,784 B / SHA-256 `b0f6ea777daef623fbebf4f1932fe90f21c9f05e8fc565a5af703c476b99efa7`**（`.sha256` 一致）；解出 `aurora` **90,368,424 B / SHA-256 `6d8899ed34328b2900735bf4118a678e2224cec7d8868fcffc56cfb3d5f829b6`**。`odin-scp` → fast `aurora.wave59.tmp` → 远端 SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave59`（mode 755，TMP_ABSENT=True）；未切 runner。`host.js` 本次有改动：`c21f791f…`（324,764 B）→ `17969cd6…`（327,455 B，与本地 rebuild 相同），`host.js.tmp` 校验 + `host.js.pre-w59.bak` 备份后原子替换，无运行中 Decky host 进程。
- 清理 / 红线：`OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave57`；final fast = `aurora.wave42g`（4a606dac…）、`aurora.wave58`（1b0fbd79…）、`aurora.wave59`（6d8899ed…），无 tmp。窗口 pre 06:39:16 → post 06:40:04 → final 06:40:25：DPU/LUT/enc35 **0→0→0**（kernel 11548→11599→11621）；VDF 704 `0493ef79…` mismatch0、userdata 4085 `0a827a00…` mismatch0；remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…` 全 pre==post==final；Sway 61791/starttime 668271；runner 同 PID 1080810 = `aurora.wave42g`；state 全程 Tab/Home（focus `0xc46e…`）；loader_sha `5bceaa…`、runner 文件 `a3d4d7a8…`、boot_id 同；`REDLINE_CHECKS ALL_OK=True`，`EXTRA_CHECKS ALL_EXTRA_OK=True`。Odin `/var/home` free 36,700,495,872 → 36,698,750,976 B。
- SSoT / QA：**719/845 不变**（5 failed / 112 blocked / 9 untested，场景 79/118）；本轮无新 PASS，未改 SSoT 状态；P09b.07 仍 FAIL，旧 pending UI 未动。**Wave59 真机 QA pending**。

## Wave 59 实机回填：qa-dsh62 S07.12

- qa-dsh62（2026-12-24 06:48:14–06:51:05 +08）在 `aurora.wave59`（SHA-256 `6d8899ed…`，90,368,424 B，0755）上验证 S07.12 存档完整性只读哈希/清单：**PASS（限只读完整性范围，0 写）**。两套已装游戏 MONSTER HUNTER RISE `1446780` + Skin Deep `301280`，unshare 用户+mount private 后 3 个存档 mount `remount,bind,ro`（uid_map 0 1000 1），仅 O_RDONLY|O_NOATIME|O_CLOEXEC 读取；三次 92/92 冻结清单行匹配（missing0/mismatch0；79+16 文件含 3 remotecache.vdf），tree digest 三次一致 `4d588ec9…`/`7b762704…`，3 次 `/proc/self/io` write_bytes delta=0。
- 范围护栏：未睡眠、未启动游戏、未生成新存档；**不含 s2idle 睡醒语义**，也不把内存翻转的合成损坏检测（SYNTHETIC_IN_MEMORY_ONLY_NOT_A_PRODUCT_PASS）作为产品 PASS。W05.05 仍 BLOCKED（缺 >=240fps 外部原片/接触标记）。该 PASS 之后 S07 其它项仍受阻，场景级不宣 PASS。
- 热切/红线：runner 06:48:28 切 wave59（PID1090831）→ 06:48:48 原字节 runner 还原 + restart rc0 → PID1091561=wave42g；final state Tab/Home（focus `0xc46e…`，与 S0 同）、Sway 61791/668271；DPU/LUT/enc35 0→0→0；VDF704 `0493ef79…`、userdata4085 `0a827a00…`、remote421 `31b884f8…`、boot10 `cea04a1e…`、prod84 `a85a6bc5…` 全同，compare 44 键/`compare_ALL_OK=true`。非红线副作用：运行中 app 自写 `steaminrust/app.ron`（sha `4af1edcb…`）；未改 repo/SSoT。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh62\SUMMARY.md`、`raw/10-s07-12-observation.json`、`raw/09-final-compare.json`、`manifest/S07.12.json`。
- **#3 审核（2026-12-24）**：核对 SUMMARY + raw/09 compare（44 个 check 键，所有布尔项 true，`failed_keys=[]`，`compare_ALL_OK=true`）+ raw/10 observation（三挂载 ro，lens write_bytes delta [0,0,0]，92/92 每次）；hotswitch/restore/s07_12_lens 与 SUMMARY 一致。按 lead 指示限只读范围回填 **S07.12 受阻→通过**：**719→720/845**（5 failed / 111 blocked / 9 untested，场景 79/118 不变）。不回填 W05.05。

## Wave 59 实机回填：qa-dsh63（W09.01/.04 BLOCKED）

- qa-dsh63（2026-12-24 06:55–07:02 +08）在 wave59 上：**W09.01 BLOCKED / W09.04 BLOCKED，0 新 PASS，SSoT 不变 720/845**。仅一张 DRM card1 被 Sway 61791 持有，KWin 需停 Sway 才上实体屏（与最终回原 Sway 冲突），tty0 也无法切换；battery full/POWER_NOW≈79.18 W bogus 且无独立功耗计，valid_power_samples=0。只完成同 Sway 的 42g/59 对照（p99 8.332 vs 8.331 ms，drop 0.00%，comparator 无胜者），不算跨合成器 PASS。runner 07:00:12 切 wave59→07:00:59 回 wave42g PID1101652；final Tab/Home focus 同 S0，DPU/LUT/enc35 0→0、VDF/userdata/remote/prod/boot 同、Sway 61791/668271。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh63\SUMMARY.md`。

## Wave 60 合入：w52ae 16 条（校准/Decky/headless/Collections/Search/OSK/Downloads/Properties）（已部署，QA pending）

- 合入：`604fb498` → `dcbeb977`，17 commits（16 条 w52ae + 1 条编译修 `dcbeb977`）/ 49 files **+3439/−324**。旧→新 16 条：`c20e22ca`→`089d3c23`、`cc05f1ba`→`e1faade7`、`82257067`→`61eafbed`、`2b5e51cc`→`f99d2a02`、`b2bfb175`→`ecfa487b`、`a968315a`→`334f5505`、`eab0a943`→`9911587c`、`08372af9`→`25b03fbb`、`bab304d9`→`5a842233`、`b967f97f`→`a1b82c3a`、`ca9a11d8`→`3af9dad1`、`8b018eb1`→`17bb1ead`、`bcc738f8`→`235d78ce`、`6788a6c5`→`03a78ab1`、`2d1f8a30`→`fd11a31c`、`b392c9b5`→`fad88955`。涵盖被动校准读数、D04.11 原生证据新实例、panel QA 同调用证据、Turnip 审核 fence、P09b.07 未绑定安装事务拒绝、S4-3 隔离 receipts、素材密度/locale 回退、Home 真实 hero、Detail blur、headless fixture/i18n DPR、只读 Hidden preview、Search 源码视图、Steamworks OSK、Properties 被动化、Downloads 只读队列。
- Cherry-pick 无冲突；唯一编译修 `dcbeb977`：w52ae-tb2-collections 的 `collections.rs` 引用 `system::family_pin::RestrictedSurface` 不在 scope（E0433），改为 `super::system::family_pin::RestrictedSurface`。`host.js` 重打 **327,428 B sha e5623bb4…**；`node --test` **104 pass / 0 fail**。w64a gate1 113.3s 与 gate3 FAIL（同 E0433）；修复后 w64b 6 gates 全 exit 0（gate1 101.7s、gate3 189.0s、gate4/5/6 0.39/0.54/0.81s）；aarch64 test compile aurora **264.7s** / client **20s** exit0；REQUIRED **89 aurora / 18 client** 全在产物。
- CI（最终）：[51457930157](https://github.com/54pkp/Aurora-ARM64/actions/runs/51457930157)（head `dcbeb977`）**双绿**：`linux-arm64-tests` job `159015598558` success、`linux-arm64` job `159015799516` success；aurora **4144 passed; 0 failed; 2 ignored; 359 filtered out**（88.78s），client **561 passed; 0 failed; 663 filtered out**（8.78s）。
- 部署（SCP + 原子）：artifact `Aurora-Linux-aarch64.tar.gz` **42,266,032 B / SHA-256 `cfa51bd7917ef1f07dc5caf3dc0167b7cd409e6c35f4eb9876acc9bfb97a7c87`**（`.sha256` 一致）；解出 `aurora` **85,584,296 B / SHA-256 `324f081da2440d81a395fa456a255cd2704c735c281e481a661cfbc033646b27`**。`odin-scp` → `aurora.wave60.tmp` → SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave60`，TMP_ABSENT=True；未切 runner。`host.js` `17969cd6…`（327,455）→ `e5623bb4…`（327,428），`host.js.pre-w60.bak` 备份，原子替换。
- 清理 / 红线：`OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave58`；final fast = `aurora.wave42g`、`aurora.wave59`、`aurora.wave60`，无 tmp。pre 07:03:33 → post 07:03:55 → final 07:04:04：DPU/LUT/enc35 **0→0→0**（kernel 11778→11811→11833）；VDF 704 `0493ef79…` mismatch0；userdata 4085 `0a827a00…` mismatch0；remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…` 全同；Sway 61791/starttime 668271；runner 同 PID 1101652 = `aurora.wave42g`；state 全程 Tab/Home（focus `0xc46e…`）；hostjs_transition true、loader/runner/boot_id same；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`。`/var/home` free 36,702,580,736 → 36,646,268,928 B。
- SSoT：**720/845**（5 failed / 111 blocked / 9 untested，场景 79/118）；本轮未改 SSoT，wave60 QA pending。

## Wave 60 实机回填：qa-dsh64（S2-1 Vela，0 新 PASS）

- qa-dsh64（2026-12-24 07:11–07:15 +08）实跑 wave60：**0 新 PASS**；P09a.07/.09/.12 均 BLOCKED。P09a.07 的 TUNIC 原装 Vela 超分页只有 CuNNy 开关/原生/HQ/自动目标，无 FSR4/Fast/低延迟或精确控件（has_lowlat/has_exact/has_fsr4=false）；P09a.09 有 Vela live 自计数（npufg active，58.7→119.3，mult=2，errors=0）但无独立 target-surface presenter，不把 self counters 当 PASS；P09a.12 无 window_fix（sgsr3.installed=false），P09b.06/.08 BLOCKED；P09b.05 既有 PASS 不动；P09b.07 仍 NO-GO。未改 SSoT（**720/845**）。
- 热切/恢复：wave60 PID1109057 → 原字节 runner + restart rc0 → **wave42g PID1112333**；final state Tab/Home（focus `0xc46e…`，同 S0），redline compare_ALL_OK=true（23/23）：VDF704 0493ef79…、userdata4085 0a827a00…、remote421/prod84/boot10 同；DPU/LUT/enc35 0/0/0，Sway61791/668271，fast42g/59/60、hostjs e5623bb4…/loader 同。非红线：LSFG runtime cache_live digest c4714861…→8b57e4d5…；一次只读 loader 调用后 Decky 短暂重连，重连后恢复。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh64\SUMMARY.md`。
- **w52ai G6 真渲染（固定 dcbeb977）**：58/58、15 帧 exit0；Home 5.185158%、Library 2.774547%、Detail 2.911945% 不变；**Settings 数值门通过：1.343619%**（旧 7.44317886%，降 6.09956pp，首次 ≤1.5%；RO Astra 独立复算同值）。但 **RO Astra 视觉/功能验收不冻结**：缺 Wi‑Fi 蓝开关、连接绿勾、匿名标签、锁/信号图标，参考 layout 投影非独立 → **仅“数值通过、视觉返工单待办”**，不是整页 PASS；可转 slot07 继续修缺失开关/图标。

## Wave 61 合入：w52af 16 条（局部素材/校准/Decky/Detail/Downloads/Modal/Home/Library/OSK/Panel/Turnip/P09b07/Properties/S4-3/Search/Settings）（已部署，QA pending）

- 合入：`6edc0f05` → `61dc7204`，17 commits（16 条 w52af + 1 条编译修 `61dc7204`）/ 49 files **+3548/−303**。旧→新 16 条：`07a8233f`→`fb75125d`、`240a7a16`→`cfcb0f52`、`e95df5bb`→`ab44c400`、`d2af5efe`→`dcd7cdb4`、`db675e04`→`42ebaacb`、`51ecf7be`→`65a6bd96`、`b267ecd9`→`201f9f23`、`a3d87a2d`→`a44738f7`、`c551a7e3`→`11dce6cc`、`7999e58f`→`b219dff1`、`3c0fd489`→`841cf25e`、`d918e8bb`→`1a32c817`、`504c1c69`→`a9c3b4a2`、`ca53bcad`→`5b335199`、`97ae20d1`→`8debca11`、`c327995b`→`c99444de`。涵盖本地化卡片密度回退、传感器只读路由与不可用值、Decky ZIP preview 回退、Detail 反射 mask/好友卡、下载当前快照、Hidden 创建取消 modal、Home BigArt 双 mask、Library 控件/清洗元数据、OSK cancel、Armada panel 单队列、Turnip stock 只读、P09b.07 未绑定安装提示/native B 测试、Properties、S4-3 隔离 workers、Search wiring、Settings 匿名测量内容。
- Cherry-pick 无冲突；唯一编译修 `61dc7204`：d918e8bb 的新测试把 `gen` 作变量名（Rust 2024 保留字，E0433 后语法错），改为 `generation`。`host.js` 重打 hash 仍 **e5623bb4…/327,428**（无主机 JS 变更，不重部署）；`node --test` **105 pass / 0 fail / 5 skipped**（110 tests；5 需显式 QA42 lsfg-index.js）。w61a gate1 113.0s 与 gate3 FAIL（gen）；修复后 w61b 6 gates 全 exit0（gate1 94.3s、gate3 177.0s、gate4/5/6 0.37/0.49/0.77s）；aarch64 test compile aurora **250.8s** / client **35.9s** exit0；REQUIRED **91 aurora / 18 client** 全在产物。
- CI（最终）：[51461710491](https://github.com/54pkp/Aurora-ARM64/actions/runs/51461710491)（head `61dc7204`）**双绿**：`linux-arm64-tests` job `159028442199` success、`linux-arm64` job `159028581026` success；aurora **4166 passed; 0 failed; 2 ignored; 360 filtered out**（94.09s），client **561 passed; 0 failed; 664 filtered out**（8.60s）。
- 部署（SCP + 原子）：artifact `Aurora-Linux-aarch64.tar.gz` **42,037,417 B / SHA-256 `4848d37bebfaa3edded5c7e9320c2cb909bd96674f170719289e36368a50b207`**；解出 `aurora` **85,518,816 B / SHA-256 `0f3e4a3985b2db469fec4061b9cd3f41c428403938acdfe8f9c43a347ec04336`**。`odin-scp` → `aurora.wave61.tmp` → SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave61`，TMP_ABSENT=True；未切 runner。host.js 保持 `e5623bb4…`（327,428）未动。
- 清理 / 红线：`OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave59`；final fast = `aurora.wave42g`、`aurora.wave60`、`aurora.wave61`，无 tmp。pre 07:25:10 → post 07:25:31 → final 07:25:41：DPU/LUT/enc35 **0→0→0**（kernel 12425→12447→12458）；VDF 704 `0493ef79…` mismatch0；userdata 4085 `0a827a00…` mismatch0；remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…` 全同；Sway 61791/starttime 668271；runner 同 PID 1112333 = `aurora.wave42g`；state 全程 Tab/Home（focus `0xc46e…`）；hostjs_transition true、loader/runner/boot_id same；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`。`/var/home` free 35,976,396,800 → 35,921,121,280 B。
- SSoT：**720/845**（5 failed / 111 blocked / 9 untested，场景 79/118）；本轮未改 SSoT，wave61 QA pending。

## Wave 61 实机回填：qa-dsh66 P10.01–.04 只读前置（4 BLOCKED）

- qa-dsh66（2026-12-24 07:35–07:37 +08）在 wave61：**0 PASS / 0 FAIL / 4 BLOCKED**。P10.01（3 个 Steam 游戏有四层配置但无运行游戏/NPU active_clients=0/缓存 LSFG PID 均 dead）、P10.02（非 Steam LSFG profile 与 Vela/NPU 无交集，完整组合需写配置）、P10.03（无运行游戏，切两个真实 per-game 配置需写运行态）、P10.04（只读历史缓存，LaunchOptions 静态不能替代运行期单次注入/共存证据）均 BLOCKED；未启动游戏、未改配置。未改 SSoT（720/845）。
- 热切 07:35:59 wave61 PID1125647 → 恢复 07:36:31 wave42g PID1126583；state Tab/Home focus `0xc46e…` 同基线；DPU/LUT/enc35 0→0；VDF704 `0493ef79…` / userdata4085 `0a827a00…` / remote421 / boot10 / prod84 同；Sway 61791/668271；fast42g/60/61 同；compare **33/33 ALL_OK=true failed=[]**。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh66\SUMMARY.md`。

## Wave 61 实机回填：qa-dsh67 N02.07/.09/.10

- qa-dsh67（2026-12-24 07:40–07:50 +08）在 wave61：**N02.07 购买确认前取消 PASS**——StoreApp《Red Dead Redemption 2》1174180（未入库，₹1,249）按购买只出现“在商店窗口购买”预确认，默认焦点取消；A 取消回 StoreApp 原购买按钮，重开 B 取消同回原按钮，无扣款/外链。**N02.09 退款确认前取消 PASS**——设置→账号→隐私与安全→申请退款→Aurora 预确认“将在外部浏览器中打开 Steam 客服页面…Aurora 不会提交客服请求”（HelpWithPurchase），默认焦点取消；A 取消回“隐私与安全”Support 页，未打开浏览器。**N02.10 地区限制提示 PASS（仅限确认框内地区提示可见）**——购买预确认实屏显示“商店地区：CN · 钱包币种：INR”“受地区限制约束：商品可用性、跨区送礼资格与激活码兑换均以你的 Steam 商店地区为准。”及黄色“将在浏览器中打开…Aurora 不会自动下单或扣款。”；**未切区、未验证真实跨区拒购，不声称跨区拒购**。
- 边界/观察：全程未确认购买/付款/充值/退款申请/外链，浏览器进程前后均为空。恢复原字节 runner → wave42g PID1135769；终态 Tab/Home clean 但 **focus-only drift** `0xc46e…→0x1da68acaae1fd8bf`（仅 focused_id，非红线）；退款取消后焦点落“后退”而非“申请退款”行（次要观察）。红线终审 07:50:14：DPU/LUT/enc35=0；VDF704/userdata4085/remote421/boot10/prod84/Sway/boot_id/fast42g·60·61/hostjs/loader 同；compare **33/33 ALL_OK=true failed=[]**。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh67\SUMMARY.md`。
- **SSoT：720→723/845**（lead 接受 QA67；5 failed / 108 blocked / 9 untested）。N02.07/.09 按安全取消前预览范围通过，N02.10 仅“确认框内地区提示可见”通过；不代表真实跨区拒购或整条商店交易链路。

## Wave 62 合入：w52ag 16 条（素材/校准/Decky/Detail/Downloads/Modal/Home/Library/OSK/Panel/Turnip/P09b07/Properties/S4-3/Search/Settings）（已部署，QA pending）

- 合入：`72215122` → `7246481b`，18 commits = 16 条 w52ag + docs `5108d24a`（RO Astra G6 数值通过/视觉返工待办）+ 测试修 `7246481b`；47 files **+2890/−492**（16 条 w52ag 本体 46 files +2887/−490）。旧→新 16 条：`7f326f70`→`9bcd2bd3`、`dbaf1690`→`e1440a73`、`35815dbf`→`e2c41a78`、`f778bed5`→`4e09a54c`、`cb28ec3b`→`b5aaa9a0`、`39359c2d`→`8691d578`、`3b125825`→`8dae139c`、`f33fbf14`→`235a9153`、`c2de2cbc`→`45a128c0`、`a0c7b232`→`fafedb99`、`3598ac54`→`7c5c2fec`、`8817abea`→`469e7044`、`0cccee93`→`a9016a1d`、`cd2dcc50`→`75bbf6c3`、`ce35d905`→`8432c75a`、`b616c3f9`→`523b091d`。涵盖素材密度源验证、校准观察/导航 epoch、手动回滚健康、Detail blur media 验证、Downloads typed held/worker pause、Hidden 预览 visit/frame、Home stage mask、Library 兼容徽标、OSK 手动游戏层 Back、Armada panel admission/trace、Turnip 只读预览、P09b07 passive trace、Properties 语言入口、S4-3 独立 workers、Search partial 结果、Settings 测量子框/匿名网络字段。
- G5 回归与最小修：c99444de 新增的 `scene::settings_capture::tests::paint_has_redacted_row_text_and_explicit_unverified_switch_state` 在 egui `textures.rs:337` panic（1 unapplied delta）。在 523b091d 复现 1 failed / 64 filtered；该测试只读 shapes，新文本使字体图集首帧 delta 未清。按 scene.rs:816 既有模式加 `out.textures_delta.clear()`（`let mut out`），不改绘制/断言；复跑 targeted **1 pass/0 fail**，完整 aurora-steam-ui-headless **65 pass / 0 fail / 0 ignored**（11.69s）。fix **7246481b**。w62a 修前六门禁 exit0；修后 w62b 再全 exit0（gate1 3.2s、gate3 22.1s、gate4/5/6 0.38/0.57/0.83s）。test compile 244.4s/16.1s；REQUIRED **93 aurora / 18 client**；host.js 重打仍 **e5623bb4…/327,428**（不重部署）；node --test 105 pass / 0 fail / 9 skipped（114）。
- CI（最终）：[51464687159](https://github.com/54pkp/Aurora-ARM64/actions/runs/51464687159)（head `7246481b`）**双绿**：`linux-arm64-tests` job `159038534238` success、`linux-arm64` job `159038696793` success；aurora **4186 passed; 0 failed; 2 ignored; 360 filtered out**（93.47s），client **561 passed; 0 failed; 664 filtered out**（8.76s）。
- 部署（SCP + 原子）：artifact `Aurora-Linux-aarch64.tar.gz` **42,846,888 B / SHA-256 `b36c2095c46deb726026bf773b956fdebb860b2704d6adece7424796508e299c`**；解出 `aurora` **87,484,872 B / SHA-256 `932e5a80feaa26bacbf32261c7ad7bf3eb9f1c3ea65e98ac4d6272d4f6280d98`**。`odin-scp` → `aurora.wave62.tmp` → SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave62`，TMP_ABSENT=True；未切 runner。host.js 保持 `e5623bb4…`/327,428。
- 清理 / 红线：`OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave60`；final fast = `aurora.wave42g`、`aurora.wave61`、`aurora.wave62`，无 tmp。pre 07:52:24 → post 07:52:37 → final 07:52:46：DPU/LUT/enc35 **0→0→0**（kernel 12903→12925→12936）；VDF 704 `0493ef79…` mismatch0；userdata 4085 `0a827a00…` mismatch0；remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…` 全同；Sway 61791/668271；runner 同 PID 1135769 = `aurora.wave42g`；state 全程 Tab/Home（focus `0x1da68acaae1fd8bf`，QA67 恢复后的基线）；hostjs_transition true、loader/runner/boot_id same；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；`/var/home` free 35,979,661,312 B（pre/final 同）。SSoT **723/845**（5 failed / 108 blocked / 9 untested）；wave62 QA pending。

## Wave 62 实机回填：qa-dsh68 Armada Emulation 隔离后端 candidate（0 新 PASS）

- qa-dsh68（2026-12-24 07:53–07:57 +08）在 wave62：**0 项升 SSoT**；仅记 candidate / 隔离部署插件后端与元数据契约——P03a.05 更新（隔离 sandbox feed v1.0.0→v1.1.0，队列只含自建 APP，bytes/desktop/Exec 精确）、P03a.04 替换（坏 SHA 拒绝且旧 v1.1.0 intact，修 FDA 后→v1.2.0，旧 shortcut 424242 保留）、P03b.01/.03 shortcut 记录/清除（错误 expected no-op/正确 expected 清除，**仅后端元数据，未创建真实 Steam 快捷方式，不可当 UI PASS**）。真实 Decky UI/RPC、Steam 快捷方式创建、真实目录/模拟器验收仍 BLOCKED（未测），33/33 checks=true。
- 热切 07:56 wave62 PID1139336（sha 932e5a80…）→ 原字节 runner 还原 wave42g PID1139800；恢复 Tab/Home clean（focus 0x1da68 → 清理后 settle 0xc46e）；DPU/LUT/enc35=0，VDF704 `0493ef79…` / userdata4085 `0a827a00…` / remote421 / boot10 / prod84 同，Sway 61791/668271，fast 42g/61/62 同；compare **34/34 true，ALL_OK=true，failed=[]**。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh68\SUMMARY.md`。

## Wave 62 实机回填：qa-dsh69 G11.01/.02 OSK（BLOCKED，0 新 PASS）

- qa-dsh69（2026-12-24 08:05:59–08:12:20 +08）在 wave62：**G11.01 命名框 / G11.02 聊天框均 BLOCKED，0 新 PASS**。真启动 Mewgenics（686060，Proton，中文主菜单），按「开始游戏」到三槽界面：点中间空槽后游戏**直接新建真实存档 `steamcampaign02.sav`**（prefix 3→611 文件、有 settings/logs）并转模糊加载，**未出现命名框/OSK**；立即停止，未输入任何字/未确认任何名字/未按 A·RT·B 取消，未尝试聊天框。已提前留 pre snapshot，随后 Alt+F4 并 `rm+tar` 还原整个 SD `compatdata/686060` + `userdata/.../686060`，文件集合/sha/size **diff 0/0/0**，原 `steamcampaign01.sav`/`test00.sav` sha 不变；游戏安装目录无新增。
- 强制还原：原字节 runner + restart rc0 → **wave42g PID1149930**；state Tab/Home/focus `0xc46e…` clean，Sway 61791/668271；DPU/LUT/enc35=0→0，VDF704/userdata4085/remote421/boot10/prod84 同，compare **34/34 true ALL_OK=true failed=[]**。事故如实记录；后续 G11.01 需只读可达真实命名框或获准隔离存档重测，G11.02 需离线真实聊天框。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh69\SUMMARY.md`。

## w52ai 第7轮追踪：Settings 返工 4e041839（尚未合入，整页不冻）

- lead 报：`4e041839`（w52ai-settings-content，父 `05ae05f5`）真 65/65 PASS，同 SHA Settings 0-mask **1.4570299262%**（≤1.5%；先 `42828393` 1.6194% FAIL），加入匿名真实捕获蓝/绿标记、独立正文流与两处 TexturesDelta 测试清理。
- RO Astra 复审：数值 1.4570299262% 一致，Wi‑Fi 蓝开关/绿勾/匿名行/锁信号确实绘出（开关局部 51.15→3.64%）；**但 `settings_capture.rs::flow` 的 `recorded_visuals` 只在参考 layout 字节 SHA `b90d061a…` 精确匹配时才绘制这些图标**，属参考金图指纹依赖，换等价序列化/不同状态可能丢图标。**仅可冻为这一帧脱敏回归夹具，不冻 Settings 整页验收**；需改独立脱敏状态驱动并补等价 layout / 开关关 / 连接未知复验。新目录只有 PNG、缺 layout/热图/基线 JSON；数值复核已独立重建。不得称整页视觉通过。

## Wave 63 合入：w52ah 14 条（素材/校准/Decky/Detail/Downloads/Modal/Library/OSK/Panel/Turnip/P09b07/Properties/S4-3/Search/Settings）（已部署，QA pending）

- 合入：`a3e316b7` → `8ea61d06`，14 commits / 38 files **+2169/−231**（w52ah 02=8817abea、10=3b125825、17=e55c9d38 与 w52ag 相同，未重复摘）。旧→新 14 条：`51050e98`→`9829390c`、`2619849c`→`237603c7`、`67ae10c3`→`40a0f9c4`、`8bb4788e`→`3bac1d28`、`9341eeed`→`44658875`、`bc10aea1`→`67ec2d04`、`7984cd48`→`d06eea01`、`4bad3a18`→`41a9bb03`、`fa979cb5`→`e5a15824`、`bf23bab7`→`de2fb36b`、`39336beb`→`57b2e8ab`、`ec9d6ddb`→`5558ef0d`、`07acdedf`→`eb7a1b87`、`a8f29c1b`→`8ea61d06`。涵盖 PICS density 回退、校准 stale Back/epochs、Decky upgrade source recheck、Detail malformed blur framing、Downloads progress 与 queue health、collection preview visit、控制器兼容 glyph、OSK touch Cancel、Armada silent trace cap、Turnip stale read-only、Properties pointer/passive、S4-3 abort recovery、Search error retry attempt identity、Settings unverified 状态/布局 entry。
- 门禁：w65a 六门禁全 exit0（gate1 61.7s、gate3 132.9s、gate4/5/6 0.37/0.50/0.76s）；aarch64 test compile aurora **213.1s** / client **42.1s** exit0；REQUIRED **95 aurora / 18 client** 全在产物。host.js 重打 hash 仍 **e5623bb4…/327,428**（不重部署）；node --test 117 tests：**105 pass / 0 fail / 12 skipped**。
- CI（最终）：[51468434473](https://github.com/54pkp/Aurora-ARM64/actions/runs/51468434473)（head `8ea61d06`）**双绿**：`linux-arm64-tests` job `159051198185` success、`linux-arm64` job `159051334728` success；aurora **4203 passed; 0 failed; 2 ignored; 360 filtered out**（90.24s），client **561 passed; 0 failed; 664 filtered out**（8.71s）。
- 部署（SCP + 原子）：artifact `Aurora-Linux-aarch64.tar.gz` **42,422,464 B / SHA-256 `f620041f4a50d08423aee9eee53c506884f27efbd8704bfcf6fd6ad0dda72ef2`**；解出 `aurora` **86,829,512 B / SHA-256 `7507d6cb76482211b2aeb48f491f58a38e00db5ea1e5a11f350123411c874cdd`**。`odin-scp` → `aurora.wave63.tmp` → SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave63`，TMP_ABSENT=True；未切 runner。host.js 保持 `e5623bb4…`/327,428。
- 清理 / 红线：`OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave61`；final fast = `aurora.wave42g`、`aurora.wave62`、`aurora.wave63`，无 tmp。pre 08:13:42 → post 08:13:56 → final 08:14:05：DPU/LUT/enc35 **0→0→0**（kernel 13690→13712→13723）；VDF 704 `0493ef79…` mismatch0；userdata 4085 `0a827a00…` mismatch0；remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…` 全同；Sway 61791/668271；runner 同 PID 1149930 = `aurora.wave42g`；state 全程 Tab/Home（focus `0xc46e…`）；hostjs_transition true、loader/runner/boot_id same；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk free final 35,991,257,088 B。SSoT **723/845**（5 failed / 108 blocked / 9 untested）；wave63 QA pending。

## Wave 63 实机回填：qa-dsh70 P03a.08 隔离后端 / P03b.04 candidate（0 新 SSoT）

- qa-dsh70（2026-12-24 08:19:57–08:20:17 +08）在 wave63：**P03a.08 配置重置 PASS（仅隔离部署插件后端沙盒，非 UI PASS）**——4 个真实模板 ID（melonDS/Azahar/Azahar RF/ES-DE，5 文件）`reset_config` 后 sha256 等于模板原文（0644），用户原字节存 `.bak`，邻文件不动；符号链接模板名/无模板 id 被拒且零写入；负例 **30/30** checks=true。观察（非阻断）：melonDS 连续第二次 reset 会把 `.bak` 覆盖为模板原文，初版用户备份只保留一轮。
- **P03b.04 重载入口 candidate**（仅隔离部署插件后端 pendingReloads/clear_reload 契约；合成 loopback fixture，不调真实 loader/reload、不重启 Decky，**真实 Decky UI reload 仍 BLOCKED**）；其余 P03b.02/.05、真实模拟器等未测。**0 新 SSoT**；热切 wave63 PID1155675 → 还原 **wave42g PID1156128**；DPU/LUT/enc35=0，VDF704/userdata4085/remote421/boot10/prod84/Sway 同，compare **34/34 ALL_OK=true**。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh70\SUMMARY.md`。

## Wave 63 实机回填：qa-dsh71 S4-3（3 BLOCKED，0 新 PASS）

- qa-dsh71（2026-12-24 08:29–08:31 +08）在 wave63：**L08.11 断网恢复下载、L11.08 实际更新、G01c.06 独立云重连均 BLOCKED（未跑产品，0 新 PASS / 0 FAIL）**——无获准产品 test transport/一次性隔离 library、无授权旧→新 Workshop 候选、无可丢弃账户云根。文档授权合成预检仅 **non-product PASS**（`s4_3_isolation_preflight` rc0、`s4_3_independent_witness` 6/6、device_qa=not_run），**不计产品/不升 SSoT**。0 截图/0 UI 输入/0 真游戏启动。
- 热切 wave63 PID1161961 → 还原 **wave42g PID1162802**，Tab/Home focus `0xc46e…` clean；DPU/LUT/enc35=0，VDF/userdata/remote/boot/prod/Sway 同；compare **34/34 ALL_OK=true**。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh71\SUMMARY.md`。

## w52ai 第8轮追踪：Settings 4dbaf387 RO 最终复审（仅单帧夹具；wave65 已合入）

- lead/RO 报：`4dbaf387`（父 `4e041839`）真 **70/70 PASS**，0-mask **1.4570299262%**，PNG SHA 与 4e041839 相同；已删除参考 layout SHA 指纹，改独立匿名三态驱动，新增 5 项回归（等价序列化/on-off/connected-unknown/public painter）且有图标断言。两路独立复算一致，五件证据（settings-chrome.png、baseline.json、layout.json、result.json、heatmap.png）齐且哈希匹配；**未见 70/70 原始日志（仅 G 报告）**。
- RO 结论边界：**可冻为单帧脱敏视觉夹具；不升整页/实机功能验收**。此条原为 RO 复审边界（当时尚未合入 main）；本轮 wave65 已按 lead 认领合入 `fd8cab3d` 链，仍不得称 Settings 整页视觉通过。

## Wave 64 合入：w52ai 14 条 + home 长 recents 测试修（已部署，QA pending）

- 合入：`9c37da2f` → `0d8e0748`，15 commits = 14 条 w52ai + 测试修 `cbbea599`（cherry-pick 后 `0d8e0748`）；35 files **+2193/−163**（14 条 w52ai 本体 35 files +2134/−163）。旧→新 14 条：`9dc1d295`→`e54967a2`、`af79acab`→`ba075f75`、`4a9ba621`→`6afcd66e`、`2aca71b0`→`6e65f160`、`1303ca4a`→`97ce3825`、`05ae05f5`→`147b7f76`、`59ba2b04`→`688a51fe`、`914b07d3`→`5cecbdd8`、`87b89fb1`→`04d0daf5`、`c503bcc9`→`ba04d14c`、`fd97b920`→`2c0c1a3f`、`41de5013`→`bfa3fd62`、`313c0ac6`→`4d9a62a3`、`82f4ba57`→`7cc75d7f`。02=8817abea、13=bf23bab7、17=dcbeb977 已有/仅 ff，未重复摘。涵盖 2x name-only 素材拒绝、Library 真正分类语义、Search live source identity focus、collection preview focus、controller calibration quiet revision、Settings measured body evidence、Detail friend source absent/unknown、Decky disk witness socket preflight、Home 长 recents hero focus、OSK stale/dragged Cancel fence、downloads 假完成/旧速率、Properties exact visible visit、Armada QA attempt 退役、S4-3 held fault loopback control。
- **CI 首红与测试修**：w66a 六门禁 exit0 后 push → [51471718132](https://github.com/54pkp/Aurora-ARM64/actions/runs/51471718132)（head `7cc75d7f`）tests 红：新 `home_long_recents_hero_follows_every_index_before_and_after_reveal` 失败（4218 pass / 1 fail / 2 ignored / 360 filtered，92.11s；`gh run rerun --failed` attempt2 同失败 91.48s）。**不是 ARM64 舍入**：旧测试在 `ctx.run_ui` 后读缓存响应，而 draw 用入帧 `carousel_pos` 注册 Focus/hit，之后 `sc.step` 才更新 pos。装置 exact `--nocapture` 数值：index=12（COUNT）frame=6，entry=exit scroll 1673.3695，layout/hit `[1657.9,504]-[1873.9,828]`，cache_before/after `[1798.3,504]-[1920.0,828]`（差 140.4px），cache_inside 正确；index=9 frame=14 scroll 1064.9696，layout `[1564.3,504]-[1780.3,828]`，cache `[1777.7,504]-[1920.0,828]`。修 `cbbea599`（只 home.rs cfg(test) 探针+测试，生产代码不变；按同帧入 pos、真实 Hit rect 四边仍严格 0.02）；装置 exact **1 passed / 0 failed / 4580 filtered / 0.01s**。w66b 六门禁全 exit0（gate1 15.0s、gate3 53.0s、余 0.38/0.49/0.77s）；w66b test compile **90.2s / 1.8s**；REQUIRED **98 aurora / 18 client**。
- 最终 CI：[51475103267](https://github.com/54pkp/Aurora-ARM64/actions/runs/51475103267)（head `0d8e0748`）**双绿**：`linux-arm64-tests` job `159073698564` success、`linux-arm64` job `159073832158` success；aurora **4219 passed; 0 failed; 2 ignored; 360 filtered out**（92.00s），client **561 passed; 0 failed; 664 filtered out**（8.79s）；guest-cache `159073698290` success。host.js 重打 **327,524 B / `a080b7591fc15bd090537f5d6fdfe45376147524dd27eae03af8f002edc03d9b`**；node --test 119 tests：**107 pass / 0 fail / 12 skipped**。
- 部署（SCP + 原子）：绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,389,000 B / SHA-256 `ad3497feb7b3c0375f93dc9731fd9b725944eaf80421688fd2a037b828dc1b4e`**；解出 `aurora` **89,188,808 B / SHA-256 `93284c17f6903210ea622042c34848ffd97d424f223697d85a2f40fbd31669aa`**。`aurora.wave64.tmp` → 核对 → chmod 755 → `os.replace` → `aurora.wave64`（TMP_ABSENT=True）。**host.js 同步升级**：旧 e5623bb4…/327,428 → 新 **a080b759…/327,524**（644，备份 `host.js.pre-w64.bak`，TMP_ABSENT=True）。
- 清理 / 红线：`OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave62`；final fast = `aurora.wave42g`、`aurora.wave63`、`aurora.wave64`，无 tmp。pre 08:48:45 → post 08:49:10 → final 08:49:22：DPU/LUT/enc35 **0→0→0**（kernel 14114→14158→14174）；VDF 704 `0493ef79…` mismatch0；userdata 4085 `0a827a00…` mismatch0；remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…` 全同；Sway 61791/668271；runner 同 PID 1162802 = `aurora.wave42g`；state 全程 Tab/Home（focus `0xc46e…`）；hostjs_transition true、loader/runner/boot_id same；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk free final 35,929,366,528 B。**SSoT 723/845**（5 failed / 108 blocked / 9 untested；场景 79/118）不变；wave64 QA pending。

## Wave 64 实机回填：qa-dsh72 新 host.js 加载 smoke / P03a.01–.03 隔离后端 candidate（0 新 SSoT）

- qa-dsh72（2026-12-24 08:55–09:02 +08）在 wave64：**新 host.js 加载 smoke PASS（caveat）**——F2→QAM→RB×4→Decky→刷新→down×5→A 后 0.12s 载入 `decky_plugin=Armada Emulation`，35 帧/0 业务键/0 设置改动；收藏权限模板 min title MAD 42.48（阈值<12）、reject 17.072（<6）、suspect=0；host journal wrong_invocation=0/permission marker=0、aurora.log marker=0；**loader journal 该窗 0 行**（只能记该窗无 marker，不能以行数证明 loader 零）。**0 新 SSoT**。
- **P03a.01 目录契约 / P03a.02 安装状态 / P03a.03 安装失败原子性+重试 — PASS（仅隔离部署插件后端沙盒 candidate）**：21 apps（20 原目录+自有 fixture，id 唯一）、3 categories、revision `bundled-23113351e8995859`；状态 payload 形状/装前 false→装后 true→移走 false→移回 true；坏 SHA job phase=error/无残留→修 feed 重试 done→uninstall 清空，unknown app 无 job/state 不变；45/45 checks=true。首次 get_catalog 会在沙盒 state.json 写 `importedFromStore`（仅沙盒）；**不可当真实 UI/真实 AppImage/真实模拟器 PASS**。
- 热切 wave64 PID1174723（sha `93284c17…`、host a080b759…）→ 还原 **wave42g PID1179528**，state Tab/Home focus `0xc46e…` clean；DPU/LUT/enc35=0，VDF704/userdata4085/remote421/boot10/prod84/Sway 同；host.js 保留 a080b759…；compare **36/36 true ALL_OK=true failed=[]**。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh72\SUMMARY.md`。

## Wave 65 合入：Round6 6 条 + Settings 42828393→4e041839→4dbaf387（9 条）（已部署，QA73 已回）

- 合入：`38ee7f82` → `fd8cab3d`，9 commits / 17 files **+1683/−175**。旧→新：Round6 `414b30b5`→`73b968c9`（PICS density 像素增益）、`dfceeeab`→`a1d99892`（Search cache 绑定 Library visibility proof）、`9ba78111`→`f4a5317a`（collection preview 前景输入）、`180ad5e3`→`bd39fd1e`（partial download 跨 catalog refresh）、`b3776352`→`2d15e648`（OSK 混旧 release/新 press 帧）、`8ce809d4`→`22b55d9e`（dropdown 精确输入证据/拒绝 focus 退役）；Settings `42828393`→`3110058c`（匿名 Settings reflow/recorded ink）、`4e041839`→`2bed2767`（TC-3 全高 pane material）、`4dbaf387`→`fd8cab3d`（独立匿名捕获状态驱动，单帧脱敏夹具，不冻整页）。**N07.08 c69b06d2→fd616d6a 与 G11 d07dd8b8 partial/test-only 按 lead 裁决暂缓未摘**。
- 冲突：`settings_capture.rs` 同一处 `out.textures_delta.clear()` 与既有 7246481b 重复（两边都清首帧字体 atlas delta）；保留单条 clear/既有注释，无绘制/断言语义改变。w67a 六门禁全 exit0（gate1 75.3s、gate3 148.8s；余 0.40/0.56/0.77s）；w67a test compile **187.9s / 1.8s**；REQUIRED **98 aurora / 18 client**；node --test 119（107 pass / 0 fail / 12 skipped）；host.js 未改仍 **a080b759…/327,524**。
- 最终 CI：[51478099968](https://github.com/54pkp/Aurora-ARM64/actions/runs/51478099968)（head `fd8cab3d`）**双绿**：`linux-arm64-tests` job `159083706599` success、`linux-arm64` job `159083814588` success；aurora **4230 passed; 0 failed; 2 ignored; 360 filtered out**（72.99s），client **561 passed; 0 failed; 664 filtered out**（8.65s）；guest-cache `159083706177` success。
- 部署（SCP + 原子）：绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,416,387 B / SHA-256 `8ccab0899dcb40fa057fe5bb0f3555d55a8b8b481d5a1875f878d9d37b3ef0df`**；解出 `aurora` **89,319,880 B / SHA-256 `09004b5f1449dd6baf1e348d118e33cdfcd76ab786c586d484c0cb177d3c61a2`**。`aurora.wave65.tmp` → SHA/size 核对 → chmod 755 → `os.replace` → `aurora.wave65`（TMP_ABSENT=True）。host.js 未改仍 a080b759…/327,524。
- 清理 / 红线：`OLD_WAVE_REFS=0` 后仅 unlink `aurora.wave63`；final fast = `aurora.wave42g`、`aurora.wave64`、`aurora.wave65`，无 tmp。pre 09:06:45 → post 09:06:57 → final 09:07:07：DPU/LUT/enc35 **0→0→0**（kernel 14489→14511→14522）；VDF 704 `0493ef79…` mismatch0；userdata 4085 `0a827a00…` mismatch0；remote 421 `31b884f8…`、prod 84 `a85a6bc5…`、boot 10 `cea04a1e…` 全同；Sway 61791/668271；runner 同 PID 1179528 = `aurora.wave42g`；state 全程 Tab/Home（focus `0xc46e…`）；hostjs_transition true、loader/runner/boot_id same；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk free final 35,934,179,328 B。**SSoT 723/845**（5 failed / 108 blocked / 9 untested；场景 79/118）不变；wave65 QA73 已回（见下，0 新 SSoT）。

## Wave 65 QA 回填：qa-dsh73（wave65；0 新 SSoT）

- qa-dsh73（2026-12-24 09:12–09:17 +08）在 wave65：**P03a.06 任务取消 / P03a.07 卸载 PASS（仅隔离部署插件后端沙盒，37/37 checks=true）**。QA54 已在 wave57 同范围 PASS，本轮为 wave65 重验+新角度（queued 取消、两次在途取消后仍可正常安装、重装/再卸载）；**不重复计 SSoT**，真实 Decky UI/RPC、真实 AppImage/模拟器/Steam 快捷方式仍未测。
- 顺手 **Settings 只读加载 smoke PASS（非 SSoT）**：Guide→left_menu 7 行到设置→Enter 入 Settings（focus「系统」，modal=null，1.5s 稳定，无弹窗），ESC 回 Tab/Home；1920×1080 截图 sha `ceaf7520…`。首试 pad Guide(BTN_MODE) 未开菜单（0 状态变化，已记尝试）。
- 热切 wave65 PID1185724（sha 09004b5f…）→ 强制还原 **wave42g PID1188246**；红线终审 compare 36/36 true ALL_OK=true；DPU/LUT/enc35=0、VDF704/userdata4085/remote421/boot10/prod84/Sway 同；清理后 state Tab/Home focus `0xc46e…` clean；**0 新 SSoT，SSoT 仍 723/845**。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh73\SUMMARY.md`。

## Wave 66 合入：N07.08 c69b06d2→fd616d6a + G11 d07dd8b8 test-only + steam-ui-headless 修复（已部署，QA74 已回）

- 按 lead 放行摘 **3 条**：`c69b06d2`→`10487b49`（market：每次 preview 只保留一个 fee quote）、`fd616d6a`→`b5ed042d`（market：仅显式 retry 才 retire marked web generation）、`d07dd8b8`→`4ef5f2be`（G11 test-only：empty game text requests 与显式 cancellation 验证）。原 3 commits / 12 files +336/−35（**无 host 改动**）。`af79acab` 已为 main `ba075f75` 的 cherry-pick 等价，已关草稿、不重摘。
- **steam-ui-headless 隐藏红与修复（新 commit `d3c60c12`，3 files +8/−1）**：G1 在 fd8cab3d 独立复算报 `tools/steam-ui-headless` 测试编译 exit101。复现确认 wave65/wave66 同红（wave66 未改 headless）：
  - `capture_viewport.rs` 测试的 `FixtureSet { .. }` 字面量漏了 `missing_sources`（私有字段）；补 `Vec::new()` 后 E0451 → 字段改 `pub(crate)`（外部 crate 仍不可构造，其他字段本已 `pub(crate)`）；来源 w52ai `147b7f76`（wave64）。
  - 编译后 78 tests 中 1 fail：`library_capture::tests::full_controller_mesh_preserves_square_viewbox_and_holes`。源 `controller_full::CONTOURS` 有单点 **x=36.2>36 viewBox**（不是浮点容差）；按 SVG viewport 规约在 `even_odd_mesh` 把扫描线 x/y `clamp(0, viewbox)`，裁掉 0.2 源单位真实溢出，**不放松原 0.99..23.01 断言**。来源 w52ah `d06eea01`（wave63，非 w52ag）。
  - 修复后 **steam-ui-headless 78 passed / 0 failed / 0 ignored**（12.13s）；`w68b` 六门禁全 exit0（gate1 3.16s、gate3 22.39s；余 0.38/0.51/0.75s）；aurora/client compile 2.6s/1.5s；REQUIRED **98 aurora / 20 client**。
- 最终 CI：[51482464247](https://github.com/54pkp/Aurora-ARM64/actions/runs/51482464247)（head **d3c60c12**）双绿：`linux-arm64-tests` job `159098150291` success（aurora **4231 passed; 0 failed; 2 ignored; 360 filtered out** 91.09s；client **563 passed; 0 failed; 664 filtered out** 8.76s），`linux-arm64` job `159098289837` success；guest-cache 159098149926 success。旧 [51480857394](https://github.com/54pkp/Aurora-ARM64/actions/runs/51480857394) 对 4ef5f2be 虽绿但 CI 不覆盖 steam-ui-headless，**弃用未部署**。
- 部署（SCP + 原子）：新 artifact `Aurora-Linux-aarch64.tar.gz` **43,428,523 B / SHA-256 `522954324cc76823712d28c408062d8f9644d9e3f79762271ae73facc0620a84`**；解出 aurora **89,319,880 B / SHA-256 `d66a08853ba4cd45e22af3cbc6b5bf16a0b5f00b67132095bb0b8ad6a0753db7`**；chmod 755 → `os.replace` → `aurora.wave66`（TMP_ABSENT=True）。host 未改仍 a080b759…/327,524。
- 清理 / 红线：`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave64**；final fast = `aurora.wave42g`、`aurora.wave65`、`aurora.wave66`（无 tmp）。pre 09:36:14 → post 09:36:26 → final 09:36:38：DPU/LUT/enc35 **0→0→0**（kernel 14248→14270→14292）；VDF704/userdata4085/remote421/boot10/prod84/Sway 同；runner 同 PID 1188246 = `aurora.wave42g`；state 全程 Tab/Home focus c46e…；hostjs_transition true、boot_id same；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **35,983,409,152 B**。**SSoT 仍 723/845**；wave66 QA74 已回（见下，0 新 SSoT）。
- G1 外部 G5 partial（**非 SSoT，未冻结**）：`87529102` Display 父入口单枝 **74/74**、render rc0；局部 card 0.937074%、button 9.258486% 仍大差不冻结，5 个 `/colorsettings` 子页无真实采样、无新全页 MAE。w52aj Round9 全部结束，G1 已报 fd8 新基线；后续未合 w52ai commits 汇总待 lead。

## Wave 66 QA 回填：qa-dsh74（wave66；0 新 SSoT）

- qa-dsh74（2026-12-24 09:43–09:44 +08）在 wave66：**P03b.02 启动 / P03b.05 桌面入口 仅隔离部署插件后端 + 本地 mock SteamClient candidate PASS**，真实启动/真实切桌面仍 **BLOCKED**（真实 Steam shortcut/SteamClient、真实 session-control 未触碰）；**0 新 SSoT PASS**。P03b.01/.03 仍 QA68 candidate、P03b.04 仍 QA70 candidate，本轮未复测。
- P03b.02：sandbox install 后 launch spec/exe/.desktop 完整（desktopOnly launch=null）；本地 Node harness 对部署 dist/index.js 逐字切函数 + mock SteamClient **12/12 PASS**（shortcutGameId、RunGame / rungameid fallback、缺失 API 文案、AddShortcut 参数一致、existing 不重复）。P03b.05：自建 shim 4 次参数仅 switch-desktop/timeout30；rc7→RuntimeError、rc9 文案、clean_env 正确；真实 session-control stat 同。沙盒 `32/32 checks=true`。
- 热切 wave66 PID1200977（sha d66a0885…）→ 强制还原 **wave42g PID1201472**；终审红线 **38/38 true ALL_OK=true**；DPU/LUT/enc35=0、VDF704/userdata4085/remote421/boot10/prod84/Sway 同；清理后 focus `0xc46e…` clean；**SSoT 仍 723/845**。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh74\SUMMARY.md`。

## Wave 67 合入：Hidden/Downloads/OSK Round9 + Settings Display ROI 12635143→87529102（已部署，QA75 已回）

- 按 lead 放行摘 **5 commits / 4 条**：`c662bde1`→`2709be25`（Hidden 同 owner 初始化/返焦，retire wrong-owner/scope）；`341367f3`→`266bee56`（downloads 保留 typed hold/terminal 结果证据，不把 Storage 当 Failed、不引内部文本）；`660339ed`→`b508619e`（OSK 换代时退役旧队列按键/文本，保留 dismiss edge；改 odin.rs+game_keyboard.rs）；`12635143`→`a13a3622` + `87529102`→`a960344a`（Settings Display 父入口 color-entry ROI，partial）。**P09b.07 维持 NO-GO**；Round10 新候选未入批。
- `97a64d0b..a960344a` = **11 files +1028/−45**，无 host 改动；唯一冲突 `tools/steam-ui-headless/src/scene.rs`：slot07 分支基于旧 FixturePresentation 字段，保留 main 的 `home_focus, home_captured_slots, library_capture, detail, detail_has_blur` 解构并并回 `SettingsDisplayColorEntry` 早退分支（并回时同时保留库/详情等字段，无丢改）。
- `w69b` 六门禁全 exit0（gate1 3.17s、gate3 27.24s；余 .38/.52/.81s）；**steam-ui-headless full 82 passed / 0 failed / 0 ignored**（12.83s，较 wave66 的 78 增加 4）；aurora/client compile 109.5s/2.1s；REQUIRED 98/20。
- 最终 CI：[51484963918](https://github.com/54pkp/Aurora-ARM64/actions/runs/51484963918)（head `a960344a`）双绿：`linux-arm64-tests` job `159106439847`（aurora **4239 passed; 0 failed; 2 ignored; 360 filtered out** 73.63s；client **563 passed; 0 failed; 664 filtered out** 8.68s）、`linux-arm64` job `159106555741`；guest-cache 159106439218 success。
- 绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,974,426 B / SHA-256 `537eb82e748913da2da9d34256e0791de595d3f77142a1baf23588f348c38a42`**；aurora **91,089,352 B / SHA-256 `6c617c4e32fa9ca191c122fcf880b813e42d786be1d69f9c0c85b7c0f2dd24b2`**；host 未改仍 a080b759…/327,524。
- 部署/红线：pre 09:51:45 → post 09:51:57 → final 09:52:07；`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave65**；final fast **aurora.wave42g / aurora.wave66 / aurora.wave67**（无 tmp）；kernel 14452→14474→14496，DPU/LUT/enc35 全 0；VDF704/userdata4085/remote421/boot10/prod84/Sway 同；runner 同 PID 1201472=wave42g；state 全程 Tab/Home focus c46e…；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **35,973,861,376 B**。**SSoT 仍 723/845**；wave67 QA75 已回（见下，0 新 SSoT）。
- G5 第10轮 lead 报（**待下批，未入 wave67**）：slot07 链 `87529102→a429ac90→0dcfc037`，`0dcfc037` 同 SHA 74/74 PASS、render0；冻结 Internet，button ROI 227×57 无 mask **1.318565% ≤1.5%**（9.258→6.413→1.318），card 0.131227%；仅 Display 父入口 button 数值门，仍需 RO 视觉复核，不是整页/SSoT。另 Round10 F 新候选 `5885c6b9`（Hidden 返焦原入口无点击）、`759ec14b`（OSK fallback 冻结旧输入）均 partial 待审。

## Wave 67 QA 回填：qa-dsh75（wave67；0 新 SSoT）

- qa-dsh75（2026-12-24 10:04–10:06 +08）在 wave67：**P01b.09 WebDAV 备份 / P01b.10 WebDAV 恢复 / P01a.07 外部访问开关 仅隔离真实部署插件源码副本 + loopback WebDAV mock + synthetic settings candidate PASS**；**0 新 SSoT**。真实 Decky UI/授权/RPC、真实订阅/mihomo/Geo 仍未验。**P01b.07 地理数据更新 BLOCKED**（URL 硬编码 GitHub，mock 不可注入）。
- WebDAV mock 仅 127.0.0.1:43231；44/44 checks true、ALL_OK。备份 PROPFIND 父目录+Basic→PUT 精确路径 201，zip 727 B 成员/CRC 匹配，500→(False, HTTP500)，空/非 http URL 拒绝且 0 HTTP、temp 清；恢复先停（fake）core→GET→3 成员精确换入/重载，404/非 zip/`../escape`/绝对路径/反斜杠路径全拒绝且原设置字节保留、无逃逸；外部开关 False→127.0.0.1:19090 / True→0.0.0.0:19090 / 再 False→回环，0 listener，secret/controller_port 非许可键拒绝。
- 热切 wave67 PID1212818（sha 6c617c4e…）→ 强制还原 **wave42g PID1213733**；终审 **39/39 true ALL_OK=true**；DPU/LUT/enc35=0、VDF704/userdata4085/remote421/boot10/prod84/Sway 同；清理后 state Tab/Home focus c46e… clean；**SSoT 仍 723/845**。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh75\SUMMARY.md`。

## Wave 68 合入：Display 父入口局部基线 + Hidden/OSK Round10 F（已部署，QA76 已回）

- 按 lead 放行摘 **4 commits**：`a429ac90`→`4a19cc46`（measured CSS + unboosted CJK caption ink）、`0dcfc037`→`3f001323`（Display caption relative CSS baseline）、`5885c6b9`→`2ad8b5eb`（Hidden recovery paint 仍登记 available opener）、`759ec14b`→`560ab5fb`（OSK fallback activation frame 非交互，不重放旧 Enter）。`b8a66e09..560ab5fb` = **6 files +325/−47**，无 host 改动；gates 前另测 G5 子链 `4a19cc46→3f001323`。
- RO 两路完成（Astra + Sol 独立复算）：`0dcfc037` 固定 button ROI 227×57 无 mask **1.318565193%**、card **0.131227244%**，同框 0mask，三代 ROI/哈希匹配，schema v2 独立匿名；3/3 已有二进制测试。**只把 Display 父入口局部基线纳入可冻结，不升整页/真实功能验收、不升 SSoT**；Internet 未动。
- `w70b` 六门禁全 exit0（gate1 15.65s、gate3 53.47s；余 .37/.49/.78s）；**steam-ui-headless full 82 passed / 0 failed / 0 ignored**（11.97s）；aurora/client compile 96.4s/1.9s；REQUIRED 98/20。
- 最终 CI：[51487021600](https://github.com/54pkp/Aurora-ARM64/actions/runs/51487021600)（head `560ab5fb`）双绿：`linux-arm64-tests` job `159113273921`（aurora **4241 passed; 0 failed; 2 ignored; 360 filtered out** 93.28s；client **563 passed; 0 failed; 664 filtered out** 8.83s）、`linux-arm64` job `159113387311`；guest-cache 159113273494 success。
- 绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,980,875 B / SHA-256 `65c45a21d46551abb86a3e59bb6cc1b48fd44dcb9e975dbdb5bb4c9c87713bdb`**；aurora **91,089,352 B / SHA-256 `8e1730bf93768b1194b156fc72889badef964ec12727b6db26be0ed45a665db6`**；host 未改 a080b759…/327,524。
- 部署/红线：pre 10:07:30 → post 10:07:42 → final 10:07:52；`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave66**；final fast **aurora.wave42g / aurora.wave67 / aurora.wave68**（无 tmp）；kernel 14829→14851→14870，DPU/LUT/enc35 全 0；VDF704/userdata4085/remote421/boot10/prod84/Sway 同；runner 同 PID 1213733=wave42g；state 全程 Tab/Home focus c46e…；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **35,984,441,344 B**。**SSoT 仍 723/845**；wave68 QA76 已回（见下，0 新 SSoT）。

## Wave 68 QA 回填：qa-dsh76（wave68；0 新 SSoT）

- qa-dsh76（wave68）只读小批：**P05b.01/.02/.03/.04/.07 仍 BLOCKED**（写通道 ReadOnly 不可用，已熔断，未发 Task、未安装/移除/改版本/重启 Wine）；**P05b.05/.06 既有 PASS 不动**；**0 新 PASS/SSoT**。只读界面 + 只读接口 + 隔离 synthetic 状态 **19/19 checks**；红线 **32/32 ALL_OK**。
- 只读验证：wave68 热切 PID1218752（sha 8e1730bf…）→ 还原 **wave42g PID1221038**，state focus c46e… clean。只读 UI 正常（0.6s 载入、无权限弹窗）；host journal prepared=1/requested=2/verified=1/error=0，10 个 compat tools；本地 bridge diff 为空，`manager.rs` 仍 WritePolicy::ReadOnly，未发送 Task 试探；synthetic 仅 /tmp。**SSoT 仍 723/845**。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh76\SUMMARY.md`。

## Wave 69 合入：Settings Internet 匿名滚动态切片 fcf38efa（已部署，QA78 已回）

- 按 lead 放行审后摘 **1 commit**：`fcf38efa`→`aeeaa915`（Isolate recorded scrolled Internet peer controls），直系父 `d060175a`，7 files **+483/−3**；仅新增显式 opt-in `settings-internet-peer` 场景、匿名 state schema v1 校验/`PeerCapture`（400 行），不改旧 Internet/Display 冻结 fixture 或 `Scene::ALL`；无 host/无 unsafe/无外网。仍 partial、不升 SSoT。
- 度量：新增 Settings Internet 匿名滚动态切片，**侧栏类别 MAE 3.434272%、10 行尾控 ROI 3.987272%**，未达冻结门→**partial，不冻结、不动旧 Internet/Display 冻结基线**。lead 报 `fcf38efa` 同 SHA 85/85 PASS、実渲0。
- `w71a` 六门禁全 exit0（gate1 3.07s、gate3 22.18s；余 .39/.54/.77s）；**steam-ui-headless full 85 passed / 0 failed / 0 ignored**（11.84s）；aurora/client compile 2.5s/1.5s；REQUIRED 98/20。
- 最终 CI：[51489849483](https://github.com/54pkp/Aurora-ARM64/actions/runs/51489849483)（head `aeeaa915`）双绿：`linux-arm64-tests` job `159122701695`（aurora **4241 passed; 0 failed; 2 ignored; 360 filtered out** 73.18s；client **563 passed; 0 failed; 664 filtered out** 8.64s）、`linux-arm64` job `159122816245`；guest-cache 159122702812 success。
- 绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,981,166 B / SHA-256 `74f3655ea6fbee4dd871abf5c33bf9a14a5c5633879a4794acec68ad1f9bb208`**；aurora **91,089,352 B / SHA-256 `205b66dfbefdc05be124505a288f1ce130bf26eceba18fbf5a3e899da0c42ce7`**；host 未改 a080b759…/327,524。
- 部署/红线：pre 10:23:57 → post 10:24:08 → final 10:24:18；`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave67**；final fast **aurora.wave42g / aurora.wave68 / aurora.wave69**（无 tmp）；kernel 15120→15142→15164，DPU/LUT/enc35 全 0；VDF704/userdata4085/remote421/boot10/prod84/Sway 同；runner 同 PID 1221038=wave42g；state 全程 Tab/Home focus c46e…；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **35,984,236,544 B**。**SSoT 仍 723/845**；wave69 QA78 已回（见下，0 新 SSoT）。

## Wave 69 QA 回填：qa-dsh78（wave69；0 新 SSoT）

- qa-dsh78（wave69）只测 S2-1 Vela 余项：**P09a.07 / P09a.12 仍 BLOCKED，0 新 PASS/SSoT**。P09a.11/P09b.05/P09b.09 已通过不重测；P09b.07 未触。
- **关键观察**：Sora 3447040 写入临时 `appcfg resolution_override=1280x720` 后启动 0.4s 即 `launch_failure`，删 appcfg 回基线后同；localconfig LaunchOptions=`~/.local/share/vela/bin/vela-launch /usr/libexec/armada/armada-game-launch %command%`，而 `odin_wrapper::known_wrapper` / `runtime_config::canonical_safe_wrapper` 只认裸 `vela-launch` 或 `/usr/bin/vela-launch`（无 `~` 展开）→ UNKNOWN。QA58 曾同 baseline localconfig sha `4104b043…` 成功，**原因未定，勿称回归**。P09a.12 只差 Sora 详情路由，未能在预算内移到 Sora tile/详情，未伪造同态证据。
- 六树 rsync 还原后逐文件读回 same；红线 **33/33 true ALL_OK=true**；DPU/LUT/enc35=0、VDF704/userdata4085/remote421/boot10/prod84/Sway 同；还原 **wave42g PID1240863** focus c46e… clean；**SSoT 仍 723/845**。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh78\SUMMARY.md`。

## Wave 70 合入：Settings Internet 未聚焦类别几何 + portrait 生成的 fallback 别名（已部署，QA79/QA80 已回）

- 按 lead 放行摘 **3 commits**：`adf3c322`→`f5fd1860`、`934c6220`→`95019f07`（父 fcf/aeeaa915，未重摘 fcf；Settings Internet peer schema v2、未聚焦类别静态 CSS+向量与 selected flex transform origin）、`19119cc6`→`a9a9b900`（父 dfceeeab 已合 a1d99892；`crates/model` 精确 `portrait.png?v=2` renderer alias，catalog 仍拒 query）。`5e6b9eef..a9a9b900` = **4 files +169/−31**，无 host 改动；无冲突。
- slot07 度量仍 **partial**：固定侧栏 **1.092241% ≤1.5**，尾控 **3.961903% 不冻**，旧 Internet/Display 冻结未改；lead 报 `934c6220` 同 SHA 86/86 PASS、render0。slot04 `19119cc6` 仍 partial（lead 12/12 静态，2 Rust 本轮 CI 已实际跑出 2 pass：`art::portrait_slot_tests::renderer_slot_keeps_locales_density_and_exact_generated_alias`、`generated_portrait_fallbacks_follow_modern_and_classic_capsules`）。
- `w72a` 六门禁全 exit0（gate1 26.33s、gate3 60.48s；余 .40/.52/.79s）；**steam-ui-headless full 86 passed / 0 failed / 0 ignored**（12.06s）；aurora/client compile 121.9s/32.5s；REQUIRED 98/20。
- 最终 CI：[51493888046](https://github.com/54pkp/Aurora-ARM64/actions/runs/51493888046)（head `a9a9b900`）双绿：`linux-arm64-tests` job `159136069526`（aurora **4241 passed; 0 failed; 2 ignored; 360 filtered out** 92.72s，含上述 2 个 portrait 测试 ok；client **563 passed; 0 failed; 664 filtered out** 8.82s）、`linux-arm64` job `159136181209`；guest-cache 159136069946 success。
- 绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,981,327 B / SHA-256 `d2acf7fd6ae649d17a40e2c3cc0ccf5adfc8ae0cd68e0a5a92ae74fcc939c0bf`**；aurora **91,089,352 B / SHA-256 `a6a42529973b8d70dde734954215c38c23d17de257a5da1c16516907c70e9c56`**；host 未改 a080b759…/327,524。
- 部署/红线：pre 10:51:21 → post 10:51:34 → final 10:51:44；`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave68**；final fast **aurora.wave42g / aurora.wave69 / aurora.wave70**（无 tmp）；kernel 15700→15722→15744，DPU/LUT/enc35 全 0；VDF704/userdata4085/remote421/boot10/prod84/Sway 同；runner 同 PID 1240863=wave42g；state 全程 Tab/Home focus c46e…；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **36,026,945,536 B**。**SSoT 723→724/845**（lead 接受 QA80 P09a.12）；wave70 QA79/QA80 已回。

## Wave 70 QA 回填：qa-dsh79（wave70；0 新 SSoT）

- qa-dsh79 只选 3 个安全案：**P04a.02 / P04a.03 / P04b.01 全 BLOCKED_NOT_EXECUTED，0 新 PASS/SSoT**。真实 Store `/var/lib/armada-store` root:root **0700**、armada uid1000 无 R/W/X（errno13；权限/mtime 与 QA61 同态）→ 权限门熔断：未打开 Store、未发任何键、UI 动作 0、未建/删 fixture、无 VDF 写入。红线 **37/37 true ALL_OK=true**；还原 **wave42g PID1245758** focus c46e clean。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh79\SUMMARY.md`。

## Wave 70 实机回填：qa-dsh80 P09a.12

- **P09a.12 Vela · 仅修复目标窗口：PASS（lead 已复核接受；SSoT 723→724/845，5 failed / 108 blocked / 8 untested；场景 79/118 不变）**。qa-dsh80 在 `aurora.wave70`（a6a42529…）上：3447040 有 kit 且 `appcfg resolution_override=1280x720`（sha 9c0998b5…）；detail→F2 QAM→Decky tab→Vela 0xd410…→A 后 0.66s，3447040 appcfg resolution_override 1280x720→**Default**（sha 62a8b99e…），Vela 面板「空之轨迹 the 1st / FSR 4 Fast 就绪」。
- 仅目标：210970.json(Native) sha 0d0eec26…、553420.json(Default) sha 62a8b99e… 全程未变；六树 rsync --delete 全量还原读回 same；红线 **38/38 true ALL_OK=true**；还原 **wave42g PID1253432** focus c46e… clean。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh80\SUMMARY.md`。仅实机行为，未由此推及离线/整条 Vela 范围。

## Wave 71 合入：Settings Internet 中性尾控与测行流 832194c6（已部署，QA82/QA83 已回）

- 按 lead 放行摘 **1 commit**：`832194c6`→`024d2b87`（Use neutral static peer control vectors and measured row flow；直系父 934c6220→95019f07），1 file `settings_peer_capture.rs` **+76/−15**；仅 opt-in `settings-internet-peer` 的中性锁/信号静态向量、average pitch row flow 与 measured layout width ratio，无 host/冻结基线改动，schema v2 不变。
- lead 度量：**原十行尾控固定 65,340px ROI 3.961903%→1.330506% ≤1.5**；侧栏 1.092241% 逐像素同；第7行仍 3.278% 不单独冻结；旧 Internet/Display 冻结未改。仍 partial，不升 SSoT。lead 报同 SHA 87/87 PASS。
- `w73a` 六门禁全 exit0（gate1 3.28s、gate3 22.72s；余 .36/.50/.76s）；**steam-ui-headless full 87 passed / 0 failed / 0 ignored**（12.07s）；aurora/client compile 2.7s/1.5s；REQUIRED 98/20。
- 最终 CI：[51496287617](https://github.com/54pkp/Aurora-ARM64/actions/runs/51496287617)（head `024d2b87`）双绿：`linux-arm64-tests` job `159143901901`（aurora **4241 passed; 0 failed; 2 ignored; 360 filtered out** 92.49s；client **563 passed; 0 failed; 664 filtered out** 8.67s）、`linux-arm64` job `159144013293`；guest-cache 159143902347 success。
- 绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,981,410 B / SHA-256 `442a641be6038d9e64e0965aab51c2315c7db1f02c3986d2f76e28d5dc910415`**；aurora **91,089,352 B / SHA-256 `c53f9d5d418f1aa89ce0a653f49a9bc048c7dd3e575fe2cfdba59e51191f0a1e`**；host 未改 a080b759…/327,524。
- 部署/红线：pre 11:10:04 → post 11:10:15 → final 11:10:26；`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave69**；final fast **aurora.wave42g / aurora.wave70 / aurora.wave71**（无 tmp）；kernel 15561→15583→15605，DPU/LUT/enc35 全 0；VDF704/userdata4085/remote421/boot10/prod84/Sway 同；runner 同 PID 1253432=wave42g；state 全程 Tab/Home focus c46e…；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **36,091,494,400 B**。**SSoT 724/845**；wave71 QA82/QA83 已回（均 0 新 SSoT）；QA85 TB-1d-2 已回（0 新 SSoT）；QA86 TB-1d-2 已回（0 新 SSoT）；QA87 TB-1d-3 首试已回（0 新 SSoT）；QA89 G11×2 BLOCKED / QA90 S2-3 0 PASS 2 BLOCKED 11 HOLD / QA91 S2-4 11 HOLD（0 新 SSoT）；QA93–95 已回（0 新 SSoT）；wave77 QA pending。

## Wave 71 实机回填：qa-dsh82 G11.01/.02 BLOCKED（0 新 SSoT）

- qa-dsh82（2026-12-24 11:18–11:20，wave71）只测 S4-2 G11.01/.02：无只读可达 live 命名框/离线安全聊天框，无新 live 命名 hook → **G11.01 命名框、G11.02 聊天框 均 BLOCKED（未执行、0 新 PASS/SSoT）**；未启动游戏、未输入、未保存。红线终审 **38/38 ALL_OK=true**、COMPARE 25/25；热切 wave71 后强制还原 **wave42g PID1262023**，state Tab/Home focus c46e… clean。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh82\SUMMARY.md`。

## Wave 71 实机回填：qa-dsh83 P09a.07/.09、P09b.06/.08 BLOCKED（0 新 SSoT）

- qa-dsh83（2026-12-24 11:30–11:32，wave71）：**P09a.07 BLOCKED**（Sora localconfig 的 `~/.local/share/vela/bin/vela-launch` 不在 `canonical_safe_wrapper` 白名单 → launch_failure；未改配置）；**P09a.09 BLOCKED**（present-observer 仍 offline-only，无 live producer）；**P09b.06 迁移 / P09b.08 回滚 BLOCKED**（缺隔离副本与可信安装/回滚回执链）。**0 新 PASS/SSoT**；P09a.12/P09b.05/.07/.09 不重测。
- 红线终审 **39/39 ALL_OK=true**、COMPARE 25/25；六树 rsync --delete 全量还原读回 same；强制还原 **wave42g PID1270933**，state Tab/Home focus c46e… clean。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh83\SUMMARY.md`。

## TB-1d-1 官方 nested 回采：qa-dsh84（15 captured / 1 blocked / 0 failed）

- qa-dsh84（2026-12-24 11:46:57–11:54 +08，Odin 3，同 boot 23335ef5…）：16 planned → **captured 15 / blocked 1 / failed 0 / skipped 0**；新增 **19 对 PNG+layout**（1920×1080 zh-cn，19/19 pre_sig==post_sig 稳定）至 `steamos-golden-1080p\`（`index.dsh84.json`、`SHA256SUMS.dsh84.txt` 38 行 0 bad；旧批未改）。blocked：`overlay.root`（HOLD：需已运行测试游戏，禁启动）；gear「管理」二级子菜单未动，TB-1d-2 另批。**未改 SSoT；0 新 SSoT。**
- 安全门/还原：inhibit `AGY-QA shutdown:sleep:idle block` 终检仍在；同 tar 原字节恢复 VDF 704 / userdata 4085 per-file==基线 missing0 mismatch0；终检 **18/18 ALL_OK=true**（DPU/LUT/enc35 0/0/0、boot/Sway 同、waves 42g/70/71 sha 同）；回 **wave42g PID1297944**、Tab/Home focus c46e… clean。如实：官方启动触碰 123 个非 manifest 文件（logs/htmlcache 等），未称整棵 Steam 树回滚。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh84\SUMMARY.md`。

## Wave 72 合入：Wine Cellar 写闸门复核与同字节 standard Header fallback（已部署，QA85 已回）

- 按 lead 授权摘 **2 commit**（`b524ffcb..b25998e5`，3 files +184/−34）：`990c30c2`→`ed77b99c`（Guard Wine Cellar write handler and selection diagnostics；`manager.rs`/`wine_cellar.rs` **+44/−3**）：write_policy ReadOnly 二次闸门；validation 不再记录 selection diagnostics，仅本地实际执行成功后才 `remember_applied_selection`。`15081c75` 手工移植→`b25998e5`（`fixture.rs` **+140/−31**）：只有同 AppID、manifest sha256 与 bytes 同 standard Header 的 460×215 header_2x alias 才能作 1× diagnostic fallback，保留真 920×430，`missing_sources` 标为 non-true-2x。旧 slot10 `15081c75` 原件勿再整文件摘。
- `w74a` 六门禁 **6/6 exit0**（gate1 34.39s、gate3 69.81s；余 .40/.53/.79s）；harness 4/4 exit0；**steam-ui-headless full 88 passed / 0 failed / 0 ignored**（11.76s）；aurora/client compile 89.7s/1.9s exit0。
- 最终 CI：[51501226410](https://github.com/54pkp/Aurora-ARM64/actions/runs/51501226410)（head `b25998e5`）双绿：`linux-arm64-tests` job `159160033314`（aurora **4241 passed; 0 failed; 2 ignored; 360 filtered out** 95.91s；client **563 passed; 0 failed; 664 filtered out** 8.80s；D-Bus 101 passed）、`linux-arm64` job `159160143675`；guest-cache 159160033786 success。
- 绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,982,350 B / SHA-256 `25e4468307323194d6a3fd1538e5ac7837528ca05f8863c53ad74fdbc6d0b05c`**；aurora **91,089,352 B / SHA-256 `9194435b4783d3522e79ad40df54a84f57c5c9a6b4e6fe0163c09ba5bd5773a9`**；host 未改 a080b759…/327,524。
- 部署/红线：pre 11:56:38 → post 11:57:26 → final 11:57:39；`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave70**；final fast **aurora.wave42g / aurora.wave71 / aurora.wave72**（无 tmp）；kernel 16054→16076→16103，DPU/LUT/enc35 全 0；VDF704/userdata4085/remote421/boot10/prod84/Sway 同；runner 同 PID 1297944=wave42g；state 全程 Tab/Home focus c46e…；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **36,098,555,904 B**。**SSoT 724/845**；QA85 TB-1d-2 已回（0 新 SSoT）；QA86 TB-1d-2 已回（0 新 SSoT）；QA87 TB-1d-3 首试已回（0 新 SSoT）；QA89 G11×2 BLOCKED / QA90 S2-3 0 PASS 2 BLOCKED 11 HOLD / QA91 S2-4 11 HOLD（0 新 SSoT）；QA93–95 已回（0 新 SSoT）；wave77 QA pending。

## TB-1d-2 第一批官方 nested 回采：qa-dsh85（15/15 属性路径，21 对 PNG+layout）

- qa-dsh85（2026-12-24 12:06:25–12:07:09 +08 capture 43.5s；12:07:48 中性 General 重拍；12:08:34 终检，Odin 3）：**15/15 requested property paths captured**；6 个安全下拉 → **21 对唯一 PNG+layout / 42 文件**；**9 个 distinct live panes**（通用/兼容性/更新/已安装文件/游戏版本及测试版/控制器/游戏录制/私密管理/自定义）。`/language,/shortcut,/dlc,/workshop,/feedback,/performance` 6 路径实际落 live 通用 pane（alias fallback，已采但不计 distinct）；**0 新 PASS / SSoT 724/845 不变**。
- 安全下拉 6 captures / 5 类：general/resolution、compatibility/Proton tool、updates/automatic、updates/background、language/简体中文、controller/使用默认设置；全部 focus→gate PASS→Enter→listbox visible→capture→Esc→opts empty→combobox text unchanged，**0 选值**。测试版 pane 无 combobox（仅默认公开版本行 + private access-code input）→ N/A；**未进电源菜单**。`raw/confirm-gates.jsonl` **14/14 PASS, 0 blocked**；7 次 Enter 均前置 gate PASS，无 Space/A。`overlay.root` BLOCKED（需已运行测试游戏，未启动游戏）。21/21 latest pre_sig==post_sig，1920×1080 zh-cn，viewport 1353×761 DPR1.42，本地 hash 0 mismatch。
- 还原/红线：停 nested 后同 tar（325,757,734B sha faac0db1…c88197）rc0 1.0s 原字节还原，**VDF 704/704、userdata 4085/4085 per-file exact，missing0 mismatch0**；post-restart 704 digest 0493ef79…c7436、4085 digest 0a827a00…43a8e。终检 **19/19 ALL_OK=true**，DPU/LUT/enc35 0/0/0，boot/Sway(61791/668271)/lock(399763)/production listing 同。回 **wave42g PID1318216**，state Tab/Home focus c46e… modal=null。如实：官方启动触碰 25 个非 manifest 文件（logs/htmlcache），未称整棵 Steam 树回滚。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh85\SUMMARY.md`；`index.dsh85.json` 21 scenes，`SHA256SUMS.txt` 全验。

## Wave 73 合入：depot short-stage 复用 / Collections 非激活布局 / QAM preset Back latch / queue readout（已部署，QA86 已回）

- 按 lead 授权摘 **4 固定 commit**（`b25998e5..2d7d57a8`，4 files **+242/−35**）：`051c4e84`→`c8ef6505`（fix(depot): reuse intact ARM64 chunks from a short owned stage；`crates/depot/src/install/owned_parts.rs`）、`9f2c74a1`→`53313757`（Suspend clipped collection preview outside foreground；`collections.rs`）、`76b529b0`→`23c7d5c3`（Keep QAM preset Back scoped to its input drain；`quick_access.rs`）、`fc09f2c3`→`2d7d57a8`（Keep queued downloads visible during local verification；`settings/downloads/queue_readout.rs`）。`w74b-mapping.txt`。
- `w74b` 六门禁 **6/6 exit0**（28.08/73.08/.42/.57/.83s）；harness 4/4 exit0；**steam-ui-headless full 88 passed / 0 failed / 0 ignored**（12.34s）；aurora/client compile 130.8s/19.4s exit0。
- 最终 CI：[51503391304](https://github.com/54pkp/Aurora-ARM64/actions/runs/51503391304)（head `2d7d57a8`）双绿：`linux-arm64-tests` job `159167151559`（aurora **4245 passed; 0 failed; 2 ignored; 360 filtered out** 91.04s；client **563 passed; 0 failed; 664 filtered out** 8.76s；D-Bus 101 passed）、`linux-arm64` job `159167266970`；guest-cache 159167151169 success。
- 绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,977,111 B / SHA-256 `5279125df475726b7538ca89773eab23c87152096edab116a28130021bf885e5`**；aurora **91,089,352 B / SHA-256 `cac1dd48cf33c9a1a7bba3cbd028ffaefa7b7ca3ef51e801d027b33b20152bb0`**；host 未改 a080b759…/327,524（与 wave72 artifact 仅 aurora + README source-link 变）。
- 部署/红线：pre 12:11:32 → post 12:11:49 → final 12:11:58；`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave71**；final fast **aurora.wave42g / aurora.wave72 / aurora.wave73**（无 tmp）；kernel 16377→16399→16421，DPU/LUT/enc35 全 0；VDF704/userdata4085/remote421/boot10/prod84/Sway 同；runner 同 PID 1318216=wave42g；state 全程 Tab/Home focus c46e…；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **36,090,650,624 B**。**SSoT 724/845**；QA86 TB-1d-2 已回（0 新 SSoT）；QA87 TB-1d-3 首试已回（0 新 SSoT）；QA89 G11×2 BLOCKED / QA90 S2-3 0 PASS 2 BLOCKED 11 HOLD / QA91 S2-4 11 HOLD（0 新 SSoT）；QA93–95 已回（0 新 SSoT）；wave77 QA pending。

## TB-1d-2 剩余官方 nested 回采：qa-dsh86（7 对 PNG+layout）

- qa-dsh86（2026-12-24 12:24 +08，同 boot 23335ef5…，Odin 3）：**7 对有效 PNG+layout**（1920×1080 zh-cn，7/7 stable）——settings.store.default/.bottom、settings.colorsettings.default、qam.quick-settings.top/.bottom-focus、qam.performance.advanced.top/.scrolled-bottom。**0 新 PASS / SSoT 724/845 不变**。
- **BLOCKED 3**：`/settings/account`、`/settings/interface`、`/settings/voice`——pathname land 但 selected pane 仍系统（SteamOS 分类表没有，桌面专有），无 rail tab/独立 pane，未采。`/settings/store` top+滚底（top 0→326，ch 634/sh 961）；7 个「管理」打开外部 store 账户 webview（非 in-app dialog），仅试 2 次、无选项点击；无效 4 次（2 store webview + 2 QAM transition-blank slider-focus）不计。`/colorsettings` 色彩鲜艳度/色温 6500K，无值变更。
- QAM quick settings：ch==sh==634 不可滚；Down 到最底控件聚焦（top→bottom-focus 同内容），无 Enter/Space/A。QAM performance advanced：top 捕获后 Down 到 bottom（sc 0→326，ch 634/sh 961；focus 重置为默认设置，未 Enter）。`raw/confirm-gates.jsonl` **8 PASS / 0 blocked**（4 次 gate Enter：store 管理×2 + QAM 性能 tab×2）；无 Space/A，未进电源菜单。
- 还原/红线：同 325,757,734B tar rc0 1.1s 原字节还原，**VDF 704/704、userdata 4085/4085 per-file equal，missing0 mismatch0**；localconfig 4104b043…df31、env 6c378335…3c25。终检 **19/19 ALL_OK=true**，DPU/LUT/enc35 0/0/0，boot/Sway(61791/668271)/lock(399763) 同。回 **wave42g PID1352499**，Tab/Home/modal null/focus c46e…。如实：175 个非 manifest Steam 文件被官方启动触碰（logs/htmlcache），未称整树回滚。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh86\SUMMARY.md`。

## Wave 74 合入：download torn-stage test / Wine 前置拒收 / Turnip 读取完整性 / Properties 焦点 reveal / Account 读真 / OSK-Power 半透 / Home harness（已部署，QA87 已回）

- 按 lead 授权 fixed 列表摘 **8 commit**（`f1383fe8..d58fa8a5`，13 files **+909/−140**）：`0d5af338`→`ef85e9ff`（test(download) torn ARM64 stage；`crates/client/src/download/odin.rs` +18/−5 test-only）、`44ab0536`→`f5165633`（Require exact native review before Wine Cellar host validation；`local_bridge/manager.rs` +88/−53 安全收紧）、`90e5c0ac`→`7d233fb6`（Reject changing inputs in reviewed Turnip selector reads；`host/runtime.rs` +65/−8 + `turnip-read-contract.test.mjs` +19）、`5450ee31`→`f34035b8`（Properties rail anchor reveal；`steam_ui/game_menus.rs`）、`d77eaace`→`be38d9e1`（Account offline/presence 读真；`settings/account.rs` +113/−30）、`c417b2b7`→`1e8547e6`（OSK gutters + launcher Power 全屏 85% dim 半透降级；`osk.rs`/`steam_ui/modals.rs`）、`a965c7c9`→`b0f3c43b` + `c7ec8d95`→`d58fa8a5`（Home 真 news 底图/同游戏 header glow，**仅 headless harness**，1.353387% 只作 headless 数值，非生产/设备 PASS）。`w75b-mapping.txt`。
- 冲突 1 处：`90e5c0ac` 仅 `turnip-read-contract.test.mjs` 文件尾两测试追加冲突，保留 HEAD 测试 + 追加候选测试（node --test 该文件 23/23 pass）。按 lead 12:33 用户紧急门禁：**不再合纯 headless 刷分草稿**（d358b16c/e99bda54/57173a51 HOLD）；已合 Home pair `b0f3c43b`/`d58fa8a5` 记 **TB-1.6 回迁**。
- `w75b` 六门禁 **6/6 exit0**（26.31/70.74/.39/.52/.82s）；harness 4/4 exit0；**steam-ui-headless full 93 passed / 0 failed / 0 ignored**（12.20s）；aurora/client compile 132.6s/29.9s exit0。
- 最终 CI：[51508494309](https://github.com/54pkp/Aurora-ARM64/actions/runs/51508494309)（head `d58fa8a5`）双绿：`linux-arm64-tests` job `159183939373`（aurora **4251 passed; 0 failed; 2 ignored; 360 filtered out** 90.75s；client **563 passed; 0 failed; 664 filtered out** 8.76s；D-Bus 101 passed）、`linux-arm64` job `159184042962`；guest-cache 159183939490 success。
- 绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,991,828 B / SHA-256 `833bc561b49498cf8214b293462fc62f112efdcff2582719e6a0c53dc4495891`**；aurora **91,154,888 B / SHA-256 `8bc08e3cd367ef4da570b9b83823365c8c74aebebebaa0a7ccdf494df7ef2030`**；host 未改 a080b759…/327,524。
- 部署/红线：pre 12:31:09 → post 12:31:37 → final 12:31:44；`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave72**；final fast **aurora.wave42g / aurora.wave73 / aurora.wave74**（无 tmp）；kernel 16149→16182→16193，DPU/LUT/enc35 全 0；VDF704/userdata4085/remote421/boot10/prod84/Sway 同；runner 同 PID 1352499=wave42g；state 全程 Tab/Home focus c46e…；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **36,010,979,328 B**。**SSoT 724/845**；QA87 TB-1d-3 首试已回（0 新 SSoT）；QA89 G11×2 BLOCKED / QA90 S2-3 0 PASS 2 BLOCKED 11 HOLD / QA91 S2-4 11 HOLD（0 新 SSoT）；QA93–95 已回（0 新 SSoT）；wave77 QA pending。

## TB-1d-3 首批只读预探：qa-dsh87（captured 0 / blocked 3；17/19 如实）

- qa-dsh87（2026-12-24 12:35–12:38 +08，同 boot 23335ef5…）：**TB-1d-3 first batch captured 0 / blocked 3**——`controller.cfg.main`、`controller.cfg.summary`、`controller.cal.linputs`。未进入目标路由（0 history.push）、0 键/点击/确认、无游戏启动/电源菜单/OSK 输入。read-only probe 仅在 `/library/home`（首探 `/login`）见 1 个候选、0 dialog；源审计发现 configurator mount/cleanup 会 SyncDown/Upload/SaveEditingConfiguration、calibration mount/cleanup 会 Initialize/SaveControllerPersonalizationSettings → 3 条均 BLOCKED。`shots/_probe.png` 仅进入方向帧，**无 TB-1d-3 PNG+layout 计入**。
- 还原/红线：tar rc0 1.0s，VDF 704/704、userdata 4085/4085 per-file equal，missing0 mismatch0；终检 **17/19 ALL_OK=false**：仅 `state_tab_home_clean`、`state_exact_initial` 两项失败，因 focused_id `0x1da68acaae1fd8bf`（preflight `0xc46ece8a6b739e9e`）；其余 17 硬红线通过，DPU/LUT/enc35 0/0/0、boot/Sway(61791/668271) 同、nested inactive、official procs 0。**不报 19/19**。回 wave42g（末次 PID1361739）；无新 SSoT（724/845）。
- Golden merge：QA85 21 对 properties 图已并入 `steamos-golden-1080p`（+42 文件，0 collision，312 总文件，旧 268 文件 hash 不变）。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh87\SUMMARY.md`。

## Wave 75 合入：PICS 本地化 2x 密度 / Controller→Properties tab handoff / Account 实名投影脱敏（已部署，QA89/90/91 已回）

- 按 lead 授权 fixed 列表摘 **3 commit**（`59085539..cb895660`，5 files **+254/−25**）：`b8c81ff1`→`964497d6`（fix(pics): keep localized 2x aliases when primary tables are sparse；`crates/client/src/pics.rs` + `steam_ui/gap15.rs`（仅 mod tests），PARSE_VERSION +14→+16、compatible_cache 迁移、`image_2x` 别名补缺）、`f3956720`→`5653459e`（Wire Controller overview to requested Properties tab；`screens.rs`+`steam_ui/game_menus.rs`，重基于 d58fa8a5，替代 97419c16/7821567c）、`c898114b`→`cb895660`（Keep sign-in names out of launcher profile readout；`settings/account.rs` +51/−1，对当前 main 3-way cherry-pick 自动干净合并，0 conflict）。`w76-mapping.txt`。
- 共享 Painter 门：3 条均有 `apps/desktop/src/bigpicture/` 生产改动（gap15 仅测试 + crates/client 真修）；0 处 `tools/steam-ui-headless` 改动，无纯 headless 视觉稿。HOLD `d358b16c`/`e99bda54`/`57173a51` 未摘；`327b3fd6` 仅 exp 分支候选。
- `w76` 六门禁 **6/6 exit0**（111.87/194.11/.51/.66/1.03s；gate2=0）；harness 4/4 exit0；**steam-ui-headless full 93 passed / 0 failed / 0 ignored**（12.47s）；aurora/client compile 230.8s/26.9s exit0。
- 最终 CI：[51512333596](https://github.com/54pkp/Aurora-ARM64/actions/runs/51512333596)（head `cb895660`）双绿：`linux-arm64-tests` job `159196470906`（aurora **4255 passed; 0 failed; 2 ignored; 360 filtered out** 72.04s；client **563 passed; 0 failed; 665 filtered out** 8.64s；D-Bus 101 passed）、`linux-arm64` job `159196578110`；guest-cache 159196470594 success。
- 绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,463,119 B / SHA-256 `b56dd87e591b4ebf892cf7a6530372d22037fda198b77609e8f022c64bfff3c2`**；aurora **89,385,416 B / SHA-256 `322ea089f3fd81c7a3635e8d640ad3b250526b5e1c4e31a1d24774392c5894cb`**；host 未改 a080b759…/327,524。
- 部署/红线：pre 12:58:58 → post 12:59:20 → final 12:59:35；`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave73**；final fast **aurora.wave42g / aurora.wave74 / aurora.wave75**（无 tmp）；kernel 16868→16895→16917，DPU/LUT/enc35 全 0；VDF704/userdata4085/remote421/boot10/prod84/Sway 同；runner 同 PID 1370753=wave42g；state 全程 Tab/Home focus c46e…；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **36,000,542,720 B**。**SSoT 724/845**；QA89 G11×2 BLOCKED / QA90 S2-3 0 PASS 2 BLOCKED 11 HOLD / QA91 S2-4 11 HOLD（0 新 SSoT）；QA93–95 已回（0 新 SSoT）；wave77 QA pending。

## Wave 75 回填：QA89 G11 BLOCKED / QA90 S2-3 BLOCKED / QA91 S2-4 HOLD（0 新 SSoT）

- qa-dsh89（13:09–13:24，wave75）：S4-2 G11.01/G11.02 **BLOCKED，0 新 PASS**。G11.01 Outer Wilds 753640 为 SteamStub `.bind` → Aurora 弹「需 Steam DRM」对话框，未开官方 Steam、未到命名框/OSK；G11.02 Megabonk 3405340 仅到详情，A 落到 Aurora 自己的 Search+OSK（modal osk），并非游戏聊天框，均 invalid。还原 → wave42g **PID1384493**；终检 **32/34 ALL_OK=false**（仅 state_focus_equals_baseline 0x1da… vs c46e…、ow_saves_equal_baseline mtime/ino；OW 内容 sha 全等且 pre-restore 树 == baseline），DPU/LUT/enc35 0/0/0，VDF704/userdata4085 0 mismatch，无新 SSoT。
- qa-dsh90（13:23–13:24，wave75）：S2-3 Armada Store P04a/P04b **BLOCKED，0 新 PASS**。`/var/lib/armada-store` root:root 0700 导致 armada 无读权限（无 reviewed no-write adapter/observer）→ 0 PASS / 2 BLOCKED / 11 HOLD。还原 → wave42g **PID1387098**；终检 **33/34 ALL_OK=false**（仅 state_focus_equals_baseline：0x1da…→c46e… 自发漂移），红线全过。
- qa-dsh91（13:31–13:33，wave75）：S2-4 Armada Emulation P03a.03–08 + P03b.01–05 **HOLD，0 新 PASS**。`/var/lib/armada-emulation` root:root 0700，无 reviewed isolated adapter → **11/11 HOLD_NOT_EXECUTED**；离线 rehearse 11/11 SYNTHETIC_OK 不计。还原 → wave42g **PID1392479**；终检 32/33 all_safety_ok=true（state_focus 0x1da…→SSH5 回 c46e…），红线全过。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh{89,90,91}\SUMMARY.md`。

## Wave 76 合入：TB-1.6 共享 Painter 回迁（Home/Detail/Library/Settings/MainMenu/gap15）（已部署，QA93/94/95 已回）

- 按 lead 授权 fixed 列表摘 **7 commit**（`d1ebf186..8d68c7ad`，34 files **+2603/−912**）：e0b90da0→728ab815（Home 共享 stage/art/Deck chrome，11 files）、98475867→1989a380（Settings 共享 fixture painters，11 files）、718cdc36→29f8f013（MainMenu 双端 .70 遮罩）、68c5ce01→f9925620（gap15 本地图像字节嗅探）、e99bda54+ee986d00→**33c9a59e**（Detail 共享材料，合并）、d358b16c+a443ab64→**a41eca20**（Library 聚焦材料/静止肖像，合并）、fa1a8005→8d68c7ad（Library Installed Recent 共享材料）。
- **13:11 RED 纠偏**：初版重基带入 2 条纯 headless 旧提交（e99bda54→3ec3f783、d358b16c→e86f3b05）→ 审计 `ALERT_HEADLESS_UI_DRIFT`，push 前停。已把两条分别 squash 进相邻含 desktop 共享 painter 的提交（33c9a59e / a41eca20）；重建后 **7 条逐条 HEADLESS_ONLY=False**（每个有 tools 视觉改动的提交都含 apps/desktop/src/bigpicture 文件）。另修 2 处候选遗留编译错：home.rs 测试恢复 `HOME_HERO_RAMP_SEGMENTS=16`（与 home_scene_paint 16 段一致）；desktop main.rs 以 `#[path=…/tools/steam-ui-headless/src/controller_full.rs] mod controller_full;` 共享同一 CONTOURS 数据源（未带入私有绘制）。
- 共享 Painter 门：7 条都实改 apps/desktop/src/bigpicture 共享 painter 并接 headless 薄壳调用；HOLD 旧纯 headless 单未被保留为独立提交；f05d2ed4 仍 NO-GO 未摘；e4a81705 / 19cdee6a 未摘（预审中）。
- `w76c` 六门禁 **6/6 exit0**（54.32/128.16/.39/.54/.78s，gate2=0）；harness 4/4 exit0；**steam-ui-headless full 111 passed / 0 failed / 0 ignored**（11.87s）；aurora/client compile 186.9s/2.8s exit0。
- 最终 CI：[51517246274](https://github.com/54pkp/Aurora-ARM64/actions/runs/51517246274)（head `8d68c7ad`）双绿：`linux-arm64-tests` job `159212379999`（aurora **4276 passed; 0 failed; 2 ignored; 360 filtered out** 93.63s；client **563 passed; 0 failed; 665 filtered out** 8.82s；D-Bus 101 passed）、`linux-arm64` job `159212472093`；guest-cache 159212379846 success。
- 绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,415,696 B / SHA-256 `ced15f86ba9660264da7c4562a2efc02dbfb64957b4c866976bd23fca4c0082a`**；aurora **89,057,736 B / SHA-256 `11b3a20e893e8e238a38186d64bda02326a3990ca306a3284edf36bc50bd3bf3`**；host 未改 a080b759…/327,524。
- 部署/红线：pre 13:35:04 → post 13:35:28 → final 13:35:38（QA91 回 wave42g PID1392479 后）；`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave74**；final fast **aurora.wave42g / aurora.wave75 / aurora.wave76**（无 tmp）；kernel lines 17613→17635→16469（journal 行数回落，DPU/LUT/enc35 全 0）；VDF704/userdata4085/remote421/boot10/prod84/Sway 同；runner 同 PID 1392479=wave42g；state 全程 Tab/Home focus c46e…；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **34,740,854,784 B**。**SSoT 724/845**；QA93–95 已回（0 新 SSoT）；wave77 QA pending。

## Wave 76 回填：QA93 PARTIAL / QA94 P09a.07 BLOCKED / QA95 P05b 只读 5 BLOCKED（0 新 SSoT）

- qa-dsh93（13:54–14:15，wave76）：S4-2 G11，**0 G11 PASS（PARTIAL）**。saved-library 窗口内以真 uinput 启动 Megabonk 3405340（重启后约 34s 窗口）→ 详情 → 启动对话框 → 真实角色选择；未到 Chatbox/OSK，未输字。G11.01 缺可到达的命名字段（TUNIC 553420 无 ShowGamepadTextInput 入口）；G11.02 仍 PARTIAL，后续需在窗口内确认角色后再验 Chatbox/OSK。已恢复 wave42g **PID1421096** Tab/Home focus 0xc46e…；DPU/LUT/enc35 0/0/0，VDF704/userdata4085/saves421 同 baseline；0 新 SSoT。证据 `qa-dsh93/SUMMARY.md`。
- qa-dsh94（14:21–14:29，wave76）：S2-1 Vela 9 项，**0 新 PASS**。**P09a.07 BLOCKED**：重启后 `steam://rungameid/3447040` → Sora 详情后 A → `modal=launch_failure`「Aurora 无法确认启动程序。请检查启动选项中 %command% 前的命令，原设置已保留。」，无 Sora 进程；根因 `vela-launch` wrapper 不在 `canonical_safe_wrapper` 白名单。异常：在 Vela 系统页误点「更新 NPU 到 v44」→ 触发 root `vela-npu-update.sh`/curl（92.79MB）；发现后立刻 kill（1430103），未安装、版本未变，6 棵树/`upscale/npu-install.log` 已还原 bad=0。**该更新按键不要再点**。恢复 wave42g **PID1432495** Tab/Home；红线全过，0 新 SSoT。
- qa-dsh95（14:31–14:40，wave76）：S2-2 P05b Wine Cellar 5 项只读复核，**0 新 PASS，5 项仍 BLOCKED**。wave76 UI 的只读 Dashboard / RequestState / UpdateState 正常（无权限弹窗，未发 Task）；但当前 HEAD `83f54e45` `manager.rs:300` 仍固定 `WritePolicy::ReadOnly`，无可审查 scoped_verified 写通道。终检 **48/48 checks true**；已恢复 wave42g **PID1437366** Tab/Home；DPU/LUT/enc35 0/0/0，VDF704/userdata4085/saves421/prod/boot/Sway 同 baseline；0 新 SSoT。证据 `qa-dsh95/SUMMARY.md`。

## Wave 77 合入：TB-1.6 共享 Painter 批次 + 2 条 CI-red 断言对齐（已部署，QA96 pending）

- 按 lead 冻结候选清单摘 **14 commit**（`de4eb3aa..583cff1b`，37 files **+2404/−329**）：`bd7fd376`→`35915bfb` Library settled focus/category identities/provenance-gated badges；`4fd2bb79`→`faa9180c` Detail friend cards；`19cdee6a`→`9770a92f` controller glyph 归共享 painter；`1ecf4100`→`8b50758e` guarded native Search；`f50a55b8`→`e7bc11e2` localized portrait density tiers；`41a6acd4`→`9392a530` launcher Power D01 backdrop；`39940a15`→`ac464b6b` OSK dock wash/diagnostics；`51d166af`→`4b16ad45` verified portrait loader；`e4a81705`→`4068fcd7` Library continuous CSS grid；`b1f76d23`→`3a7f138c` Detail caption scale test；`cab94721`→`1a484322` Home footer blur；`b3290ab3` Wine Cellar status reply hardening；`47d62218` torn update publication stage test；`583cff1b` Settings rail inset/divider shared painter。`3561c2e1` 因与 `41a6acd4` add/add 重复未摘（只保留新 Power patch）；`27034a34` HDR exp 未进常规包。冲突合并保留：library.rs 的 installed-recent metrics 与 focus/category，scene.rs 的 PowerBackdrop+OskWash 两套诊断，chrome Home footer blur 与 shared detail/material 分支。
- 共享 Painter 门：12 条 UI 提交均改 `apps/desktop/src/bigpicture`（含 `steam_ui` 共享 painter）；`b3290ab3` 为 Wine 状态跨域安全修复，`47d62218` 为 torn-stage 回归测试；无纯 headless-only 视觉提交，headless 仅薄壳/测试。`w77` 首次 push `583cff1b` 的 CI **51524111140** 红：`w21_installed_play...` 的 `font_medium(16*s)` 与 `library_portrait_never...` 的旧 `art::capsule()` URL 断言为旧基线（4314 passed / 2 failed / 2 ignored）；`83f54e45` 仅按当前共享 painter 更新两测试（`font((PLAY_BUTTON−3)*s)`、`capsule_for_locale`+`?aurora_art=default`），+6/−2，不改产品行为。
- `w77d`（最终 `83f54e45`）六门禁 **6/6 exit0**（18.91/66.97/.41/.54/.83s，gate2=0）；harness 4/4 exit0；**steam-ui-headless full 128 passed / 0 failed / 0 ignored**（12.88s）；aurora/client compile 117.3s/129.4s exit0。
- 最终 CI：[51526870316](https://github.com/54pkp/Aurora-ARM64/actions/runs/51526870316)（head `83f54e45`）双绿：`linux-arm64-tests` job `159243625075`（aurora **4316 passed; 0 failed; 2 ignored; 360 filtered out** 90.83s；client **564 passed; 0 failed; 665 filtered out**；D-Bus 101 passed）、`linux-arm64` job `159243862589`；guest-cache `159243624595` success。
- 绿色 artifact `Aurora-Linux-aarch64.tar.gz` **43,461,994 B / SHA-256 `86437ab29b7df5830741ca2c096e33766ac83bbbfe749bc96805f77579d17904`**；aurora **89,319,880 B / 0755 / SHA-256 `f70d9aa19f18cc06e889841b8ac392b37aa80287e3dd59f4d7d6692f3e3a0747`**；host 未改 a080b759…/327,524。
- 部署/红线：pre 14:38:41 → post 14:39:01 → final 14:39:30；`OLD_WAVE_REFS=0` 后仅 unlink **aurora.wave75**；final fast **aurora.wave42g / aurora.wave76 / aurora.wave77**（无 tmp）；kernel lines 18429→14730→14758（journal 行数回落；DPU/LUT/enc35 全 0）；VDF704/userdata4085/remote421/boot10/prod84/Sway61791/668271 同；runner 同 PID **1437366**=wave42g；4 units active、strict0；state 全程 Tab/Home focus **0xc46ece8a6b739e9e**；`REDLINE ALL_OK=True`、`EXTRA ALL_EXTRA_OK=True`；disk final **34,156,843,008 B**。**SSoT 724/845**（5 failed / 108 blocked / 8 untested，场景 79/118）不变；**QA96 pending**。

## Wave 79 实机回填：qa-dsh101 / qa-dsh102（0 新 SSoT PASS）

- qa-dsh101（2026-12-24 16:39–16:57 +08，wave79 `ac72f04f…` / 85,912,128 B / 0755，host.js a26af4e3…）：**S0-PICS 60s 子门 PASS**——+6.90s `showing the saved library (21073 apps)`；+61.08s 仍 21073、state_transitions=[]、guard=false、terminal=null，pics/account sha 同 S0、零写。**+360s 无 wipe/guard 子门 PASS**——+26.47s 19684 licenses→21467 app ids；gap retry 30s 超时；16:42:09 `library: 35 apps in 81.0 s (full refresh), complete=false` → `PICS catalog incomplete; keeping previous library and checkpoint`；watcher 至 +361.43s saved 21073、cache 字节前后一致、wipe_terminal=false。**full refresh 仍 incomplete/PARTIAL，未 PASS。** +77.5s 真 uinput（RIGHT×2）→TUNIC 详情→A「开始游戏」→云冲突选「跳过同步，开始游戏」→ +216.95s `running_game={553420,TUNIC}`，无 Library still loading/launch_failure；43.4s 后 Unity/D3D11 自身 crash（非 launch failure），G11.01/.02 仍受阻。终检 raw/06-compare.json **57/57 all_ok=true**；回 wave42g PID **1518807** Tab/Home focus 0xc46e…。
- qa-dsh101 Wine Cellar 真 UI Dashboard（08d-wine-dashboard-b.png）：提示「已允许本次打开期间的本机连接。」，Installed 5 项；未发 Task/未装/未删/未改默认/未 Restart。TaskType 仅 4 个，无逐 AppID Wine/Proton 选择或 SetGlobalDefault UI；P05b.01/.02 缺 per-AppID 入口/隔离夹具、.03 缺预批制品 SHA/隔离样本、.04 缺未引用隔离工具、.07 缺安全 stale 映射 → **5 项仍 BLOCKED（0 新 PASS）**。
- qa-dsh102（2026-12-24 17:03–17:20 +08，wave79 ac72f04f…）：F2→QAM→Decky→Armada Store→Android Apps→DOWN 至搜索框→A 开 OSK。**OSK 存活回归子证据 PASS**：raw/03-osk-test.json t=1.124s open=true、t_shot2=2.18s open=true（历史 QA96 w77 0.658s 自关为对照）；raw/03b-osk-phase2.json b_cancel_closed=true、重开 0.08s、>1.05s 仍开。**P04a.02 整体仍 BLOCKED**：uinput 物理打 `firefox` 后输入框空（07-typed-firefox.png），Enter 后仅显示拼音预编辑「g 1/2」及候选（过/给/高/国，08-after-enter-submit.png），OSK 未关，无 query/结果/DOM 回读；源码线索 `web_input.frame()` 仅吃 pad Press、未消费 `egui::Event::Text`。终检 raw/06-compare.json **39 checks/38 true、failed=[]、all_ok=true**（唯一 false 为 observation_physical_enter_closed_osk，非红线）；回 wave42g PID **1531389**。
- 以上仅追加实机证据，不改任何 SSoT 状态/计数：**SSoT 724/845**（5 failed / 108 blocked / 8 untested，场景 79/118）。

## Wave 80–81 实机回填：qa-dsh103 / qa-dsh104（0 新 SSoT PASS）

- qa-dsh103（2026-12-24 17:24–17:37 +08，wave80）：wave80 `f026a492` / CI `51552798661` 双绿；实机热切 `13c7fd1c…` / 85,977,688B / 0755，runner 重启 rc0 → PID1537401，Tab/Home 焦点 `c46e…`，hostjs `a26af4e3…` 未变。原 manifest 64/64 SHA 匹配。**TB-0c PARTIAL / parity 未通过**：5/5 同态 capture-meta 独立 SHA+byte 复核（真 uinput Xbox/VirtualPad，原生 1920×1080 Home/Library/QAM System/左菜单/Settings 系统）；另一次 Home 参照重复同图，不算独立新帧。
- 0-mask 官方对照全部 >1%：Home newsinfo **28.1864%**、topbar **29.6254%**、Library **21.0087%**、QAM **5.9032%**、Settings **5.9053%**。**子证据 PASS**：Home 首焦 Hero/TopGradient（QA92→W80 y0–20 背景均值 `[74.6,114.3,162.9]→[42.7,65,92.6]`）；Home/Library/Settings 顶栏无瓦数/蓝牙/100% 文字，扇形 Wi-Fi、active Xbox glyph；Library 搜索占位与顶行 6/6 真竖版彩图、底栏完整（仅这六卡，未称 12 卡/全素材链）。**明确 FAIL/未通过**：QAM 顶栏仍 4 格条、整体变暗且左下无菜单；QAM 真 blur：crop(0,445,1240,835) luma 梯度 W80 **1.256/1.272** vs 官 **0.202/0.218**（W78 1.245/1.271，无改善）；Settings rail 右边界 **x449** vs 官 **x384**，首 4 行文字高 **31/27/28/28px** vs 官 **23/20/21/19**（均为像素测量代理）。电池 Full/100%（USB Charging≠电池充电）无绿充条件、未证四族切换或 WiFi 档位。
- qa-dsh103 S0/启动/回退：S0 60s 守库子门 PASS（+62.0s Tab/Home，saved 21073，无 wipe）；17:28:08 `35 apps in 142.5 s (full refresh), complete=false` → guard 保旧 library/checkpoint，故 **full refresh 仍 INCOMPLETE/PARTIAL**。60s 后真 uinput 启动 Megabonk 3405340：1.952s `running_game`，无 launch_failure；首次 SIGTERM 45.22s 未停，重发后 ≤4s 已停（非 G11）。终检 **42/42 all_ok=true**，还原 wave42g PID **1542361** Tab/Home，VDF704/userdata4085/saves421 同 baseline、DPU/LUT/enc35 0/0/0。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh103\SUMMARY.md`、raw/01,02,02d,04,06、shots/10–14、heatmaps、logs。
- qa-dsh104（2026-12-24 17:47–17:56 +08，wave81）：热切 `15ee0d2f…` / 86,108,864B / 0755，runner restart rc0 → PID1548888；state Tab/Home `c46e…`，strict0，hostjs 未变。**S0-PICS full 仍 FAIL/INCOMPLETE**：+81.93s `52 apps in 70.4 s (full refresh), complete=false` → guard 保 saved library 21073、pics.json 202 apps 与 account.json 均未变、零持久写。`19684 licenses -> 21467 app ids`；batch `requested=21467 response_rows=44 failed_batches=0`；gap retry `missing_apps=21423` → `response_rows=17 failed_batches=0`。**非超时/非 batch 失败，而是按 ID 的 app-info 回包几乎全空**（缺 ~21423 个 app；bounded verified batches 未使真机 complete）。取 market debug 重启后第二轮 `21467→37→21430→38` → `67 apps in 178.7 s (full refresh), complete=false`，同 guard。因未完成未启动 Megabonk/TUNIC 作新场景。
- qa-dsh104 **S4-1 N07.08 仍 FAIL（未修复）**：真 uinput 进 Profile→库存 Embedded（606 件）→「Little Nightmares 补充包」；选中后 UI 只有「**重试**」chip，无上架/费用确认入口。17:55:22.483Z `market fee rules rejected authenticated=true source="market_home" ... script_tags:10 ... shape:NoKnownObject ... reason_code="wallet.assignment_unavailable"`；17:55:22/54 的 listing 与 market_home 均 no_candidate。17:55:52 真 uinput 按重试，17:55:54 同一拒绝；w81 `332442ad` 仅保 optional histogram 失败时的报价回退，**不解决钱包对象缺失**。未提交购买/上架/任何金额，无 sellitem/listing/confirm-sale 日志。截图 shots/24–26、raw/22-market3.json、raw/23-market4.json。
- qa-dsh104 终检 `raw/06-compare.json` **53/53 true / all_ok=true / failed=[]**：VDF704/userdata4085/saves421 同入场、boot10/prod84/store/compat/apps/extra/tars 同、kernel 0/0/0/0、pics cache 同 S0；还原原 runner 并 restart rc0 → wave42g **PID1554822**，Tab/Home `c46e…`、strict0、4 units、hostjs a26af4e3…。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh104\SUMMARY.md`、raw/01/22/23/06、logs/03-wave81-host-journal-final.txt、shots/24–26、SHA256SUMS.txt。
- 下一步：仅共享 painter（`apps/desktop/src/bigpicture/steam_ui/`）修 QAM 原生模糊/顶底栏与 Settings rail/CJK；w83 PICS 根因输入为按 ID app-info 回包近全空（非超时/批失败）；N07.08 根因为 market fee rules 拿不到钱包对象（`wallet.assignment_unavailable`）。**本轮 0 新 SSoT PASS，以上仅追加实机证据，不改任何行状态/计数：SSoT 724/845**（5 failed / 108 blocked / 8 untested，场景 79/118）。

## Wave 82 实机回填：qa-dsh106（0 新 SSoT PASS）

- qa-dsh106（2026-12-24 18:23–18:36 +08，wave82）：入场 wave42g PID1567083；18:24:46 热切 `4c2777415087f3ff44b60688500b05f524dadaa801cba56344bdb69fc3946e3c` / 86,174,400B / 0755，runner restart rc0 → PID1572227，exe 命中、state 回 Tab/Home `c46e…`、strict0、hostjs 未变。**TB-0c 同态复拍 0 新 PASS**：6 张（Home/Library/QAM 两次/LeftMenu/Settings）state 逐页命中，QAM 两次同 SHA 533,551B 稳定。
- QAM 左真 blur：同 QA103 crop(0,445,1240,835) luma 梯度 **1.2559/1.2719**（wave80 同值；官 0.2019/0.2181）→ 无改善；预注册窗 l1 1.6988/1.5426（官 .3035/.2447）、l2 1.4328/1.4442（官 .2803/.2682）、右窗 2.2856/2.9321（官 3.3185/4.365）。**QAM 顶栏仍 4 根信号条且无 Guide 菜单**（bottom-left 空），与 wave80 除时钟外几乎同图（top diff 232px>8）；`8112cc86` 的 ordinary_launcher_qam 真机未呈现。
- Settings rail：y=238/735/900 三点边界均 **x449**（step17.333；官384）；`raw/h3-wave82.json` REWORK：pitch79.0 vs60.5、ink28 vs21、focus fill79 vs59、首行中心116.5 vs85.5 → x384±1 门 FAIL。0-mask 真机 1920×1080 对官金全 >1%：Home newsinfo **28.1862%**、topbar **29.6224%**、Library **21.0119%**、QAM **5.9037%**、Settings **5.9052%**（与 wave80 差 <0.01）→ 未通过。
- **OSK 子证据（P04a.02 仍 BLOCKED，不升）**：F2→Decky→Armada Store→Android Apps→搜索框→A；OSK 1.1s/2.3s 仍开（state focused_id/plugin null）；uinput 完整键表打 `firefox` → OSK 输入框显示 firefox（shots/osk/07）；独立后一次 Enter → OSK 关闭、Store 搜索框值 firefox（08/09）→ 但页面标题仍 Android Apps、仍分类（热门/游戏）、**无搜索结果/空态**；再按 Enter 只重开 OSK；未见 DOM 回读。B：OSK 显示 `firefoxzzzz` 后 B → 关 OSK、框值还原 firefox（11/12）→ **B 取消 PASS**。
- S0-PICS 60s：18:24:48 `showing the saved library (21073 apps)`；18:25:24 `library: 21 apps in 36.1 s (full refresh), complete=false` → `PICS catalog incomplete; keeping previous library and checkpoint`（guard）；account.json 仍 21073 `08c1620d…`、pics.json `9bed14e2…` 与 S0 同 → **无 wipe PASS**；full refresh 仍 incomplete/PARTIAL。
- 还原 18:34：runner 原字节 `a3d4d7a8…` → restart rc0 → **PID1578110** wave42g `4a606dac…` / 86,501,288B / 0755，state Tab/Home `c46e…`，strict0、rust_log0、4 units active、sway 同。终检 `raw/06-compare.json` **72/72 true / all_ok=true / failed=[]**：VDF704/userdata4085/saves421/boot10/prod84/store/compat/apps/extra/tars/pics 全同 S0，kernel `0/0/0/0`，hostjs 同，fast 42g/81/82。清理 leftover=0；证据 `D:\Aurora-Tools\qa-evidence\qa-dsh106\SUMMARY.md`、raw/、logs/、shots/（主 6 + osk 21）、shots/analysis/、heatmaps/、q106-evidence-final.tgz、SHA256SUMS.txt。
- 以上仅追加实机证据，不改任何行状态/计数：**SSoT 724/845**（5 failed / 108 blocked / 8 untested，场景 79/118），0 新 PASS。

## Wave 83 实机回填：qa-dsh107（0 新 SSoT PASS）

- qa-dsh107（2026-12-24 18:45–18:57 +08，wave83）：入场 wave42g PID1578110；18:45:51 热切 `2be98299…` / 86,174,400B / 0755，runner rc0 → PID1585048，exe 命中、state Tab/Home `c46e…`、hostjs 未变、strict0、4 units active。终检 18:53–54 原字节恢复 runner → **PID1590995** wave42g `4a606dac…`/86,501,288B/0755，Tab/Home `c46e…`；`raw/06-compare.json` **72/72 true / all_ok=true / failed=[]**（SHA `534b1828…`）：VDF704/userdata4085/saves421/boot10/prod84/store/compat/apps/extra/tars/pics 全同 S0，kernel `0/0/0/0`，hostjs 未变；`/tmp` 7% used、6.9G free、leftover=0。
- **B1 `07637c93` PARTIAL**：Header>16 hash 目录截断已在源码删除，但现场 `Steam/appcache/librarycache` 最大仅 8 个 40hex 子目录，未遇 >16 样例 → 真机复现 BLOCKED，不冒称 PASS；PICS scalar 只读确认 `pics.json` schinese 258 apps、app730 本地化 scalar `header_schinese.jpg` / `library_600x900_schinese.jpg` / `library_hero_schinese.jpg` / `logo_schinese.png` 与本地缓存字节实存（S0=final），未做运行时选择归因。
- **B4 `8a3e5606`**：Store OSK 切 EN 布局显示 EN+123；Emoji 页多格真字形（赞/踩/火/星/猫/狗/火箭/彩虹等），但 Smile/Think/Sad 等仍名称回退，无 tofu；右×2 的 123 页数字/符号全可读，选 7 后输入框为 `7`。结论：**符号/数字页真机 PASS**（限此范围）；Emoji 字形部分观察，未做 W82 同窗 A/B，不归因新增 alternate；中文候选未验。
- **Store 搜索**：OSK 内输入 `firefox`，独立物理 Enter → `closed_after_enter=true`、搜索框仍 `firefox`；等 5s 页面仍 Android Apps + 分类，无结果/空态；B 重开 OSK 输入 `zzzz` 后 B 可关闭且恢复 `firefox`，最终 B 回 Tab/Home。无 DOM 回读 → **P04a.02 仍 BLOCKED，不升**。**S4-2 G11.01/.02 仍 BLOCKED**（未启真实游戏、未发 G11 文本、未造 game-owned 字段）。证据 `D:\Aurora-Tools\qa-evidence\qa-dsh107\SUMMARY.md`。
- 以上仅追加实机证据，不改任何行状态/计数：**SSoT 724/845**（5 failed / 108 blocked / 8 untested，场景 79/118），0 新 PASS。
