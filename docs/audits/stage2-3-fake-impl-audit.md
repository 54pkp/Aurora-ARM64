# Stage 2–3：真假实现、断桥与 AuroraDefault 回归审计

**基线 `2b4ea523` · slot-06 · 静态审计，不是设备验收。** #2 可先排 P0-01，其次 P1-01/02/03/04；各工单的文件所有权见后表。没有修改产品代码、配置、布局或脚本，没有启动应用或运行 Cargo。

## 结论与证据口径

| 等级 | 独立项 | 定义 |
|---|---:|---|
| P0 | 1 | 主要输入路径在源码中有断桥；安排优先补桥/验证，并非声称所有实机都失效 |
| P1 | 6 | 可定位的错误读数、误导操作、静默保存失败或已存在的跨皮肤文案问题 |
| P2 | 2 | 可定位的冗余包装和重复数据表示；不等同于用户可见功能缺失 |

静态检查在同一个 Git 基线上完成。全文 `BP/` 代表 `apps/desktop/src/bigpicture/`，其他路径均相对仓库根。逐文件检查使用 UTF-8 源码及 Git 跟踪清单；附录 A 列出所有 200 个 Rust 文件的边界、行为锚点和专项命中，附录 B 给出**每条** mock / placeholder / TODO / FIXME 命中的原文片段及分类。关键路径另行追到外层注册、客户端或主机适配层。词面命中不等于故障；实机输入映射、远端服务可用性、硬件广播状态、截图与崩溃率不在静态证据范围。

## 最值得先处理的五项

1. **P0-01｜家庭管理：能进页面，手柄纵向却走滚动。** `BP/settings/security.rs:18-22` 打开内嵌页；`BP/mod.rs:3259-3266` 将非 inventory 页的上下键兑换为滚轮并抹去方向。子页的刷新、邀请、取消为 egui 控件，不是壳层焦点节点。优先补定向输入交接，而不是再做一套家庭后台。
2. **P1-01｜家庭偏好：四项开关写盘失败没有回执。** `BP/settings/security.rs:140-145,153-158,166-171,179-184`。内存变更是真事，持久化则不确定；家庭规则至少要区分“本次生效”和“已保存”。
3. **P1-02｜云同步：离线仍可能出现可按的“检查待处理存档”。** `crates/client/src/session/cloud_policy.rs:127-137` 断线清 active/conflicts 而保留离线选择；`BP/settings/cloud_readout.rs:61-64,101-104,114-124` 先生成按钮，再在点击时拒绝。保留待处理计数，只让可执行的操作获得焦点。
4. **P1-03｜下载扩展缺失时产生默认值和空操作。** `BP/settings/downloads.rs:4-17,27-33,498-519`。这不是“下载功能总是假的”；问题是“读不到”和“已读取默认配置”同形，点击也没有失败回执。
5. **P1-04｜Remote Play 明细写死中文，波及默认皮肤。** `BP/remote_play.rs:17-23` 固定语言；共享 Library 行 `BP/settings/account.rs:269-273` 与 Steam launcher `BP/settings/gap1a.rs:479-489` 直接取常量。不能翻成“已支持”；要翻译的是不支持声明。

## 完整工单：现象 → 数据源 → 交付验收

### P0：主要输入路径断桥

**P0-01｜FamilyGroups 嵌入管理页的手柄路由（高影响，静态输入路由证据）。** 设置入口与只读摘要 `BP/settings/security.rs:4-24`；扩展注册和路由 `apps/desktop/src/builtin/settings.rs:265-271,310-316`，实际子 UI `BP/screens.rs:10310-10321`。刷新按钮优先 `request_focus()`，但消费的是 `clicked()`：`apps/desktop/src/builtin/settings_account.rs:974-984`；邀请列表亦取 click（同文件 `:879-895`），取消/失焦的原有行为见 `:793-800,908-915`。外层 `BP/mod.rs:3259-3266` 把上/下消费为 wheel；同文件 `:2889-2902` 的 D-pad→Tab、A→Enter 桥开在 launch-dialog 条件下，不是普通嵌入页。子页面仍有真后端：`apps/desktop/src/builtin/settings_account.rs:970-971,988-1008` → `crates/client/src/session.rs:4345` → `crates/client/src/account.rs:49,74,80`。**不是家庭数据桩；也未断言键鼠不可用。** 建议只给此子页定义“壳层/内页”焦点所有权并把返回交还原行。先用无副作用的刷新、输入框、取消和返回在默认/Steam、在线/离线矩阵验收；保留账户、新鲜度与确认约束（`settings_account.rs:722,751,988`），不得用自动确认模拟可达性。具体各平台手柄至键盘适配仍待验证。

### P1：可见差距或错误回执

| ID | 可证实的触发和行为 | 有无真实后端；修复和验收 |
|---|---|---|
| P1-01 | `BP/settings/security.rs:91-95` 在内存 lock 后丢弃保存错误仍 toast；四组策略先 `set_policy` 后吞 `save_to_disk` 错误（`:140-145,153-158,166-171,179-184`）。 | 当前锁是实际动作，**不能把锁回执当重启后仍已保存**。返回保存状态；保持当前保护，不把失败显示为持久状态。参照 `BP/settings/power.rs:181-188,289-298` 的可见保存失败。验收用隔离的失败存储回执，不接触真实家庭或凭证。 |
| P1-02 | `BP/settings/cloud_readout.rs:61-73` 按快照枚举每个 app 的 Check/Review/Browse；`:94-104,114-125` 点击时才重新核对 owner/当前安装/在线/忙状态并可能仅 toast。断线清冲突但不清 pending（`crates/client/src/session/cloud_policy.rs:127-137`），所以最明确的离线例子是 **Check，不是 Review 或 Browse**。 | 真快照、真 Check：`crates/client/src/cloud.rs:40`、`crates/client/src/session/cloud_policy.rs:28-42`、`BP/settings/cloud_readout.rs:121-131`。离线 pending 项保留只读/解释；可用时再注册按钮；点击时的二次校验必须保留。独立检查已知为空与未观测、重登后的回执、忙且可浏览的区分。 |
| P1-03 | `BP/settings/downloads.rs:6` 读取 `Option` 后 `unwrap_or_default()`；`:28-32,51-63` 给这些值配操作，`:498-509,512-519` 在扩展不在时忽略 None。 | 正常注册时会走 `apps/desktop/src/builtin/downloads.rs:995` 的 `tv_apply`；问题限定为扩展缺失/查找失败。将不可读标为 unavailable，只禁用依赖它的行；`BP/settings/downloads.rs:20-25` 是独立 AppFlags，应仍可用。用有/无扩展、键鼠/手柄验证不产生假默认值。 |
| P1-04 | `BP/remote_play.rs:17-23` 把标题、短状态和明细固化；`BP/settings/account.rs:269-273` 和 `BP/settings/gap1a.rs:479-489` 跨入口使用，后者即使不在中文语言也显示中文。图示 OFF 是手绘（`BP/settings/gap1a.rs:132-151`），`BP/settings.rs:2100-2105` 明确绕过焦点。 | 真边界是“不提供完整串流”，**不是待实现按钮**，不要加假开关。改运行时 i18n 并保留只读；在四语、两皮肤、窄屏确保不可用原因可读。不要用翻译后的文案当行为 ID；源码测试仍有原文比较 `BP/settings/gap1a.rs:563-573`。 |
| P1-05 | `BP/settings/controller.rs:128-139,153-162,619-626` 设置全局目标/面键布局；`BP/settings/game_input.rs:241-243,303-305` 两个 setter 均丢弃 Result。 | `BP/settings/game_input.rs:152-164,174-180` 确实先持久化再更新 live；这里**没有假成功的新值**，失败是“点了仍旧，没有解释”。让操作公开失败回执，保留现有旧值。分开验证全局和游戏级写入、全局/单游戏优先级；不动设备映射。 |
| P1-06 | 通知策略读盘/反序列化失败退默认、保存错误未上报（`BP/settings/notifications.rs:7-19`）；游戏中免打扰及其他字段先改变内存后保存（`:270-277,291,318,336`）。 | 真实配置文件，不是模拟开关。区分缺文件首次启动、损坏及写入失败；显示“本次会话/未保存”，不能把无回执视作跨重启生效。无需影响独立 AppFlags 项；保留警告/紧急提示原行为。 |

### P2：拆域和重复表示

- **P2-01｜Odin overlay 三个单引用包装。** `BP/odin.rs:1201-1210,1214-1217,1220-1223` 的 `route_ingame_overlay_panel`、`toggle_ingame_overlay_pin`、`step_ingame_overlay_opacity` 各自标注 item-level allow，名字在全仓 670 个受控 Rust 文件中均只出现于定义。真实入口/动作在 `BP/menu.rs:946,956` 与 `apps/desktop/src/overlay.rs:1202,1318,1322,2918`；不能据包装无调用推断整个 overlay 未实现。先与契约所有者核对接口，如无外部生成引用再删或明确接线。不要删除底层动作。settings 主文件和 settings 子目录没有查到“有单一词面引用且可排除测试/宏/trait/条件编译”的确定孤儿；这不是编译器的可达性证明。
- **P2-02｜设备名的双语布尔维度无信息量。** `crates/client/src/pads/emulation.rs:59-69` 四组品牌/协议名的 true/false 文本逐对相同；`BP/settings/controller.rs:131-134,624-625` 和 `BP/settings/game_input.rs:216-229` 两条 UI 路由传入语言布尔。先稳定品牌 ID/display label 表，语言相关的自然语言提示另走 i18n；`BP/odin/controller_target.rs:142-172` 陀螺仪告警确实有不同文案，不能把它和品牌名同删。为了零冲突，此单只拥有客户端品牌表，暂保兼容签名。

## 假实现判别：哪个是数据，哪个只是画法

| 域 | 正向链与失效边界（均为基线事实） | 审计决定 |
|---|---|---|
| Wi-Fi | `BP/system/controls.rs:381-399` 有平台缺省；`BP/system/controls/host.rs:804,845,897,906,915,1247-1250` 有 host 读取/变更；`BP/system/net_diag.rs:378-414,768` 区分扫描、保存连接、当前详情。 | 真实适配器，不把平台缺省快照、没有 SSID 当成“实测连接成功”；未执行 nmcli。 |
| Bluetooth | `BP/system/bluez_manager.rs:268,326,397,443` 解析列表、详情、adapter/rfkill；`BP/steam_ui/settings_bluetooth_overview.rs:48,58-79` 检查 TTL、powered、blocked、RSSI，不把列表中的 paired=false 视为附近。 | 合法 Unknown/过期读数，不凭 0/空列表推断附近没有设备。 |
| PipeWire/Pulse | `BP/system/audio_mixer.rs:393,867,876,885,925` 解析真实图、构造音频命令；`BP/system/controls/host.rs:510,1165-1168,1227` 实现主机能力。 | 命令构造器不是执行回执；要区分选中目标和实际读回音量。不把可移植 fallback 列为假功能。 |
| InputPlumber / device_emulation | `BP/odin/plumber.rs:79-84,164,777` 实际 bus/设备快照；`:759-762,950-955` 私有 mock 在测试配置。客户端 `crates/client/src/launch/device_emulation.rs:206,222,263,276,695` 明确“配置覆盖”与“当前快照”；`BP/settings/game_input.rs:174-180,340` 先存后提交。 | 已实现；本地所选目标不等同于驱动已切换，更不等于真实游戏已识别。另见 P1-05。 |
| Decky | `BP/quick_access/decky/services.rs:199-201,344` 以快照/资格决策，不支持的查询返回 None；`BP/quick_access/decky/host/runtime.rs:50-56,933,1016,1049-1060` 有异步 dispatch 及 error/reply。 | 不把“插件可列出”当运行成功；检查返回语义，不将测试 loader/mock 误报为生产数据。 |
| 电源 / 下载防休眠 | `BP/settings/power.rs:145-156,158-188` 偏好与实际 logind 回执是两组量；`apps/desktop/src/odin_resume.rs:151,317,728,760`；`BP/system/armada_power.rs:383,725` lease 数为 Option。 | Idle-only/未确认不是 system-sleep lock；缺少计数不应标成零，未执行硬件或电源命令。 |
| 家庭组 | `BP/settings/family_readout.rs:75,89,117,138,176` owner、接收时间与已验证 snapshot；真实 FamilyGroups 接口见 P0-01。 | 只读摘要不等于管理变更；刷新请求不能当成功结果。保留线上账户/有效载荷校验。 |
| 云同步 | `BP/settings/cloud_readout.rs:18-54` 无 view/stamp 时不编造账户数据；`crates/client/src/cloud.rs:40` 是事件摘要，`crates/client/src/session/cloud_policy.rs:28-42,127-139` 限当前登录。 | 读数真实；P1-02 指动作条件的呈现落后于实际门槛，不是云功能全假。`BP/cloud_conflict.rs:714`、`BP/manage.rs:1027`、`BP/steam_ui/game_menus.rs:2484` 的 demo 标志与 live 条件并存。 |
| 录制/剪辑 | `BP/system/recording.rs:195-219,378,414,1277,1358,1539,1603` 独立做探测、开始、停止保存、剪辑与结果；`:2269,2350` 是测试中的合成文件。 | 真实条件式能力，不应显示“已保存”直至返回文件/完成回执。没有在 Windows 构造“已录制”样本。 |
| Dock | `BP/system/dock_profile.rs:407,450,487,555,645,689` 外接输出解析/应用/模式核对与音频路由；`:851` 有失败回退用例。 | 外接与内屏默认计划不能当接线实测；应分别展示请求与读回；未接物理显示器。 |

**常见误报。** `BP/screens.rs:7336-7343` 的 placeholder 表示内容过滤结果未定时不加载原图，而不是宣称商品不存在；`BP/screens/controller_layout.rs:897,1274` 注明实际动作在侧栏；`BP/quick_access/host_controls.rs:122,147-148` 的 egui 颜色哨兵不是用户控制；`BP/steam_ui/primitives.rs:567-738` 与 `BP/steam_ui/library.rs:1987-2067` 是缺封面的绘制回退。测试中的图片文件、模拟 PID/设备、页面加载间隙、输入提示、日志遮盖与演示分支均不能据词面判为假开关。隐私遮盖必须保留；`BP/steam_skin_views.rs:49,860-862,1026` 显示其固定中文占位是可选翻译清理，不是未实现的数据或安全功能。

## AuroraDefault 零回归：已找到的跨皮肤证据与未证明项

| 等级 | 同一设置的皮肤隔离与风险 | 验收要点 |
|---|---|---|
| 已有 P1 | `BP/settings.rs:1107-1129` 先构造共享业务行；`:1294-1297` 的默认皮肤 early return 只阻止后续 Steam 改造。Remote Play 的库行、下载失联默认值在此前就生成（P1-04/03）。 | 用两皮肤跑 **同一假后端状态**：pending/unavailable 保留语义与原行 ID；不复制 Steam 的行序/间距。不要把已经证明的文案问题夸成样式泄漏。 |
| 中，条件风险 | 设置右侧焦点 `BP/settings.rs:974-986,2573` 先保 ID，否则取原序最近有效项；新增/删除可操作行可能移动当前焦点。Steam-only 蓝牙入口在 `:1294-1297,1315-1322` 之后，下载排序也受 `:1817-1820` 约束。 | 缓存到期和扩展消失后方向键不落到说明行；换皮肤后保留合法焦点，不跳至顶栏。静态未证实默认皮肤实际画出 Steam 焦点框。 |
| 低，已有隔离 | `BP/settings.rs:442-454` 只在 Steam 普通入口初始化到 System，旧皮肤切至 Display 接回 Accessibility；`:898-912` 明确旧布局；`:1085-1100` 的 1920/1080 是比例归一化，Steam launcher、非游戏态、无高对比/文字缩放条件另行判断。 | 1280×720、1920×1080、窄屏/放大字体/高对比同时覆盖；不要将参考分辨率变为“精确相等才能显示语义”。`BP/settings/gap1a.rs:453-468` 的分类语义与参考几何分开。 |
| 低，已有隔离 | 默认底栏高度选既有路径 `BP/mod.rs:1372-1377,3344-3354`；失焦补位只对 Steam 取顶栏搜索，默认走当前 tab：`:3499-3506`。Steam footer 实现在 `BP/steam_ui/chrome.rs:64,1805,1897`，不证明默认必经它。 | 切换皮肤/返回/手柄肩键后比较 footer 绑定和可见范围。`BP/mod.rs:5509-5513,5531-5535`、`BP/settings/tests.rs:80-85,705` 已有静态测试锚点，本轮未运行。 |
| 低，测试/枚举几何 | `BP/steam_ui/general_fold.rs:106-113` 在可用尺寸和比例上决策；`BP/settings/display.rs:530` 是可选显示模式；`BP/system/dock_profile.rs:3,522` 是设备文档/归一化。 | 不建议全仓替换 1920/1080；几何命中详见附录 A。未在上述核对路径中证实“只允许正好 1920×1080”的业务门，不是动态或全仓形式证明。 |

## Wave 7：互斥所有权（计划，不在本批实施）

| 工单/级别 | 独占写文件（没有路径交集） | 完成门 |
|---|---|---|
| A · P0-01 | `BP/mod.rs`、`apps/desktop/src/builtin/settings_account.rs` | 原有家庭管理子页接收手柄；刷新一次、一键取消、焦点回到入口；不触发任何未经确认的管理写操作。仅在确有必要时由 A 单独取得 `BP/screens.rs`。 |
| B · P1-01 | `BP/settings/security.rs` | 四个策略写入和 lock 保存的成功/失败回执可区分；不可因报错而解除当前保护。 |
| C · P1-02 | `BP/settings/cloud_readout.rs` | 离线保留 pending，Check 不可点；重新可用才出现可操作项；账号代际校验保留。 |
| D · P1-03 | `BP/settings/downloads.rs` | 缺扩展时无虚假状态/空操作；独立 AppFlags 正常；正常扩展的数据、回执不变。 |
| E · P1-04 | `BP/remote_play.rs`、`BP/settings/gap1a.rs`、`BP/settings/account.rs`，**E 独占公共翻译资源** | 所有受支持语言、两入口同一只读契约；无焦点/假开关；需要的公共翻译键由 E 集中合入，其他工单先复用已有键或交键清单。 |
| F · P1-05 | `BP/settings/game_input.rs`、`BP/settings/controller.rs` | 持久化失败时读数不变并给出反馈；保留每游戏覆盖与全局继承。 |
| G · P1-06 | `BP/settings/notifications.rs` | 写入失败可见，区分首启及损坏；只有真实成功才展示跨会话持久状态。 |
| H · P2-01 | `BP/odin.rs` | 证明三包装没有生成或条件入口后再删/接；无需改动 overlay 与菜单。 |
| I · P2-02 | `crates/client/src/pads/emulation.rs` | 保留对 F 的现有签名；四品牌与 ID 不变，去掉重复映射即止。 |

共用 `BP/settings.rs`、平台 backend 与大测试模块**不分给并行工单**，单项测试放所属模块或各自命名的测试文件；若发现必须修改共享文件，汇总到串行集成人而不是两边同时改。验收表是下一波计划，不是本轮测试结果。

## 附录 A：逐文件索引与可复算统计

本基线 Big Picture：**200 个 Rust 文件、276,224 行**；另外逐项核对 **13 个直接跨层文件**。词面表还记录串在同一行的 1920/1080（前后次序均计，允许间隔至多 14 个字符），区别于宽高分别在不同行的判断。每类按命中行数去重，跨类不去重。D=单项属性，I=文件/模块内部属性；未将 cfg_attr 和混合 lint 列表误计为单项字面形式。

| 范围 | mock M | placeholder P | TODO T | FIXME F | bi( B | reference_mode R | #![allow(dead_code)] I | #[allow(dead_code)] D | 宽高 G | unimplemented! U |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| BP 受控源码 | 69 | 108 | 0 | 0 | 0 | 0 | 0 | 221 | 281 | 0 |
| 跨层选定文件 | 61 | 1 | 0 | 0 | 0 | 0 | 0 | 5 | 1 | 0 |

下表的行为锚点是定位入口，不证明已编译或已执行；D、G 逐文件给出全部命中行；M/P/T/F 原文见附录 B。已有测试的名字只作为定位锚点。

| 文件 | 总行数 | 行号:符号（入口或声明） | D：单项抑制 | G：参考尺寸 | 其他命中（类:行） |
|---|---:|---|---|---|---|
| `BP/activate_product.rs` | 1016 | 101:move_focus；186:field_focused | — | — | — |
| `BP/chat_drafts.rs` | 949 | 701:no_delayed_dispatch_or_whitespace_draft；9:is_disallowed_control | — | — | — |
| `BP/cloud_conflict.rs` | 2234 | 410:can_apply；427:move_focus | — | — | M:714 |
| `BP/collections.rs` | 990 | 787:device_group_anchors_the_activated_row_even_if_focus_lags；32:discard_editor | — | — | — |
| `BP/color_pass.rs` | 1459 | 1067:tier1_ctm_dispatch_and_warm_channel_ordering；36:set_live_output_hdr_active | — | — | — |
| `BP/focus.rs` | 1723 | 1014:pause_frame_clears_transient_input_and_preserves_focus；1038:touch_tap_recovers_visible_gamepad_focus_on_very_next_directional_input | — | — | — |
| `BP/focus_arbitrator.rs` | 743 | 180:requires_default_focus；224:active_game_for_focus_restore | — | — | — |
| `BP/frame_pacer.rs` | 622 | 12:projected_output_excess；54:bit | — | — | — |
| `BP/game_language.rs` | 786 | 323:deliberate_activate；703:game_language_requires_a_stable_visit_before_applying | — | — | — |
| `BP/gap8.rs` | 250 | 197:w198_downloads_w12_host_focus_sequence_and_unknown_rows；15:fit | — | — | — |
| `BP/handoff.rs` | 430 | 312:same_batch_focus_loss_and_b_never_accept_a_switch；27:press | — | — | — |
| `BP/identity.rs` | 277 | 173:family_copy_rejects_ambiguous_or_incomplete_snapshots；7:viewer | — | — | — |
| `BP/input.rs` | 2769 | 68:pad_focus_changed；1546:reattached_pad_blocks_both_reports_of_held_quick_access | — | — | — |
| `BP/login.rs` | 2167 | 147:form_qr_refresh_id；1838:qr_form_fits_refresh_and_saved_account_buttons_in_short_views | — | — | P:918,943 |
| `BP/manage.rs` | 2540 | 2268:apply_uninstall_focus；2300:uninstall_confirm_keeps_focus_and_scroll_without_jumping_to_top | — | — | M:1027 |
| `BP/manage/family_copy.rs` | 1012 | 735:membership_change_blocks_old_selection_until_same_owner_refresh；936:family_copy_requires_a_distinct_confirmation_of_the_same_snapshot | — | — | — |
| `BP/manage/install.rs` | 721 | 518:install_target_focus_does_not_substitute_another_drive；15:install_safety_margin | — | — | — |
| `BP/manage/move_ui.rs` | 1128 | 129:run_move_preflight_with_probe；363:retry_probe | — | — | — |
| `BP/manage/progress.rs` | 767 | 32:transition；48:shows_progress_bar | — | — | — |
| `BP/manage/retry.rs` | 781 | 229:note_retry_dispatched；25:classify_failure | — | — | — |
| `BP/manage/runtime_ui.rs` | 1275 | 86:ensure_snapshot；64:clear | — | — | — |
| `BP/menu.rs` | 3671 | 156:review_snapshot；332:capture_parent_focus | — | 2410,2471,2483,2499,3477,3661 | — |
| `BP/mod.rs` | 6155 | 666:apply_focus_event；687:sync_modal_focus_arbitration | — | 4951–4952,4955,4962,4965,5476 | — |
| `BP/nav_sound.rs` | 872 | 669:rate_limiter_debounces_rapid_focus_moves_without_blocking_actions；60:allows_playback | — | — | — |
| `BP/odin.rs` | 3119 | 116:should_apply_game_virtual_target；2665:left_menu_guide_x_switches_once_without_bare_x_and_returns_game_focus | 1201,1214,1220 | 27 | — |
| `BP/odin/bridge.rs` | 803 | 36:new；40:is_live | — | — | — |
| `BP/odin/controller_target.rs` | 997 | 944:deck_game_apply_has_one_standard_pad_without_rewriting_restore_snapshot；61:id_str | — | — | — |
| `BP/odin/damage.rs` | 252 | 13:fnv_write；20:scene_hash | 79,81 | — | — |
| `BP/odin/game_keyboard.rs` | 1966 | 49:key；74:fmt | — | 1097–1098,1148,1181,1290 | P:230,252,270,280,292,305 |
| `BP/odin/gate.rs` | 1962 | 1448:guide_a_and_guide_x_pre_map_repress_and_drain_timeout_never_duplicate_or_trap_focus；37:from_action | 95 | — | — |
| `BP/odin/language_probe.rs` | 348 | 216:language_probe_crosses_launch_options_then_returns_through_the_same_link；239:language_probe_interrupted_move_is_consumed_without_replay | — | 311 | — |
| `BP/odin/pinyin_probe.rs` | 253 | 66:enable_probe_layouts；175:pinyin_probe_replays_all_stages_through_the_keyboard_without_submitting | — | — | — |
| `BP/odin/plumber.rs` | 1559 | 179:from_snapshot；53:digest | 98,111,122,131,137,145,153,177 | — | M:514,681,730,761,951,953 |
| `BP/odin/plumber/tests.rs` | 556 | 450:w2a_simultaneous_guide_first_uses_snapshot_and_emits_only_after_ack；29:name | — | — | M:11,67,91,100,106–107,114,132,173,210,242,252,268,391,422 |
| `BP/odin/target_evdev.rs` | 324 | 34:from_dbus_type；46:matches | — | — | — |
| `BP/osk.rs` | 6431 | 353:retire_word_focus；656:reset_focus | — | 6355 | P:1411,1420,1429,1442,3437,5951 |
| `BP/osk_prefs.rs` | 627 | 552:disk_atomic_persistence_round_trip_clamping_and_fallback；57:display_name_en | — | — | — |
| `BP/paint.rs` | 1128 | 156:steam_focus_ring_animated；887:steam_skin_focus_ring_uses_crisp_white_without_aurora_halo | 68 | — | P:497 |
| `BP/perf_hud_layout.rs` | 1348 | 998:sample_snapshot；63:from_profile_level | — | 986,1196,1200,1209,1318 | — |
| `BP/pin_modal.rs` | 1657 | 269:set_persist_path；1322:digit_entry_caps_at_six_and_moves_focus_to_confirm | — | — | — |
| `BP/pinyin.rs` | 1172 | 978:spelling_snapshot_roundtrips_and_clamps_oversized_input；27:is_pinyin_vowel | — | — | — |
| `BP/profile.rs` | 3941 | 592:set_focus；599:boundary_pagination_focus | — | — | — |
| `BP/quick_access.rs` | 5387 | 441:system_focus；552:active_focus | — | 2240,2372,2556,2630,2767,5105,5195,5225,5272,5325 | — |
| `BP/quick_access/app_volume_target.rs` | 961 | 875:qam_per_app_volume_worker_checks_current_identity_and_never_crosses_backends；38:numeric_id | — | — | — |
| `BP/quick_access/chord_bridge.rs` | 196 | 158:repeat_fullscreen_suppressed_under_sway_kwin_or_unfocused；45:menu_controller_env | — | — | — |
| `BP/quick_access/color.rs` | 536 | 22:from_process_env；60:availability_from_panel | — | — | — |
| `BP/quick_access/decky.rs` | 2744 | 778:subpage_default_focus；950:picker_refresh | — | — | — |
| `BP/quick_access/decky/bundle.rs` | 1331 | 60:fmt；103:fmt | 25,27,53,55,81,111,178,192,542,759 | — | — |
| `BP/quick_access/decky/collection_preview.rs` | 964 | 21:is_npu_plugin_name；49:normalize_collection_name | 10,12,16,18,60,185,195,202,209,222,231,245,253,259,269,278,295,308 | — | — |
| `BP/quick_access/decky/context.rs` | 2435 | 391:account_snapshot；432:main_running_app_from_snapshot | 897,907,914,953,965,974,984,1007,1040,1048,1190,1202,1212 | 1661–1662,2110,2200 | — |
| `BP/quick_access/decky/grants.rs` | 2568 | 2316:odin3_npu_power_0_1_1_rejects_write_grants_even_with_tampered_persisted_records；2510:p01b_08_and_p09b_10_upgrade_and_outbound_report_methods_cannot_be_persisted | 67,151,165,347,367,374,596,613,718 | — | — |
| `BP/quick_access/decky/health_guard.rs` | 737 | 485:quarantine_persists_after_window_until_manual_reset；66:new | — | — | — |
| `BP/quick_access/decky/host.rs` | 2160 | 1171:consent_is_revoked_without_a_draw_and_cannot_activate_the_picker；1264:cancelled_touch_cannot_activate_the_nearest_edge_button | 53 | — | — |
| `BP/quick_access/decky/host/runtime.rs` | 5049 | 225:refresh_collections_snapshot；302:parse_decky_backend_args | 646,1118 | — | — |
| `BP/quick_access/decky/host/shortcuts.rs` | 2628 | 77:client_message；105:is_owned_by | 109,118,129,546,576 | — | — |
| `BP/quick_access/decky/host/touch.rs` | 329 | 20:new；29:beyond_slop | — | — | — |
| `BP/quick_access/decky/inventory.rs` | 419 | 306:manifest_is_not_evidence_of_a_running_backend；359:saved_order_persists_user_order_and_merges_new_plugins_at_end | — | — | — |
| `BP/quick_access/decky/loader.rs` | 807 | 160:is_read_only_probe_route；68:new | 169,318 | — | — |
| `BP/quick_access/decky/loader/manage.rs` | 927 | 590:is_allowlisted_backend_route；594:validate_backend_call | — | — | — |
| `BP/quick_access/decky/loader/manage/tests.rs` | 696 | 274:enable_disable_and_reload_require_matching_event_and_readback；315:stale_plan_or_failed_native_gate_never_dispatches | — | — | M:106 |
| `BP/quick_access/decky/loader/standard.rs` | 1572 | 141:validate_allowlisted_backend_route；1103:classify_failure_distinguishes_all_d02_loader_states_without_probes | 186,222,373,414,419,427,472,602 | — | — |
| `BP/quick_access/decky/loader/standard/tests.rs` | 923 | 83:require_unique_active_modern_backend_and_matching_version；356:closing_the_view_during_preflight_prevents_dispatch_even_with_a_live_caller | — | — | M:220,862 |
| `BP/quick_access/decky/local_bridge.rs` | 1528 | 89:is_allowlisted_root_clash_plugin；96:loopback_policy_for_plugin | 38,40,42,57,64,73,107,116,183,217,269,278,311,331,351,380,429 | — | — |
| `BP/quick_access/decky/local_bridge/declaration.rs` | 411 | 30:as_str；72:wine_cellar | — | — | — |
| `BP/quick_access/decky/local_bridge/manager.rs` | 2226 | 1396:verify_backend；2045:fixture_backend_state | — | — | — |
| `BP/quick_access/decky/local_bridge/procfs.rs` | 1194 | 845:accepts_a_verified_loader_owned_backend_and_returns_identity；983:inherited_environment_on_the_backend_or_another_plugin_chain_is_not_enough | — | — | — |
| `BP/quick_access/decky/local_bridge/protocol.rs` | 859 | 651:unsafe_or_malformed_backend_fields_are_rejected；73:inert_text | — | — | — |
| `BP/quick_access/decky/local_bridge/wine_cellar.rs` | 2273 | 145:locks_qam_focus；804:compat_tools_snapshot | 37,124,284,291,303,311,319,328,350,357,365,394,408,601,669,1084,1117,1194,1214 | — | — |
| `BP/quick_access/decky/management.rs` | 3269 | 600:input_focused；607:window_focused | — | — | — |
| `BP/quick_access/decky/management/controls.rs` | 1330 | 69:selected_id；73:grant_id | — | — | — |
| `BP/quick_access/decky/management/staging.rs` | 4119 | 2735:install_preview_and_commit_persists_state_and_cleans_cancelled_stage；69:arm_save_failure | — | — | M:2651,2656,2686,2761,2801,2871,3090,3344,3543,3645,3711,3774 |
| `BP/quick_access/decky/management/tests.rs` | 290 | 72:queued_reload_requires_manual_refresh_after_return；87:failed_refresh_keeps_uncertain_change_across_reentry | — | — | — |
| `BP/quick_access/decky/redaction.rs` | 1152 | 139:total；146:merge | 835 | — | M:1145–1146；P:456,506 |
| `BP/quick_access/decky/renderer.rs` | 1514 | 9:http_stream_chunk_command；22:http_stream_close_command | 74,95 | — | — |
| `BP/quick_access/decky/services.rs` | 2194 | 1122:parse_decky_backend_call；1725:metadata_and_pins_together_obey_the_snapshot_budget_and_never_replace_existing_data | 16,18,20,22,24,26,39,369,380,389,861,904,922,981,1211,1392 | 1596,1804,1807 | P:270 |
| `BP/quick_access/decky/theme_bridge.rs` | 786 | 504:generate_gamepad_focus_polyfill_js；643:high_contrast_bumps_focus_outline_and_ring_contrast | — | — | — |
| `BP/quick_access/framegen_status.rs` | 752 | 70:default；95:from_process_env | 18,21,24,27,29,35,38,46,59,82,94,107,124,137,150,218,229,237,247,348,353,376,448,463 | — | P:643 |
| `BP/quick_access/host_controls.rs` | 1420 | 192:airplane_snapshot_unchanged；1123:focus_transitions_resettle_once_without_resetting_stable_focus | — | 822,1239,1325 | P:122,147–148 |
| `BP/quick_access/perf_profile.rs` | 2426 | 771:poll_conflict_probe；809:begin_conflict_probe | — | 1368 | — |
| `BP/quick_access/perf_status.rs` | 3685 | 983:classify_drm_scanout_probe；994:classify_live_planes_probe | 54,99,117,150,177,182,187,193,375,1386 | 863,866,963,2108,3183–3184,3190–3191,3196–3197,3201,3207–3208,3213–3214,3216,3219,3223,3229,3234,3242–3243,3248,3251,3258,3261,3286,3299–3300,3302,3650,3657,3664 | — |
| `BP/remote_play.rs` | 170 | 38:is_remote_play_category；49:has_remote_play | — | — | — |
| `BP/screens.rs` | 11257 | 1827:folder_probe_path；3506:folder_probe_path_resolves_music_dir_for_pics_soundtracks | — | — | P:7340 |
| `BP/screens/broadcasts.rs` | 748 | 147:resolve_broadcast_focus；554:broadcast_open_anchors_activated_row_even_when_focus_was_stale | — | — | P:412 |
| `BP/screens/chat_emoticons.rs` | 689 | 301:apply_cell_focus_ring；655:steam_skin_emoticon_cell_suppresses_outer_ring_only_when_steam_and_focused | — | — | M:31 |
| `BP/screens/chat_history.rs` | 1335 | 325:default_friend_focus_target；1199:empty_send_guard_privacy_redaction_caret_and_default_friend_focus | 9,11,37,72,82,94,107,122,143,159,200,221,274,308,351,376,384,395 | — | P:349,352,355,367 |
| `BP/screens/chat_invites.rs` | 1098 | 323:owns_focus；338:restore_focus_after_invite | 97 | — | — |
| `BP/screens/community_news.rs` | 840 | 194:resolve_post_focus；758:community_news_anchors_activated_row_and_falls_back_to_neighbor_after_refresh | — | — | — |
| `BP/screens/controller_gap9.rs` | 308 | 258:w196_gap9_live_focus_skips_disabled_rows_and_entry_press_does_not_write；22:action | — | — | — |
| `BP/screens/controller_gap9_rules.rs` | 142 | 29:enabled；47:row | — | — | — |
| `BP/screens/controller_layout.rs` | 4107 | 748:template_snapshot_badge；765:apply_template_snapshot | — | — | P:897,1274 |
| `BP/screens/controller_layout/gap10_press.rs` | 413 | 352:w196_gap10_focus_is_not_confirmation_and_entry_press_cannot_bleed_through；23:supported | — | 271,360 | — |
| `BP/screens/controller_layout/view_only.rs` | 350 | 52:from_snapshot；311:m5_view_layout_real_painter_only_returns_back_and_keeps_snapshot_intact | — | — | — |
| `BP/screens/controller_templates_preview.rs` | 443 | 363:m5_templates_readonly_real_builtin_preview_back_preserves_exact_return_focus；26:live_origin | — | — | — |
| `BP/screens/controller_view.rs` | 477 | 18:label；78:reset | — | — | — |
| `BP/screens/download_queue.rs` | 892 | 594:no_confirm_on_open_direction_change_or_unfocused_press；828:confirm_buttons_suppress_outer_ring_only_in_steam_skin_when_focused | — | — | — |
| `BP/screens/gap11_r5.rs` | 772 | 691:w196_gap11_preview_slider_and_persistent_track_emit_distinct_actions；743:w196_gap11_keyboard_focus_and_selection_use_the_same_keycap | — | 696,746 | — |
| `BP/screens/gap11_timing.rs` | 214 | 34:weight；48:key_space | — | — | — |
| `BP/screens/gap16_facets.rs` | 69 | 10:count；15:toggle_category | — | — | — |
| `BP/screens/library_search.rs` | 1274 | 32:next；37:localized_label | — | — | — |
| `BP/screens/media.rs` | 4036 | 1259:shot_focus_id；1400:restore_focus | 1434,1471,1486 | 3181 | — |
| `BP/screens/runtime_choice.rs` | 911 | 179:can_apply；685:resolved_alias_is_selected_without_rewriting_it_and_changes_invalidate_apply | — | — | — |
| `BP/screens/support.rs` | 572 | 93:restore_focus_after_consent；489:local_support_navigation_and_consent_dismissal_keep_stack_and_focus_clean | — | — | — |
| `BP/screens/workshop.rs` | 2527 | 2360:list_focus_preservation_falls_back_to_neighbor_on_refresh_and_back_navigation；28:label | — | — | — |
| `BP/search_rank.rs` | 924 | 46:new；101:is_empty | — | — | — |
| `BP/settings.rs` | 2703 | 974:resolve_row_focus；257:save_json_atomic | — | — | — |
| `BP/settings/account.rs` | 538 | 20:clamp_bp_scale；29:clamp_scroll_speed | — | — | — |
| `BP/settings/cloud_readout.rs` | 152 | 7:rows；77:info | — | — | — |
| `BP/settings/controller.rs` | 669 | 492:hub_focus；634:controller_refresh_row | — | — | — |
| `BP/settings/controller_wizard.rs` | 340 | 39:read_only；43:allows_panel | — | — | — |
| `BP/settings/display.rs` | 940 | 761:start_panel_cal_probe；777:spawn_panel_refresh | — | 530,662 | — |
| `BP/settings/downloads.rs` | 1081 | 584:start_storage_probe；983:apply_storage_transition_focus | — | — | — |
| `BP/settings/dropdowns.rs` | 1642 | 451:restore_skin_row_focus；506:restore_osk_position_row_focus | — | — | — |
| `BP/settings/family_readout.rs` | 483 | 75:begin_refresh；433:w2b_family_refresh_is_online_owner_scoped_and_rate_limited | — | — | — |
| `BP/settings/game_input.rs` | 1014 | 836:per_game_virtual_controller_store_persists_in_aurora_json_and_isolates_games；15:is_zh | — | — | — |
| `BP/settings/gap1a.rs` | 976 | 18:gap1b_cards；24:heading_scrolls | — | 16,498 | — |
| `BP/settings/gap3.rs` | 1061 | 138:restore_legacy_focus；662:w195_gap3_compact_fallback_replaces_only_full_page_focus_ids | — | 697 | P:1020 |
| `BP/settings/gap7.rs` | 92 | 12:hidden；24:at | — | 1 | — |
| `BP/settings/notifications.rs` | 716 | 7:load_notif_policy_from_disk；15:save_notif_policy_to_disk | — | — | — |
| `BP/settings/pad_details.rs` | 741 | 547:matching_names_keep_distinct_focus_keys_and_follow_snapshot_order；607:ambiguous_devices_never_share_detail_focus_or_test_targets | — | — | — |
| `BP/settings/pad_test.rs` | 1621 | 827:focus_refresh；1576:gyro_calibration_transitions_idle_sampling_completed_and_persists_bias | — | — | — |
| `BP/settings/pad_test/display.rs` | 672 | 584:device_subtitle_omits_empty_backend_and_zero_vid_pid；19:sanitize_axis | — | — | — |
| `BP/settings/pad_test/tests.rs` | 785 | 80:back_requires_a_release_on_each_attached_controller；301:wake_drops_the_old_test_and_cache_without_stealing_unrelated_focus | — | 264 | — |
| `BP/settings/power.rs` | 359 | 16:power_rows；289:save_power_sleep_policy_and_signal | — | — | — |
| `BP/settings/security.rs` | 190 | 4:family_readout_rows；42:family_pin_rows | — | — | — |
| `BP/settings/system.rs` | 2138 | 1073:start_audio_probe；1161:start_hardware_probe | — | — | — |
| `BP/settings/tests.rs` | 4136 | 235:w17_display_collapsed_root_shows_real_brightness_refresh_night_and_dock；811:m5_storage_details_host_selects_actual_second_row_and_restores_b_focus_scroll | — | 17,30,171,193,292,384,2374,2432,2464,2512,2574,2672,2766,3934,4044,4058,4102 | P:247 |
| `BP/shortcuts.rs` | 2361 | 1127:apply_shortcut_game_focus_ring；1463:shortcut_refresh_reveals_a_new_download_without_selecting_it | — | — | — |
| `BP/slot.rs` | 477 | 470:only_write_or_space_failures_allow_a_read_only_probe；24:default | — | — | — |
| `BP/startup_scheduler.rs` | 534 | 54:phase；71:default_stagger_offset_ms | — | — | — |
| `BP/steam_skin.rs` | 673 | 374:relative_luminance；375:channel | — | — | P:301 |
| `BP/steam_skin_controller.rs` | 1833 | 63:sanitize_scale；72:rect_is_valid | — | 1584 | — |
| `BP/steam_skin_modals.rs` | 291 | 13:sanitize_scale；21:rect_is_finite | — | — | — |
| `BP/steam_skin_osk.rs` | 414 | 56:default；64:for_preset | — | — | — |
| `BP/steam_skin_overlay.rs` | 1811 | 1412:overlay_focus_target_step_wraps_all_11_targets；21:rect_is_finite | — | — | P:499 |
| `BP/steam_skin_panels.rs` | 484 | 413:w20_qam_compact_rail_and_focus_keep_their_original_limits；44:default | — | 384 | — |
| `BP/steam_skin_settings.rs` | 1205 | 878:settings_hit_targets_focus_contrast_and_painters；1196:display_focus_rows_never_move_the_header_or_leave_the_viewport | — | 989,1017,1067,1159,1197 | — |
| `BP/steam_skin_store_extra.rs` | 1723 | 67:sanitize_scale；75:rect_is_valid | — | 1540,1543,1648 | — |
| `BP/steam_skin_switch.rs` | 797 | 471:set_skin_and_apply_style；483:set_skin_and_apply_ctx | — | — | — |
| `BP/steam_skin_views.rs` | 2244 | 133:paint_focus_glow_ring；52:rect_is_finite | — | 72,1895,1990,1994,2000,2172 | P:49,663,862,1242,1848,1988 |
| `BP/steam_ui/chrome.rs` | 3066 | 1681:w195_gap6_library_f9_tracks_focus_without_a_dead_slot；33:top_search_id | — | 1398,1603,2112,2189,2253,2293,2306,2326,2339,2367–2368,2408,2452–2453,2721,2750 | P:121,469,583,597,612,629,1338,2064,2344 |
| `BP/steam_ui/controller.rs` | 619 | 171:overview_entry_focus；445:controller_status_requires_an_observed_snapshot_and_suppresses_metadata_glyphs | — | — | — |
| `BP/steam_ui/detail.rs` | 4397 | 2603:w30_odin_install_has_a_solid_focused_face_and_unchanged_real_action_target；2777:w195_gap14_demo_card_and_real_post_keep_separate_focus_and_actions | — | 2607,2675,2760,2780,2824,2858,2886,3010,3059,3117,3193,3278,3458,3504,3590,3876,3974 | P:1551 |
| `BP/steam_ui/game_menus.rs` | 6251 | 1770:uninstall_pending_focus_key；4824:w20_gear_uninstall_reaches_cancel_first_dialog_after_open_and_initial_refresh | — | 1166,4572,4748,5079,5348,5469,5868 | M:2484 |
| `BP/steam_ui/gap14.rs` | 480 | 21:reference；27:strip | — | 466 | — |
| `BP/steam_ui/gap14_rules.rs` | 117 | 3:pinned_top；8:collection_body_top | — | — | — |
| `BP/steam_ui/gap15.rs` | 369 | 295:responsive_shelves_keep_focus_on_the_ragged_last_row；22:pack | — | — | — |
| `BP/steam_ui/gap15_rules.rs` | 270 | 225:w196_gap15_cover_reveal_tracks_focus_and_does_not_accumulate_on_repeat；24:fit | — | — | — |
| `BP/steam_ui/gap16_filter.rs` | 818 | 28:id；31:title | — | — | — |
| `BP/steam_ui/gap16_home.rs` | 106 | 97:installed_entry_accepts_responsive_height_and_rejects_invalid_or_other_focus；22:picture_unit | — | 82 | — |
| `BP/steam_ui/gap5_geometry.rs` | 100 | 93:w194_gap5_wheel_and_focus_clamp_at_list_edges；8:reference_unit | — | 70,80,82 | — |
| `BP/steam_ui/gap5_picker.rs` | 98 | 8:unit；19:gap4_unit | — | 80 | — |
| `BP/steam_ui/gear_detail_profile.rs` | 40 | 3:caption；16:show_remove | — | — | — |
| `BP/steam_ui/general_fold.rs` | 495 | 356:w196_gap20_rail_to_overlay_focus_changes_ink_and_halo_not_layout；31:units | — | 371,377–378 | — |
| `BP/steam_ui/glyphs.rs` | 1238 | 68:colors；81:badge_colors | — | — | — |
| `BP/steam_ui/home.rs` | 5757 | 182:news_feed_focus；1573:home_focus_wash_rect | — | 54,2958,3015,3075,3123,3278,3315,3432,3471,3500,3578,3671,3722,3786,3908,3948,3980,4019,4066,4104,4155,4198,4262,4309,4353,4405,4449,4509,4563,4589,4617,4676,4731,4750,5418 | P:964,1013,1015,1751,1777,1781,1784,1793,1797,1799,2150,2288,2335,2399,2525,2665,4825,4893,4903,4908–4909,4912,4948,4959,4978,5100 |
| `BP/steam_ui/library.rs` | 6736 | 1516:recover_repacked_game_focus；1845:paint_cover_focus | — | 2918,2944,3946,3993,4072,4127,4214,4272,4381,5187,5504,5530,5568,5655,5683,5704,5722,5768,5798,5823,5861,5889,5910,5954,6166,6195,6518 | P:1750,1987,1998,2000,2027,2030,2054,2059,2061,2063,2067 |
| `BP/steam_ui/main_menu.rs` | 1047 | 680:w201_gap6_idle_draw_focuses_the_same_rect_it_paints；891:headless_draw_emits_zero_profile_or_exit_text_and_activates_rows | — | 665,681,731 | — |
| `BP/steam_ui/mod.rs` | 56 | 38:gap2_wide；44:gap2_settings_display | — | — | — |
| `BP/steam_ui/modals.rs` | 2552 | 241:entry_focus；1934:steam_uninstall_draw_uses_shared_shell_and_cancel_first_without_dispatch | — | 59,1961 | — |
| `BP/steam_ui/osk.rs` | 439 | 29:remap_face；42:cap_colors | — | — | — |
| `BP/steam_ui/primitives.rs` | 4423 | 390:sp_focus_frame；3025:tab_bar_flanks_lb_rb_and_activates_clicked_tab | — | 2982 | P:567,582,586–587,594,596,610,613,625,627,638,640,653,656,678,719,734,738,2887 |
| `BP/steam_ui/properties_rail_profile.rs` | 166 | 12:for_view；29:row_height | — | 127,137 | — |
| `BP/steam_ui/qam/activity.rs` | 1118 | 868:w27_notice_probe；19:matching_notice | — | 258,877,978,1009 | M:560–561,808,824,834,846,848,902,957,964,981,989,995,997,1016,1030,1036,1038–1039,1067,1087,1093,1100,1104 |
| `BP/steam_ui/qam/help.rs` | 405 | 42:face_badge；53:rows | — | — | — |
| `BP/steam_ui/qam/mod.rs` | 124 | 19:for_surface；33:px | — | 74,97 | — |
| `BP/steam_ui/qam/performance.rs` | 560 | 336:w13_battery_hero_paints_real_summary_and_secondary_readback_without_clipping；359:w22_qam_battery_hero_scales_ink_without_reflow_or_losing_readback | — | 361 | — |
| `BP/steam_ui/qam/quick_settings.rs` | 199 | 115:m4_quick_settings_dnd_intent_respects_active_focus_and_confirm；22:dnd_id | — | — | — |
| `BP/steam_ui/qam/rail.rs` | 743 | 272:begin_focus；658:m4_rail_actual_focus_frames_keep_normal_empty_and_steppable_routes_distinct | — | 187,481,545,583,620 | — |
| `BP/steam_ui/settings.rs` | 137 | 61:apply_transition_focus；29:is_open | — | — | — |
| `BP/steam_ui/settings_bluetooth_overview.rs` | 345 | 26:entry_id；30:back_id | — | — | — |
| `BP/steam_ui/settings_network_details.rs` | 470 | 324:m5_network_details_keeps_genuine_snapshot_values_and_hides_unmatched_routes；20:entry_id | — | — | — |
| `BP/steam_ui/settings_osk_position_dropdown.rs` | 804 | 15:theme_root_focus_id；19:root_focus_id | — | — | — |
| `BP/steam_ui/settings_pages.rs` | 309 | 232:w11_compact_captured_group_spacing_and_scroll_do_not_create_focus_targets；70:section | — | — | — |
| `BP/steam_ui/settings_skin_dropdown.rs` | 376 | 14:root_focus_id；18:title | — | — | — |
| `BP/steam_ui/settings_storage_details.rs` | 291 | 23:from_visible_row；30:root | — | — | — |
| `BP/steam_ui/settings_storage_top_apps.rs` | 304 | 13:row_key；30:measured_bytes | — | — | — |
| `BP/system.rs` | 1509 | 456:maybe_refresh_audio；46:battery_display | 1062,1252 | — | — |
| `BP/system/accessibility.rs` | 286 | 43:label_en；53:label_zh_cn | — | — | — |
| `BP/system/armada_power.rs` | 1541 | 1068:apply_persisted_charge_limit_blocking；1460:charge_limit_probe_handles_supported_unsupported_and_forbids_npu_path | — | — | — |
| `BP/system/audio_mixer.rs` | 1423 | 43:display_name；48:label_en | — | — | — |
| `BP/system/bluez_manager.rs` | 1135 | 55:is_blocked；89:new | — | — | — |
| `BP/system/clock_recovery.rs` | 1181 | 977:plain_http_probe_config_enforces_trusted_http_and_3s_timeout；1102:clock_guard_diagnose_and_atomic_persistence | — | — | — |
| `BP/system/controls.rs` | 2668 | 358:mixer_snapshot；381:wifi_snapshot | 131,141,153,155,157,159,206,208,210,495,505,517,1994,2017,2022 | — | — |
| `BP/system/controls/host.rs` | 1366 | 380:pulse_snapshot；745:read_mixer_snapshot | — | — | — |
| `BP/system/controls/tests.rs` | 1666 | 118:plug_change_between_snapshot_and_write_never_touches_new_default；135:inconsistent_or_incomplete_audio_snapshot_cannot_leave_a_stale_write_target | — | — | M:1504,1511,1592 |
| `BP/system/display_ergonomics.rs` | 1266 | 48:safe_min_visible_floor；74:new | — | — | — |
| `BP/system/dock_profile.rs` | 1125 | 851:failed_apply_and_detach_both_select_internal_without_power_commands；1106:atomic_disk_round_trip_persists_dock_profiles | — | 3,522,999,1052,1096,1116 | — |
| `BP/system/family_pin.rs` | 873 | 52:digit；61:is_valid | — | — | — |
| `BP/system/hardware_info.rs` | 954 | 848:power_sensor_readback；72:from_lang | 605,607 | — | — |
| `BP/system/net_diag.rs` | 1198 | 51:is_synchronized；101:is_waiting_for_ntp | — | — | — |
| `BP/system/net_diag/default_network_details.rs` | 256 | 46:configured_proxy；62:append_proxy_hint | — | — | — |
| `BP/system/notif_rules.rs` | 385 | 373:load_policy_from_path_reads_persisted_json_and_falls_back_on_missing；46:default_rule | — | — | — |
| `BP/system/panel_refresh.rs` | 982 | 380:parse_sway_get_outputs_refresh；427:parse_kscreen_doctor_outputs_refresh | — | 4,257,339,825–826,830,834,837–839,841,847–848,852,854–856,858,862,868 | — |
| `BP/system/power.rs` | 2607 | 533:set_focus；1881:confirmation_requires_a_loaded_idle_snapshot | — | — | — |
| `BP/system/process_guard.rs` | 458 | 37:is_allowed；42:blocked_reason | 12,28,36,41,69,156 | — | — |
| `BP/system/recording.rs` | 2746 | 330:warm_backend_probe；359:cached_backend_caps | — | — | P:2269,2350 |
| `BP/system/telemetry.rs` | 1236 | 30:parse；58:parse_power_mw | 186 | — | — |
| `BP/system/telemetry/tests.rs` | 672 | 4:minute_boundary_is_recomputed_across_midnight；10:bounded_retry_is_not_an_idle_timer | — | — | — |
| `BP/ui_motion.rs` | 855 | 124:cubic_bezier_steam_focus；719:cubic_bezier_steam_focus_endpoints_monotonicity_and_nan_safety | — | — | — |
| `BP/web_input.rs` | 970 | 900:cancel_clears_preedit_then_draft_and_lost_focus_swallows_submit；40:wipe_string | 32 | — | — |
| `apps/desktop/src/builtin/settings.rs` | 1530 | 221:pending_auto_apply；71:label | — | — | — |
| `apps/desktop/src/builtin/settings_account.rs` | 1587 | 58:default；85:family_owner | — | — | — |
| `apps/desktop/src/builtin/downloads.rs` | 2591 | 995:tv_apply；1776:confirmation_requires_same_account_mode_focus_frame_and_wake | — | — | — |
| `apps/desktop/src/offline_ui.rs` | 1019 | 21:pending_save_rows；29:pending_save_rows_for | — | — | M:782 |
| `apps/desktop/src/odin_resume.rs` | 1258 | 29:default；36:new | 276,328,369,378 | — | M:644,646–647,657 |
| `apps/desktop/src/overlay.rs` | 5763 | 1154:lost_window_focus；1429:game_has_focus | — | 2520 | — |
| `crates/client/src/launch/device_emulation.rs` | 1221 | 155:target_refresh_hz；695:active_state_snapshot | — | — | — |
| `crates/client/src/pads/emulation.rs` | 1057 | 50:label；59:label_localized | — | — | — |
| `crates/client/src/family.rs` | 1076 | 779:persona_fallback_detects_busy_lender_until_running_apps_snapshot_arrives；1026:account_switch_between_family_members_invalidates_scoped_value_and_running_snapshot | — | — | — |
| `crates/client/src/session.rs` | 8778 | 5631:send_chat_attachment；8199:confirmed_snapshot_updates_only_the_acked_stat_and_achievement_block | 1206 | — | — |
| `crates/client/src/account.rs` | 581 | 16:security；47:family | — | — | — |
| `crates/client/src/cloud.rs` | 3778 | 949:load_snapshot；989:save_snapshot | — | — | M:1388,1392,1399,1401,1441,1445–1446,1448,1450,1454–1455,1461,1463,1468,1471,1479,1492,1646–1647,2029–2030,2087,2125–2126,2144,2148,2151,2185–2186,2192–2193,2209,2217,3540–3545,3553,3556,3572,3575–3576,3578,3616,3644,3664–3665,3687–3689,3711–3712,3715,3718；P:347 |
| `crates/client/src/session/cloud_policy.rs` | 563 | 493:disabled_global_does_not_depend_on_the_current_library_snapshot；505:settings_refresh_preserves_current_work_but_revocation_is_final | — | — | — |

**BP 非 Rust 附带文件：** 以下已核对跟踪类型与大小，不假装已人工審讀字库每条词或检测二进制字体。

- `BP/pinyin/NOTICE.txt`，3,751 字节：字库/生成器或授权资料；不是运行期设置的后端。
- `BP/pinyin/extra.txt`，6,310 字节：字库/生成器或授权资料；不是运行期设置的后端。
- `BP/pinyin/generate.py`，9,291 字节：字库/生成器或授权资料；不是运行期设置的后端。
- `BP/pinyin/lexicon.txt`，1,914,212 字节：字库/生成器或授权资料；不是运行期设置的后端。
- `BP/steam_ui/sort_font_w52/DroidSansFallback-W52.ttf`，17,836 字节：字体资产/来源授权；不是手柄交互或后端。
- `BP/steam_ui/sort_font_w52/NOTICE-AOSP.txt`，10,885 字节：字体资产/来源授权；不是手柄交互或后端。
- `BP/steam_ui/sort_font_w52/SOURCE.md`，3,221 字节：字体资产/来源授权；不是手柄交互或后端。

## 附录 B：所有 mock/placeholder/TODO/FIXME 命中及处置类别

匹配不区分大小写；mock 和 placeholder 取子串（包括协议、资源名称），TODO/FIXME 取词边界。每行保留可定位的源码片段。分类是当前上下文的读法而不是运行结果；“单项复核”不视为确认缺陷。

| 源码:行 | 词 | 用途/处理 | 片段 |
|---|---|---|---|
| `BP/cloud_conflict.rs:714` | M | 显式 demo 例外，仍检查云状态；不用于证明正常账号有数据 | `let live = (!app.demo &#124;&#124; crate::demo::mock_cloud_active()) && crate::offline_ui::cloud_live(&app.state);` |
| `BP/login.rs:918` | P | 输入提示/样式/对应测试；不是网络数据 | `placeholder: &str,` |
| `BP/login.rs:943` | P | 输入提示/样式/对应测试；不是网络数据 | `super::osk::paint_single_line_field(p, inner, &shown_val, placeholder, w::font_semibold(21.0 * s), &f.t, f.now, active, caret, selected_all);` |
| `BP/manage.rs:1027` | M | 显式 demo 例外，仍检查云状态；不用于证明正常账号有数据 | `let live = (!f.app.demo &#124;&#124; crate::demo::mock_cloud_active()) && crate::offline_ui::cloud_live(&f.app.state);` |
| `BP/odin/game_keyboard.rs:230` | P | 输入提示/样式/对应测试；不是网络数据 | `field_placeholder: Color32,` |
| `BP/odin/game_keyboard.rs:252` | P | 输入提示/样式/对应测试；不是网络数据 | `field_placeholder: colors.key_secondary_text,` |
| `BP/odin/game_keyboard.rs:270` | P | 输入提示/样式/对应测试；不是网络数据 | `field_placeholder: t.text_faint,` |
| `BP/odin/game_keyboard.rs:280` | P | 输入提示/样式/对应测试；不是网络数据 | `themed.text_faint = self.field_placeholder;` |
| `BP/odin/game_keyboard.rs:292` | P | 输入提示/样式/对应测试；不是网络数据 | `placeholder: &str,` |
| `BP/odin/game_keyboard.rs:305` | P | 输入提示/样式/对应测试；不是网络数据 | `let g = p.layout(placeholder.to_string(), font.clone(), t.text_faint, inner.width());` |
| `BP/odin/plumber.rs:514` | M | 私有测试 bus 配置/隔离；验证实际读取仍看生产分支 | `mock: stock != STOCK_MAP,` |
| `BP/odin/plumber.rs:681` | M | 私有测试 bus 配置/隔离；验证实际读取仍看生产分支 | `mock: bool,` |
| `BP/odin/plumber.rs:730` | M | 私有测试 bus 配置/隔离；验证实际读取仍看生产分支 | `mock: stock != STOCK_MAP,` |
| `BP/odin/plumber.rs:761` | M | 私有测试 bus 配置/隔离；验证实际读取仍看生产分支 | `if self.mock {` |
| `BP/odin/plumber.rs:951` | M | 私有测试 bus 配置/隔离；验证实际读取仍看生产分支 | `// The private-bus mocks must not inspect the host's input devices.` |
| `BP/odin/plumber.rs:953` | M | 私有测试 bus 配置/隔离；验证实际读取仍看生产分支 | `if self.mock {` |
| `BP/odin/plumber/tests.rs:11` | M | 测试夹具/断言；不要改成运行时来源 | `const MOCK_MAP: &str = "version: 1\nkind: DeviceProfile\nname: Default\nmapping:\n- name: Mock\n  source_event:\n    gamepad:\n      button: LeftTop\n  target_events:\n  - gamepad:\n      button:` |
| `BP/odin/plumber/tests.rs:67` | M | 测试夹具/断言；不要改成运行时来源 | `s.yaml = MOCK_MAP.into();` |
| `BP/odin/plumber/tests.rs:91` | M | 测试夹具/断言；不要改成运行时来源 | `yaml: MOCK_MAP.into(),` |
| `BP/odin/plumber/tests.rs:100` | M | 测试夹具/断言；不要改成运行时来源 | `let lease = Lease::prepare(client, TAG, &digest(MOCK_MAP.as_bytes())).await?;` |
| `BP/odin/plumber/tests.rs:106` | M | 测试夹具/断言；不要改成运行时来源 | `let map = temporary(MOCK_MAP, TAG).unwrap();` |
| `BP/odin/plumber/tests.rs:107` | M | 测试夹具/断言；不要改成运行时来源 | `assert!(map.contains(MOCK_MAP.split_once("mapping:\n").unwrap().1));` |
| `BP/odin/plumber/tests.rs:114` | M | 测试夹具/断言；不要改成运行时来源 | `assert!(temporary(MOCK_MAP, "bad\ninput").is_err());` |
| `BP/odin/plumber/tests.rs:132` | M | 测试夹具/断言；不要改成运行时来源 | `panic!("mock device did not reach expected state")` |
| `BP/odin/plumber/tests.rs:173` | M | 测试夹具/断言；不要改成运行时来源 | `assert_eq!(final_state.yaml, MOCK_MAP);` |
| `BP/odin/plumber/tests.rs:210` | M | 测试夹具/断言；不要改成运行时来源 | `let stock = digest(MOCK_MAP.as_bytes());` |
| `BP/odin/plumber/tests.rs:242` | M | 测试夹具/断言；不要改成运行时来源 | `let stock = digest(MOCK_MAP.as_bytes());` |
| `BP/odin/plumber/tests.rs:252` | M | 测试夹具/断言；不要改成运行时来源 | `device.0.lock().unwrap().yaml = temporary(MOCK_MAP, "ffffffffffffffffffffffff").unwrap();` |
| `BP/odin/plumber/tests.rs:268` | M | 测试夹具/断言；不要改成运行时来源 | `.recover(lease.bus.clone(), &digest(MOCK_MAP.as_bytes()))` |
| `BP/odin/plumber/tests.rs:391` | M | 测试夹具/断言；不要改成运行时来源 | `assert_eq!(final_state.yaml, MOCK_MAP);` |
| `BP/odin/plumber/tests.rs:422` | M | 测试夹具/断言；不要改成运行时来源 | `mode: 0, path: PATH.into(), yaml: MOCK_MAP.into() };` |
| `BP/osk.rs:1411` | P | 输入提示/样式/对应测试；不是网络数据 | `placeholder: &str,` |
| `BP/osk.rs:1420` | P | 输入提示/样式/对应测试；不是网络数据 | `paint_single_line_selection(p, inner, text, placeholder, font, t, now, active, caret, selection);` |
| `BP/osk.rs:1429` | P | 输入提示/样式/对应测试；不是网络数据 | `placeholder: &str,` |
| `BP/osk.rs:1442` | P | 输入提示/样式/对应测试；不是网络数据 | `clip.text(pos2(inner.left(), inner.center().y), Align2::LEFT_CENTER, placeholder, font.clone(), t.text_faint);` |
| `BP/osk.rs:3437` | P | 输入提示/样式/对应测试；不是网络数据 | `// locale: these placeholder and spacing invariants hold in every locale.` |
| `BP/osk.rs:5951` | P | 绘制哨兵/测量，不是交互节点 | `if color == Color32::PLACEHOLDER {` |
| `BP/paint.rs:497` | P | 加载/绘制回退，不赋予后端成功含义 | `/// Static, battery-friendly loading placeholder for Big Picture (never spins an idle 30fps loop).` |
| `BP/quick_access/decky/loader/manage/tests.rs:106` | M | 测试夹具/断言；不要改成运行时来源 | `timeout(LIMIT_TEST, test).await.expect("private mock stalled");` |
| `BP/quick_access/decky/loader/standard/tests.rs:220` | M | 测试夹具/断言；不要改成运行时来源 | `timeout(Duration::from_secs(5), test).await.expect("mock stalled");` |
| `BP/quick_access/decky/loader/standard/tests.rs:862` | M | 测试夹具/断言；不要改成运行时来源 | `async fn wave4_supported_api_matrix_uses_verified_private_mock_sessions() {` |
| `BP/quick_access/decky/management/staging.rs:2651` | M | 测试夹具/断言；不要改成运行时来源 | `struct MockGrantStore {` |
| `BP/quick_access/decky/management/staging.rs:2656` | M | 测试夹具/断言；不要改成运行时来源 | `impl MockGrantStore {` |
| `BP/quick_access/decky/management/staging.rs:2686` | M | 测试夹具/断言；不要改成运行时来源 | `impl GrantStore for MockGrantStore {` |
| `BP/quick_access/decky/management/staging.rs:2761` | M | 测试夹具/断言；不要改成运行时来源 | `let store = MockGrantStore::new();` |
| `BP/quick_access/decky/management/staging.rs:2801` | M | 测试夹具/断言；不要改成运行时来源 | `let store = MockGrantStore::new();` |
| `BP/quick_access/decky/management/staging.rs:2871` | M | 测试夹具/断言；不要改成运行时来源 | `let store = MockGrantStore::new();` |
| `BP/quick_access/decky/management/staging.rs:3090` | M | 测试夹具/断言；不要改成运行时来源 | `let store = MockGrantStore::new();` |
| `BP/quick_access/decky/management/staging.rs:3344` | M | 测试夹具/断言；不要改成运行时来源 | `let store = MockGrantStore::new();` |
| `BP/quick_access/decky/management/staging.rs:3543` | M | 测试夹具/断言；不要改成运行时来源 | `let store = MockGrantStore::new();` |
| `BP/quick_access/decky/management/staging.rs:3645` | M | 测试夹具/断言；不要改成运行时来源 | `let store = MockGrantStore::new();` |
| `BP/quick_access/decky/management/staging.rs:3711` | M | 测试夹具/断言；不要改成运行时来源 | `let store = MockGrantStore::new();` |
| `BP/quick_access/decky/management/staging.rs:3774` | M | 测试夹具/断言；不要改成运行时来源 | `let store = MockGrantStore::new();` |
| `BP/quick_access/decky/redaction.rs:456` | P | 隐私遮盖，不是虚假数据；保留遮盖 | `fn redact_key_values(input: &str, keys: &[&str], placeholder: &str, count: &mut usize) -> String {` |
| `BP/quick_access/decky/redaction.rs:506` | P | 隐私遮盖，不是虚假数据；保留遮盖 | `out.push_str(placeholder);` |
| `BP/quick_access/decky/redaction.rs:1145` | M | 测试夹具/断言；不要改成运行时来源 | `let log = format_rpc_diagnostic("Sample\nPlugin", "sample_status", &args, Some("proxy_user=mock-user"));` |
| `BP/quick_access/decky/redaction.rs:1146` | M | 测试夹具/断言；不要改成运行时来源 | `for sample in ["demo-proxy-user", "demo-proxy-word", "testword", "mock-user", "\n"] {` |
| `BP/quick_access/decky/services.rs:270` | P | 注释排除无效选择，不能当已固定工具 | `/// placeholders, default selections, paths and removed tools are not pins.` |
| `BP/quick_access/framegen_status.rs:643` | P | 测试夹具/断言；不要改成运行时来源 | `fn localized_formatting_preserves_placeholders_and_default_guard() {` |
| `BP/quick_access/host_controls.rs:122` | P | 绘制哨兵/测量，不是交互节点 | `egui::Color32::PLACEHOLDER,` |
| `BP/quick_access/host_controls.rs:147` | P | 绘制哨兵/测量，不是交互节点 | `let label_full = p.layout_no_wrap(label.to_owned(), label_font.clone(), egui::Color32::PLACEHOLDER);` |
| `BP/quick_access/host_controls.rs:148` | P | 绘制哨兵/测量，不是交互节点 | `let detail_full = p.layout_no_wrap(detail.to_owned(), detail_font.clone(), egui::Color32::PLACEHOLDER);` |
| `BP/screens.rs:7340` | P | 内容过滤结论未定时留空图；保留这个状态 | `// Not checked against the content filter yet: a placeholder.` |
| `BP/screens/broadcasts.rs:412` | P | 广播预览不可用时的展示边界 | `// prevents a press on the placeholder from opening the first stream.` |
| `BP/screens/chat_emoticons.rs:31` | M | 表情名称，不是 mock 框架 | `"steammocking",` |
| `BP/screens/chat_history.rs:349` | P | 输入提示/样式/对应测试；不是网络数据 | `/// Scene 8 QoL: paint chat composer placeholder strictly clipped to ʼinnerʼ so` |
| `BP/screens/chat_history.rs:352` | P | 输入提示/样式/对应测试；不是网络数据 | `pub(super) fn paint_clipped_placeholder(` |
| `BP/screens/chat_history.rs:355` | P | 输入提示/样式/对应测试；不是网络数据 | `placeholder: &str,` |
| `BP/screens/chat_history.rs:367` | P | 输入提示/样式/对应测试；不是网络数据 | `placeholder,` |
| `BP/screens/controller_layout.rs:897` | P | 控制器示意/原生动作说明，不是另一套动作 | `/// sampled pixels or clickable placeholders; actual actions live in the side columns.` |
| `BP/screens/controller_layout.rs:1274` | P | 控制器示意/原生动作说明，不是另一套动作 | `// native-action placeholders using the active language at render time.` |
| `BP/settings/gap3.rs:1020` | P | 缺数据时不加补齐项；避免冒充硬件 | `// No placeholder for unavailable devices: the preceding card gap` |
| `BP/settings/tests.rs:247` | P | 测试夹具/断言；不要改成运行时来源 | `fn w17_expanded_display_has_every_real_original_color_control_no_placeholders() {` |
| `BP/steam_skin.rs:301` | P | 输入提示/样式/对应测试；不是网络数据 | `/// Top bar search placeholder / page title (ʼ15pxʼ, ʼmod 61651ʼ).` |
| `BP/steam_skin_overlay.rs:499` | P | 隐私遮盖，不是虚假数据；保留遮盖 | `/// Privacy redaction placeholders used when ʼhide_previewʼ is enabled on friend notifications.` |
| `BP/steam_skin_views.rs:49` | P | 隐私遮盖，不是虚假数据；保留遮盖 | `pub(crate) const PRIVACY_REDACTED_PLACEHOLDER: &str = "已隐藏消息内容";` |
| `BP/steam_skin_views.rs:663` | P | 隐私/媒体/输入的表现层或测试；注意固定文案与功能缺失不同 | `// Artwork placeholder card.` |
| `BP/steam_skin_views.rs:862` | P | 隐私遮盖，不是虚假数据；保留遮盖 | `PRIVACY_REDACTED_PLACEHOLDER.to_owned()` |
| `BP/steam_skin_views.rs:1242` | P | 输入提示/样式/对应测试；不是网络数据 | `// Input bar placeholder.` |
| `BP/steam_skin_views.rs:1848` | P | 隐私遮盖，不是虚假数据；保留遮盖 | `assert_eq!(redact_preview("一起打黑神话吗？", true), PRIVACY_REDACTED_PLACEHOLDER);` |
| `BP/steam_skin_views.rs:1988` | P | 隐私/媒体/输入的表现层或测试；注意固定文案与功能缺失不同 | `fn w43_media_decoded_texture_overrides_placeholder() {` |
| `BP/steam_ui/chrome.rs:121` | P | 输入提示/样式/对应测试；不是网络数据 | `pub search_placeholder: &'a str,` |
| `BP/steam_ui/chrome.rs:469` | P | 输入提示/样式/对应测试；不是网络数据 | `state.search_placeholder,` |
| `BP/steam_ui/chrome.rs:583` | P | 输入提示/样式/对应测试；不是网络数据 | `placeholder: &str,` |
| `BP/steam_ui/chrome.rs:597` | P | 输入提示/样式/对应测试；不是网络数据 | `// Clip the magnifier and placeholder to the actual white field.` |
| `BP/steam_ui/chrome.rs:612` | P | 输入提示/样式/对应测试；不是网络数据 | `placeholder,` |
| `BP/steam_ui/chrome.rs:629` | P | 输入提示/样式/对应测试；不是网络数据 | `&clipped, pos2(x, cy), Align2::LEFT_CENTER, placeholder,` |
| `BP/steam_ui/chrome.rs:1338` | P | 输入提示/样式/对应测试；不是网络数据 | `search_placeholder: t!("Search games"),` |
| `BP/steam_ui/chrome.rs:2064` | P | 输入提示/样式/对应测试；不是网络数据 | `search_placeholder: "Search games",` |
| `BP/steam_ui/chrome.rs:2344` | P | 输入提示/样式/对应测试；不是网络数据 | `state.search_placeholder = "Search games";` |
| `BP/steam_ui/detail.rs:1551` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `/// capture. Transparent placeholders do not contribute a false color.` |
| `BP/steam_ui/game_menus.rs:2484` | M | 显式 demo 例外，仍检查云状态；不用于证明正常账号有数据 | `let live = (!f.app.demo &#124;&#124; crate::demo::mock_cloud_active())` |
| `BP/steam_ui/home.rs:964` | P | 绘制哨兵/测量，不是交互节点 | `let candidate = p.layout_no_wrap(label.job.text.clone(), font, Color32::PLACEHOLDER);` |
| `BP/steam_ui/home.rs:1013` | P | 绘制哨兵/测量，不是交互节点 | `let label = p.layout_no_wrap(tab.label.to_string(), label_font.clone(), Color32::PLACEHOLDER);` |
| `BP/steam_ui/home.rs:1015` | P | 绘制哨兵/测量，不是交互节点 | `p.layout_no_wrap(n.to_string(), count_font.clone(), Color32::PLACEHOLDER)` |
| `BP/steam_ui/home.rs:1751` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `let placeholder = &#124;p: &Painter, shown: Rect&#124; {` |
| `BP/steam_ui/home.rs:1777` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `primitives::sp_capsule_card_with_placeholder(ui, rect, &urls, hit, style, s, placeholder)` |
| `BP/steam_ui/home.rs:1781` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `primitives::sp_capsule_card_with_placeholder(ui, rect, &urls, hit, style, s, placeholder)` |
| `BP/steam_ui/home.rs:1784` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `let paint_placeholder = &#124;p: &Painter, shown&#124; {` |
| `BP/steam_ui/home.rs:1793` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `placeholder(p, shown);` |
| `BP/steam_ui/home.rs:1797` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `primitives::sp_capsule_card_odin_idle_portrait(ui, rect, &primary, hit, style, s, paint_placeholder)` |
| `BP/steam_ui/home.rs:1799` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `primitives::sp_capsule_card_with_placeholder(ui, rect, &primary, hit, style, s, paint_placeholder)` |
| `BP/steam_ui/home.rs:2150` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `fn paint_art_placeholder(p: &Painter, rect: Rect, cr: CornerRadius) {` |
| `BP/steam_ui/home.rs:2288` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `paint_art_placeholder(&p, image, CornerRadius::ZERO);` |
| `BP/steam_ui/home.rs:2335` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `paint_art_placeholder(ui.painter(), r, cr);` |
| `BP/steam_ui/home.rs:2399` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `paint_art_placeholder(ui.painter(), img_rect, cr);` |
| `BP/steam_ui/home.rs:2525` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `paint_art_placeholder(ui.painter(), banner_rect, cr);` |
| `BP/steam_ui/home.rs:2665` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `paint_art_placeholder(ui.painter(), img_rect, cr);` |
| `BP/steam_ui/home.rs:4825` | P | 测试夹具/断言；不要改成运行时来源 | `fn home_placeholder_names_do_not_change_focus_label_band_or_card_bounds() {` |
| `BP/steam_ui/home.rs:4893` | P | 测试夹具/断言；不要改成运行时来源 | `let mut named_placeholders = vec![0; model.carousel.len()];` |
| `BP/steam_ui/home.rs:4903` | P | 测试夹具/断言；不要改成运行时来源 | `let mut inside_placeholder = false;` |
| `BP/steam_ui/home.rs:4908` | P | 测试夹具/断言；不要改成运行时来源 | `named_placeholders[card_i] += 1;` |
| `BP/steam_ui/home.rs:4909` | P | 测试夹具/断言；不要改成运行时来源 | `inside_placeholder = true;` |
| `BP/steam_ui/home.rs:4912` | P | 测试夹具/断言；不要改成运行时来源 | `if inside_placeholder {` |
| `BP/steam_ui/home.rs:4948` | P | 测试夹具/断言；不要改成运行时来源 | `assert!(named_placeholders.iter().all(&#124;&count&#124; count == 1), "{named_placeholders:?}");` |
| `BP/steam_ui/home.rs:4959` | P | 测试夹具/断言；不要改成运行时来源 | `fn home_capsule_drawn_texture_replaces_only_the_placeholder_name() {` |
| `BP/steam_ui/home.rs:4978` | P | 测试夹具/断言；不要改成运行时来源 | `"aurora::home-placeholder-test"` |
| `BP/steam_ui/home.rs:5100` | P | 测试夹具/断言；不要改成运行时来源 | `// including the placeholder gradient, the focus shadow,` |
| `BP/steam_ui/library.rs:1750` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `// not newly focused items, badges, headers, fewer-column galleries, or placeholders.` |
| `BP/steam_ui/library.rs:1987` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `let placeholder = &#124;p: &Painter, r: Rect&#124; {` |
| `BP/steam_ui/library.rs:1998` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `primitives::sp_capsule_card_odin_idle_portrait(ui, rect, urls, hit, style, s, placeholder)` |
| `BP/steam_ui/library.rs:2000` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `primitives::sp_capsule_card_with_art_spread(ui, rect, urls, hit, style, s, 0.0, placeholder)` |
| `BP/steam_ui/library.rs:2027` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `// The placeholder below resolves it independently of a pending portrait request.` |
| `BP/steam_ui/library.rs:2030` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `let placeholder = &#124;p: &Painter, shown: Rect&#124; {` |
| `BP/steam_ui/library.rs:2054` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `ui, rect, chain, hit, style, s, poster.spread, placeholder,` |
| `BP/steam_ui/library.rs:2059` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `// a ready portrait, so pending/placeholder/fallback art keeps its edge.` |
| `BP/steam_ui/library.rs:2061` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `primitives::sp_capsule_card_odin_idle_portrait(ui, rect, chain, hit, style, s, placeholder)` |
| `BP/steam_ui/library.rs:2063` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `primitives::sp_capsule_card_odin_library_idle_portrait(ui, rect, chain, hit, style, s, placeholder)` |
| `BP/steam_ui/library.rs:2067` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `ui, rect, chain, hit, style, s, poster.spread, placeholder,` |
| `BP/steam_ui/primitives.rs:567` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `///   with clean ʼ#23262e -> #141a21ʼ gradient placeholder if art is unloaded.` |
| `BP/steam_ui/primitives.rs:582` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `sp_capsule_card_with_placeholder(ui, rect, urls, hit, style, scale, &#124;_, _&#124; {})` |
| `BP/steam_ui/primitives.rs:586` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `/// placeholder. The callback never runs for artwork painted on this pass.` |
| `BP/steam_ui/primitives.rs:587` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `pub(super) fn sp_capsule_card_with_placeholder(` |
| `BP/steam_ui/primitives.rs:594` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `placeholder: impl FnOnce(&Painter, Rect),` |
| `BP/steam_ui/primitives.rs:596` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `sp_capsule_card_with_art_spread(ui, rect, urls, hit, style, scale, 0.0, placeholder)` |
| `BP/steam_ui/primitives.rs:610` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `placeholder: impl FnOnce(&Painter, Rect),` |
| `BP/steam_ui/primitives.rs:613` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `paint_capsule_card(ui, rect, urls, hit, style, scale, spread, CapsuleArtTreatment::Standard, placeholder)` |
| `BP/steam_ui/primitives.rs:625` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `placeholder: impl FnOnce(&Painter, Rect),` |
| `BP/steam_ui/primitives.rs:627` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `paint_capsule_card(ui, rect, urls, hit, style, scale, 0.0, CapsuleArtTreatment::OdinHomeIdle, placeholder)` |
| `BP/steam_ui/primitives.rs:638` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `placeholder: impl FnOnce(&Painter, Rect),` |
| `BP/steam_ui/primitives.rs:640` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `paint_capsule_card(ui, rect, urls, hit, style, scale, 0.0, CapsuleArtTreatment::OdinLibraryIdle, placeholder)` |
| `BP/steam_ui/primitives.rs:653` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `placeholder: impl FnOnce(&Painter, Rect),` |
| `BP/steam_ui/primitives.rs:656` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `ui, rect, urls, hit, style, scale, spread, CapsuleArtTreatment::DimmedLibrarySort, placeholder,` |
| `BP/steam_ui/primitives.rs:678` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `placeholder: impl FnOnce(&Painter, Rect),` |
| `BP/steam_ui/primitives.rs:719` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `// 3. Capsule artwork or its gradient placeholder, never both.` |
| `BP/steam_ui/primitives.rs:734` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `placeholder(p, shown);` |
| `BP/steam_ui/primitives.rs:738` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `// changing default/animation/placeholder edges on other calls.` |
| `BP/steam_ui/primitives.rs:2887` | P | 封面、颜色或加载回退/对应测试；不把占位计为已取得媒体 | `assert!(!idle_flat.is_empty(), "idle capsule must paint placeholder + shadow + keyline");` |
| `BP/steam_ui/qam/activity.rs:560` | M | 测试夹具/断言；不要改成运行时来源 | `const MOCK_FRIEND: SteamId = 76561198000000001;` |
| `BP/steam_ui/qam/activity.rs:561` | M | 测试夹具/断言；不要改成运行时来源 | `const MOCK_CHAT: &str = "private fixture text";` |
| `BP/steam_ui/qam/activity.rs:808` | M | 测试夹具/断言；不要改成运行时来源 | `m.items[0].preview_text = MOCK_CHAT.into();` |
| `BP/steam_ui/qam/activity.rs:824` | M | 测试夹具/断言；不要改成运行时来源 | `.any(&#124;item&#124; has_text(&item.shape, MOCK_CHAT))` |
| `BP/steam_ui/qam/activity.rs:834` | M | 测试夹具/断言；不要改成运行时来源 | `.any(&#124;item&#124; has_text(&item.shape, MOCK_CHAT))` |
| `BP/steam_ui/qam/activity.rs:846` | M | 测试夹具/断言；不要改成运行时来源 | `.any(&#124;item&#124; has_text(&item.shape, MOCK_CHAT))` |
| `BP/steam_ui/qam/activity.rs:848` | M | 测试夹具/断言；不要改成运行时来源 | `assert_eq!(m.items[0].preview_text, MOCK_CHAT);` |
| `BP/steam_ui/qam/activity.rs:902` | M | 测试夹具/断言；不要改成运行时来源 | `m.items[0].preview_text = MOCK_CHAT.into();` |
| `BP/steam_ui/qam/activity.rs:957` | M | 测试夹具/断言；不要改成运行时来源 | `assert!(!frame.shapes.iter().any(&#124;item&#124; has_text(&item.shape, MOCK_CHAT)));` |
| `BP/steam_ui/qam/activity.rs:964` | M | 测试夹具/断言；不要改成运行时来源 | `assert!(!masked.shapes.iter().any(&#124;item&#124; has_text(&item.shape, MOCK_CHAT)));` |
| `BP/steam_ui/qam/activity.rs:981` | M | 测试夹具/断言；不要改成运行时来源 | `let model = FriendsModel { friends: [MOCK_FRIEND, MOCK_FRIEND + 1].into_iter()` |
| `BP/steam_ui/qam/activity.rs:989` | M | 测试夹具/断言；不要改成运行时来源 | `focus.current = Some(Id::unique(("bp-qa-friend", MOCK_FRIEND + 1)));` |
| `BP/steam_ui/qam/activity.rs:995` | M | 测试夹具/断言；不要改成运行时来源 | `assert_eq!(action, Some(ActivityAction::OpenChat(MOCK_FRIEND + 1)));` |
| `BP/steam_ui/qam/activity.rs:997` | M | 测试夹具/断言；不要改成运行时来源 | `assert_eq!(avatars[0].0, MOCK_FRIEND);` |
| `BP/steam_ui/qam/activity.rs:1016` | M | 测试夹具/断言；不要改成运行时来源 | `steam_id: MOCK_FRIEND + i as u64,` |
| `BP/steam_ui/qam/activity.rs:1030` | M | 测试夹具/断言；不要改成运行时来源 | `focus.current = Some(Id::unique(("bp-qa-friend", MOCK_FRIEND + 1)));` |
| `BP/steam_ui/qam/activity.rs:1036` | M | 测试夹具/断言；不要改成运行时来源 | `assert_eq!(action, Some(ActivityAction::OpenChat(MOCK_FRIEND + 1)));` |
| `BP/steam_ui/qam/activity.rs:1038` | M | 测试夹具/断言；不要改成运行时来源 | `assert_eq!(avatars[0].0, MOCK_FRIEND);` |
| `BP/steam_ui/qam/activity.rs:1039` | M | 测试夹具/断言；不要改成运行时来源 | `assert_eq!(avatars[1].0, MOCK_FRIEND + 1);` |
| `BP/steam_ui/qam/activity.rs:1067` | M | 测试夹具/断言；不要改成运行时来源 | `steam_id: MOCK_FRIEND,` |
| `BP/steam_ui/qam/activity.rs:1087` | M | 测试夹具/断言；不要改成运行时来源 | `assert_eq!(steam_id, MOCK_FRIEND);` |
| `BP/steam_ui/qam/activity.rs:1093` | M | 测试夹具/断言；不要改成运行时来源 | `let row = Id::unique(("bp-qa-friend", MOCK_FRIEND));` |
| `BP/steam_ui/qam/activity.rs:1100` | M | 测试夹具/断言；不要改成运行时来源 | `Some(ActivityAction::OpenChat(MOCK_FRIEND))` |
| `BP/steam_ui/qam/activity.rs:1104` | M | 测试夹具/断言；不要改成运行时来源 | `run(Id::unique(("bp-qa-friend", MOCK_FRIEND + 1)), true, draw).0,` |
| `BP/system/controls/tests.rs:1504` | M | 测试夹具/断言；不要改成运行时来源 | `struct MockWifiBackend {` |
| `BP/system/controls/tests.rs:1511` | M | 测试夹具/断言；不要改成运行时来源 | `impl Backend for MockWifiBackend {` |
| `BP/system/controls/tests.rs:1592` | M | 测试夹具/断言；不要改成运行时来源 | `let mut host = MockWifiBackend {` |
| `BP/system/recording.rs:2269` | P | 测试夹具/断言；不要改成运行时来源 | `fs::write(&out_file, b"mp4-placeholder").unwrap();` |
| `BP/system/recording.rs:2350` | P | 测试夹具/断言；不要改成运行时来源 | `fs::write(&out_file, b"mp4-placeholder").unwrap();` |
| `apps/desktop/src/offline_ui.rs:782` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `&& crate::demo::mock_cloud_active();` |
| `apps/desktop/src/odin_resume.rs:644` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `async fn download_lease_edges_own_exactly_one_mock_handle() {` |
| `apps/desktop/src/odin_resume.rs:646` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `struct MockFd(Arc<AtomicUsize>);` |
| `apps/desktop/src/odin_resume.rs:647` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `impl Drop for MockFd { fn drop(&mut self) { self.0.fetch_add(1, SeqCst); } }` |
| `apps/desktop/src/odin_resume.rs:657` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `a.fetch_add(1, SeqCst); std::future::ready(Some(MockFd(b.clone())))` |
| `crates/client/src/cloud.rs:347` | P | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `/// Steam's placeholders in Auto-Cloud paths.` |
| `crates/client/src/cloud.rs:1388` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `MockLocal(&'a Path),` |
| `crates/client/src/cloud.rs:1392` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `struct MockRemoteEntry {` |
| `crates/client/src/cloud.rs:1399` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `/// Strictly validate an ʼAURORA_CLOUD_MOCK_DIRʼ path: must canonicalize strictly` |
| `crates/client/src/cloud.rs:1401` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `pub fn validate_mock_cloud_dir(raw: &Path) -> Option<PathBuf> {` |
| `crates/client/src/cloud.rs:1441` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `fn mock_app_dir(root: &Path, app_id: AppId) -> PathBuf {` |
| `crates/client/src/cloud.rs:1445` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `fn mock_load_remote(root: &Path, app_id: AppId) -> Result<Vec<MockRemoteEntry>, String> {` |
| `crates/client/src/cloud.rs:1446` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let index = mock_app_dir(root, app_id).join("index.json");` |
| `crates/client/src/cloud.rs:1448` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `Ok(raw) => serde_json::from_slice(&raw).map_err(&#124;e&#124; format!("Invalid mock cloud index: {e}")),` |
| `crates/client/src/cloud.rs:1450` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `Err(e) => Err(format!("Could not read mock cloud index: {e}")),` |
| `crates/client/src/cloud.rs:1454` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `fn mock_save_remote(root: &Path, app_id: AppId, entries: &[MockRemoteEntry]) -> Result<(), String> {` |
| `crates/client/src/cloud.rs:1455` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let dir = mock_app_dir(root, app_id);` |
| `crates/client/src/cloud.rs:1461` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `/// Stateful isolated mock-Cloud session for ʼ--demo --separateʼ + ʼAURORA_CLOUD_MOCK_DIR=/tmp/...ʼ.` |
| `crates/client/src/cloud.rs:1463` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `pub struct MockCloudSession {` |
| `crates/client/src/cloud.rs:1468` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `impl MockCloudSession {` |
| `crates/client/src/cloud.rs:1471` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let root = validate_mock_cloud_dir(raw_dir)?;` |
| `crates/client/src/cloud.rs:1479` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `/// Execute a full production ʼsync_reviewedʼ pass against the isolated ʼ/tmp/...ʼ mock store.` |
| `crates/client/src/cloud.rs:1492` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `CloudTransport::MockLocal(&self.root),` |
| `crates/client/src/cloud.rs:1646` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `CloudTransport::MockLocal(mock_root) => {` |
| `crates/client/src/cloud.rs:1647` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let entries = match mock_load_remote(mock_root, t.app_id) {` |
| `crates/client/src/cloud.rs:2029` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `CloudTransport::MockLocal(mock_root) => {` |
| `crates/client/src/cloud.rs:2030` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `download_mock_local(mock_root, t, remote, path, stamp, local_sha.as_deref(), already_backed_up, valid, &storage).await` |
| `crates/client/src/cloud.rs:2087` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `CloudTransport::MockLocal(mock_root) => upload_mock_local(mock_root, t, &pending_uploads, &allowed).await,` |
| `crates/client/src/cloud.rs:2125` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `async fn download_mock_local(` |
| `crates/client/src/cloud.rs:2126` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `mock_root: &Path,` |
| `crates/client/src/cloud.rs:2144` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let blob_path = mock_app_dir(mock_root, t.app_id).join("blobs").join(&remote.sha);` |
| `crates/client/src/cloud.rs:2148` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `.map_err(&#124;e&#124; format!("Mock cloud blob missing: {e}"))?;` |
| `crates/client/src/cloud.rs:2151` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `return Err("Mock cloud blob failed SHA-1 verification".into());` |
| `crates/client/src/cloud.rs:2185` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `async fn upload_mock_local(` |
| `crates/client/src/cloud.rs:2186` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `mock_root: &Path,` |
| `crates/client/src/cloud.rs:2192` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let mut entries = mock_load_remote(mock_root, t.app_id)?;` |
| `crates/client/src/cloud.rs:2193` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let blobs_dir = mock_app_dir(mock_root, t.app_id).join("blobs");` |
| `crates/client/src/cloud.rs:2209` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `entries.push(MockRemoteEntry {` |
| `crates/client/src/cloud.rs:2217` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `mock_save_remote(mock_root, t.app_id, &entries)?;` |
| `crates/client/src/cloud.rs:3540` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `fn mock_cloud_dir_rejects_traversal_and_outside_tmp() {` |
| `crates/client/src/cloud.rs:3541` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `assert!(validate_mock_cloud_dir(Path::new("")).is_none());` |
| `crates/client/src/cloud.rs:3542` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `assert!(validate_mock_cloud_dir(Path::new("relative/path")).is_none());` |
| `crates/client/src/cloud.rs:3543` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `assert!(validate_mock_cloud_dir(Path::new("/tmp/../etc")).is_none());` |
| `crates/client/src/cloud.rs:3544` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `assert!(validate_mock_cloud_dir(Path::new("/tmp")).is_none());` |
| `crates/client/src/cloud.rs:3545` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `assert!(validate_mock_cloud_dir(Path::new("/var/home/armada")).is_none());` |
| `crates/client/src/cloud.rs:3553` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let mock_root = root.path().join("mock-cloud");` |
| `crates/client/src/cloud.rs:3556` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `std::fs::create_dir_all(&mock_root).unwrap();` |
| `crates/client/src/cloud.rs:3572` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let blobs_dir = mock_app_dir(&mock_root, app_id).join("blobs");` |
| `crates/client/src/cloud.rs:3575` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `mock_save_remote(` |
| `crates/client/src/cloud.rs:3576` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `&mock_root,` |
| `crates/client/src/cloud.rs:3578` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `&[MockRemoteEntry {` |
| `crates/client/src/cloud.rs:3616` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `CloudTransport::MockLocal(&mock_root),` |
| `crates/client/src/cloud.rs:3644` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `CloudTransport::MockLocal(&mock_root),` |
| `crates/client/src/cloud.rs:3664` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `// Remote mock cloud still holds only File A (File B was not uploaded).` |
| `crates/client/src/cloud.rs:3665` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let remote_after = mock_load_remote(&mock_root, app_id).unwrap();` |
| `crates/client/src/cloud.rs:3687` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `async fn mock_cloud_session_mixed_conflict_keep_cloud_preserves_local_only() {` |
| `crates/client/src/cloud.rs:3688` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let mock_tmp = tempfile::Builder::new()` |
| `crates/client/src/cloud.rs:3689` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `.prefix("aurora-mock-cloud-p1-3-")` |
| `crates/client/src/cloud.rs:3711` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let mut session = MockCloudSession::new(mock_tmp.path()).expect("valid /tmp mock dir");` |
| `crates/client/src/cloud.rs:3712` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `let blobs_dir = mock_app_dir(session.root(), app_id).join("blobs");` |
| `crates/client/src/cloud.rs:3715` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `mock_save_remote(` |
| `crates/client/src/cloud.rs:3718` | M | 跨层参考文件；按片段核对运行路径/测试，不据命中认定假实现 | `&[MockRemoteEntry {` |

**提交边界：** 仅本审计 Markdown 被版本控制；交接与补丁在工作树 T 目录。任何未实测的设备结果均不作为通过凭据。
