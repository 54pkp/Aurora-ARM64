# Aurora 上游功能与 Odin 3 ARM64 验收矩阵

对照 [Aurora 上游功能表](https://github.com/mollie2999/Aurora/blob/790e7cd5e23f5a1e08602413d6f3c11bc94449c3/README.md#status)（`upstream/main` 的固定版本 `790e7cd`），共 **19 项有不同程度的支持，2 项明确不支持**。桌面分值沿用上游对 Linux 和 Windows 的自评，1 表示覆盖上游为该功能设定的目标。[旧版对照表](parity.md)用于查阅历史差异。

入口清单基于 Linux ARM64 分支提交 `613750afa8c2`。实机版本 `2a5005a` 在修复 Gamescope WSI 环境并重启后，已验证 120 Hz 原生 Wayland、登录恢复、中文界面和两款游戏的标题菜单。详见[实体屏记录](odin3-game-mode.zh-CN.md)。下表 **19 项均有对应入口或实现，完整流程仍待实测**。某个入口存在，不代表发行包已包含全部组件。[Odin 3 游戏模式的 118 项验收](odin3-game-mode.zh-CN.md)单独统计。[小功能验收明细](odin3-features.zh-CN.md)另行统计独立结果。三者不相加，桌面分值也不折算为掌机完成率。

- **已接入** 表示当前源码有对应入口或调用链。游戏内功能还要单独核对发行包内的组件和实际加载路径。
- **限制** 列区分上游排除、平台依赖和当前版本没有提供的路径。未提交的候选实现不计入已接入范围。
- **待实测** 表示仍需相应的设备、服务或完整流程证据。局部测试仅覆盖记录中的场景。涉及购买、交易、发送、发布和删除的动作使用隔离测试数据，确认边界可通过模拟回执检查。

## 账号、游戏库与存储

| 上游英文原名 | 桌面分值 | ARM64 入口、依赖与源码 | 已接入的行为 | 限制与依赖 | 待实测的关键操作 |
| --- | ---: | --- | --- | --- | --- |
| Sign-in and accounts | 1 | **登录与账号**<br>[桌面登录](../apps/desktop/src/login.rs)和[大屏登录](../apps/desktop/src/bigpicture/login.rs)共用[认证模块](../crates/auth/src/lib.rs)，需连接 Steam 认证服务。 | 密码、Steam 令牌、扫码、已保存账号选择和切换均有入口。 | 敏感资料变更由 Steam 网站处理。旧版本扫码成功只覆盖当次登录。 | 在扫码与验证码等待期间取消，改选另一个测试身份。迟到的批准不能覆盖新会话，登录失效不得自动降为离线成功。 |
| Steam Families | 0.75 | **Steam 家庭**<br>[设置中的家庭页](../apps/desktop/src/builtin/settings_account.rs)调用[家庭服务](../crates/client/src/account.rs)，共享副本选择还用到[会话状态](../crates/client/src/state.rs)。 | 可查共享库、首选出借方和成员，已有建组、邀请及成员管理操作。[会话过滤](../crates/client/src/session/login_events.rs)隔离旧登录回执，重连后须收到当前身份的新结果才能编辑。大屏可[比较副本及 DLC](../apps/desktop/src/bigpicture/manage/family_copy.rs)，确认后才提交，断线作废待处理请求。 | 家长控制、购买请求转网站。读取失败时若有缓存，仅供查看。 | 用模拟邀请、角色和部分缺失的 DLC 信息，检查成员权限、冷却和只读提示。换号后旧确认框和旧回执均不能生效。 |
| Offline mode and reconnecting | 0.75 | **离线与重连**<br>[离线选择](../apps/desktop/src/offline_ui.rs)依赖[本地快照](../crates/client/src/offline.rs)与[重连逻辑](../crates/client/src/session.rs)。 | 校验账号与缓存，允许有有效记录的空库。支持手动离线、自动重连和[按账号展示的待处理时长](../apps/desktop/src/offline_ui.rs)。[本次离线](../apps/desktop/src/bigpicture/login.rs)允许在已保存账号中显式选择，不覆盖默认登录偏好。 | 离线启动取决于游戏及授权条件。服务端是否计入离线时长仍待证实。 | 分别用无缓存、归属不符、有效空库进入离线。断网后切换账号再重连，检查旧库、暂停下载和离线时长不串号。 |
| Library and collections | 0.75 | **游戏库与收藏**<br>[桌面游戏库](../apps/desktop/src/builtin/library.rs)读取本地安装清单和游戏元数据，经[收藏同步](../crates/client/src/collections.rs)处理静态收藏。[大屏本地分组](../apps/desktop/src/bigpicture/collections.rs)另存。 | 已有搜索、筛选、最新动态开关、手选导入[非 Steam 快捷方式](../crates/local/src/shortcuts.rs)和静态收藏合并。[无归属历史收藏](../apps/desktop/src/builtin/library_archive.rs)跨账号只读展示，不参与同步。支持[拼音分隔符与双字母声母](../apps/desktop/src/bigpicture/screens/library_search.rs)。 | 动态收藏只读，规则还原范围待验。账号私有收藏、手柄本地分组和设备历史需分别检查。 | 分别用两个测试身份打开同名组，重启后核对成员与归属。设备历史只在主动查看时显示，上传差异为空，导入不写回 Steam。 |
| Downloads, installs, and storage | 1 | **下载、安装与存储**<br>[下载管理](../apps/desktop/src/builtin/downloads.rs)、[存储对话框](../apps/desktop/src/builtin/storage_ui.rs)依赖 CDN、[挂载与空间复核](../crates/client/src/download/odin.rs)、[安装器](../crates/depot/src/install.rs)和[本地文件操作](../crates/local/src/manage.rs)。 | 已有队列、续传、拖排、定时更新、验证、跨库迁移、备份及恢复。ARM64 安装持有写锁，[分片按任务隔离](../crates/depot/src/install/owned_parts.rs)，[暂停任务](../crates/client/src/download/held.rs)保留原目标。[迁移](../crates/client/src/odin_storage.rs)核对两端库，恢复前复核备份信息、目标卷和峰值空间。同一游戏有多份安装时可在[大屏选择副本](../apps/desktop/src/bigpicture/slot.rs)，旧选择失效后需重新选择。备份恢复会复核来源和目标文件是否被替换。[只读内容检查](../crates/depot/src/manifest/audit.rs)覆盖分片完整性与整文件摘要。跨重启恢复仍需验证。 | 无法确定保留内容包的文件归属时跳过清理。更新逐个替换文件，断电后的整款游戏恢复待验。局域网游戏传输不在上游范围，游戏文件备份不保证包含独立存档。 | 在测试库交替执行下载、暂停、重启和取消，模拟 SD 卡离线、同名残留和空间不足。先核对原文件，再验证迁移与恢复后内容一致。 |

## 商店、社区与物品

| 上游英文原名 | 桌面分值 | ARM64 入口、依赖与源码 | 已接入的行为 | 限制与依赖 | 待实测的关键操作 |
| --- | ---: | --- | --- | --- | --- |
| Store and purchases | 1 | **商店与购买**<br>[商店](../apps/desktop/src/builtin/store.rs)、[愿望单及购物车](../apps/desktop/src/builtin/store_more.rs)依赖地区、语言和在线会话。Linux 视频需 FFmpeg，声音需 PulseAudio 兼容库。 | 已有搜索、预告片、[愿望单](../crates/client/src/session/wishlist_sync.rs)、探索队列、点数商店、评测、购物车刷新及结账前确认。已补充点数商店翻页失败后的手动重试和缺少部分翻译时的活动显示。 | [大屏购物车](../apps/desktop/src/bigpicture/screens.rs)限查看和刷新。付款由 Steam 网站处理，浏览器账号可能与本机不同。 | 模拟首载失败、空车、重复排序与超时，检查可重试且不重复写入。取消结账及切换账号均不得打开浏览器，不进行支付。 |
| Friends and chat | 0.75 | **好友与聊天**<br>[好友窗口](../apps/desktop/src/friends_window.rs)、[会话页](../apps/desktop/src/builtin/community.rs)和[群聊](../apps/desktop/src/builtin/group_chat.rs)依赖好友关系、在线状态及[群消息服务](../crates/client/src/chat_groups.rs)。 | 已有好友名单、在线状态、邀请、私聊、群组文字消息和历史。[发言队列](../crates/client/src/chat_delivery.rs)和邀请会区分活动连接、游戏与登录身份。 | 语音频道可见，上游不支持语音通话。游戏邀请依赖该游戏提供的加入方式。 | 以模拟消息检查未读、私聊和群历史。断线重连后重复回包只显示一次，切号后不保留其他人的草稿。 |
| Community | 0.75 | **社区**<br>[社区首页](../apps/desktop/src/builtin/community_home.rs)、[个人资料](../apps/desktop/src/builtin/profile.rs)、[游戏中心](../apps/desktop/src/builtin/hub/mod.rs)和[讨论区](../apps/desktop/src/builtin/hub/forum.rs)依赖页面访问权限与网络服务。 | 已有动态、个人资料编辑、指南和讨论浏览。旧登录的社区回包由[事件过滤](../crates/client/src/session/login_events.rs)隔离。 | 部分操作需转网站。能浏览讨论不保证所有发帖、管理操作都能在本机完成。 | 让动态或指南翻页失败后重试，再换号并投递旧响应。检查没有旧资料、已过期的编辑内容或错误成功提示。 |
| Workshop | 0.75 | **创意工坊**<br>[桌面工坊](../apps/desktop/src/builtin/workshop.rs)与[大屏详情](../apps/desktop/src/bigpicture/screens/workshop.rs)依赖[订阅和下载](../crates/client/src/workshop.rs)、库挂载及游戏支持。 | 已有浏览、订阅、同步和下载路径。[会话过滤](../crates/client/src/session/login_events.rs)覆盖 ARM64 工坊订阅、退订与同步事件。退订保留已下载的本地文件。 | 大屏详情只读，仅展示本次会话记录。退订失败后本地内容能否完整保留仍需验证。上游仅支持通过[游戏内接口](../crates/steamclient/src/ugc.rs)发布单个文件，ARM64 路径待验。 | 用空结果、受限条目、失败的退订和换库回包检查状态。取消或退订失败不应删除本地内容，受限条目不得经关联列表重新显示。 |
| Inventory, trading, and Market | 0.5 | **库存、交易与市场**<br>[库存](../apps/desktop/src/builtin/inventory.rs)、[上架](../apps/desktop/src/builtin/inventory_market.rs)和[交易报价](../apps/desktop/src/builtin/inventory_trade.rs)依赖[市场服务](../crates/client/src/market.rs)、访问权限和钱包币种。 | 已有查看物品、读价、上架和基本报价界面。[库存操作](../crates/client/src/session/inventory_scope.rs)复核当前物品、价格、币种与连接，审核结果只用一次。 | 交易收件箱及完整市场浏览转网站。[登录事件过滤](../crates/client/src/session/login_events.rs)覆盖库存和市场价格。切号清理草稿、重复提交与分页终止仍需分别验证。 | 用模拟库存更换持有人、交易对象和币种，再回放重复游标、超时及撤销。旧物品不可提交，不实际上架或发出报价。 |

## 存档、启动与游戏内功能

| 上游英文原名 | 桌面分值 | ARM64 入口、依赖与源码 | 已接入的行为 | 限制与依赖 | 待实测的关键操作 |
| --- | ---: | --- | --- | --- | --- |
| Steam Cloud | 1 | **Steam 云存档**<br>[游戏属性](../apps/desktop/src/builtin/library_props.rs)和[大屏管理](../apps/desktop/src/bigpicture/manage.rs)使用[云同步](../crates/client/src/cloud.rs)与[冲突复核](../crates/client/src/cloud/review.rs)，依赖云规则和正确的本地目录或 Proton 前缀。 | 已有全局与单游戏开关、单次跳过、冲突选择、本地替换前备份、[桌面列表与删除确认](../apps/desktop/src/builtin/cloud_browser.rs)。[延迟上传](../crates/client/src/cloud/ownership.rs)复核账号和存档版本，缺少对应远端副本时不提供整组云端恢复。游戏库和大屏设置能查看本账号的待传项，查看本身不触发上传。 | 双平台存档映射需逐游戏确认。桌面不提供逐文件下载，备份由用户手动恢复。待处理标记不能证明文件归属。 | 对测试存档分别关闭同步、单次跳过、离线退出再重连。冲突框等待时修改同名文件，必须重新选择。验证备份可读，取消删除无写入。 |
| Game launch and Proton | 1 | **游戏启动与 Proton**<br>[启动计划](../crates/client/src/launch.rs)按安装分支和平台选择程序。[兼容工具](../crates/local/src/compat.rs)依赖相应运行时，x86 Linux 游戏还需 FEX 等翻译环境。 | 已有逐游戏 Proton 选择、程序格式检查、[启动前复验](../crates/client/src/launch/odin_launch.rs)和[逐次交接确认](../crates/client/src/session.rs)。对缺少的运行条件显示原因，使用新快捷方式前缀需确认。[启动准备](../crates/client/src/session/odin_stop.rs)支持取消，显式副本保留卷标识并在启动前复查。 | ARM64 包禁用上游默认的无窗口 Steam 宿主。反作弊提示与官方界面的逐次确认要分开检查。第三方程序自行请求外部链接的路径仍待验。 | 分别按[两种游戏启动计划](odin3-launch-check.zh-CN.md)测试 SD 卡的 Linux x86-64 版和机身的 Windows x64 版，至标题画面再退出。缺工具、掉盘和拒绝交接均不得自动打开官方界面。 |
| In-game Steam features | 0.75 | **游戏内 Steam 功能**<br>[游戏接口实现](../crates/steamclient/src/lib.rs)经[进程通信](../crates/client/src/ipc.rs)连接会话。依赖匹配的游戏架构、客户端库和受支持的启动路径。 | 仓库有成就、统计及[大厅](../crates/steamclient/src/lobby.rs)接口。普通独立启动可以不连接这些接口。 | Aurora 自研组件已在本机编译，32 位与 64 位分别通过 33 项离线测试。常规 [ARM64 包](../tools/odin3-bundle.py)不含这两份 DLL。[配对验证](../tools/odin3_client.py)只核对记录和文件，Proton 实际加载待验。上游缺少 Steam 数据报中继。 | 对照启动路线与实际加载组件，在兼容样例中读取成就、统计并检查大厅回调。缺组件时应明确降级，不能只凭出现标题画面判通过。 |
| Steam Input | 0.5 | **Steam 输入**<br>[控制器设置](../apps/desktop/src/builtin/settings_controller.rs)、[大屏测试](../apps/desktop/src/bigpicture/settings/pad_test.rs)使用[SDL3 设备与校准](../crates/client/src/pads.rs)。社区布局需在线服务。 | 已有设备测试、校准、逐游戏覆盖、社区布局及按键绑定编辑。[启动时的 SDL 映射](../crates/client/src/launch/odin_binding.rs)仅适用于已知的数字按键交换。继承的映射无法确认设备时，保留原映射。大屏新增[逐游戏本地布局预览和确认](../apps/desktop/src/bigpicture/screens/controller_layout.rs)，由本机账号按游戏共用。 | 游戏内是否收到映射取决于启动路线。需分别检查普通 SDL 输入与游戏内接口。 | 连接两只同名手柄，热插拔后确认不会误选。修改本地映射再返回旧下载结果，在支持的游戏中实测按键、轴与震动。 |
| Shift+Tab overlay | 1 | **游戏内叠加界面**<br>[覆盖层](../apps/desktop/src/overlay.rs)和[截图回执](../apps/desktop/src/ingame.rs)依赖[Linux Vulkan 层](../crates/vk_overlay/src/lib.rs)或独立窗口，热键受[窗口系统](../crates/vk_overlay/src/input.rs)限制。 | 已有好友、聊天、笔记、帧率和截图流程。连续截图的回执逐次交付。新游戏不会接收上个游戏的截图回执。账号相册按当前身份筛选，无归属的旧图库需要手动选择。 | 原生 Wayland 下现有 X11 热键路径受限，跨架构图层加载仍待验。上游不含游戏内浏览器。 | 分别在 Wayland 与 Xwayland 测试 Shift+Tab 开关、笔记和连续 F12 截图。检查图片属于当前游戏，关闭后输入焦点回到游戏。 |

## 桌面、语言、直播与大屏

| 上游英文原名 | 桌面分值 | ARM64 入口、依赖与源码 | 已接入的行为 | 限制与依赖 | 待实测的关键操作 |
| --- | ---: | --- | --- | --- | --- |
| Desktop integration | 0.75 | **桌面集成**<br>[托盘](../apps/desktop/src/tray_linux.rs)依赖 D-Bus 通知区宿主，通知受[应用偏好](../apps/desktop/src/app.rs)控制。[链接处理](../apps/desktop/src/links.rs)负责内部导航与快捷方式。 | 已有托盘菜单、通知偏好、单实例唤醒和指向 Aurora 的桌面快捷方式。过期通知只供查看，不允许跳转或提交已读。 | 全局注册 `steam://` 是上游 Windows 功能。Linux 独立会话可能没有托盘宿主，不能依赖托盘作为唯一恢复入口。 | 分别在有、无托盘宿主时关闭并恢复窗口，检查勿扰与游戏中通知。打开测试快捷方式需定位 Aurora，不能抢占系统默认关联。 |
| Settings, languages, and updates | 0.75 | **设置、语言与更新**<br>[桌面设置](../apps/desktop/src/builtin/settings.rs)、[大屏设置](../apps/desktop/src/bigpicture/settings.rs)、[语言表](../crates/i18n/src/lib.rs)与[掌机启动器](../packaging/odin3/launch-aurora)读取本地偏好。 | 提供英、法、西、俄及简体中文。掌机默认简中，已有显式参数和已保存语言优先。[更新页](../apps/desktop/src/odin_updater.rs)显示构建来源。 | ARM64 使用手动校验与替换。上游 Windows 安装器自动更新、Linux AppImage 更新均不适用于此归档。 | 切换语言并重启，再用临时参数覆盖一次，检查保存值未改。核对构建来源和校验提示，不自动下载或替换文件。 |
| Steam Broadcast | 0.25 | **Steam 直播**<br>[社区直播](../apps/desktop/src/builtin/community_home.rs)使用[直播播放器](../crates/video/src/live.rs)，依赖 HLS 视频源、FFmpeg 与可用的音频后端。 | 已有观看、暂停、回看和中断状态显示，断流后停止显示为直播中。离开页面会释放观看任务，休眠前关闭直播。 | 上游只支持 Linux 观看，不支持开播。ARM64 解码、音频输出及流服务可用性待验。 | 在测试流中播放、暂停、回看，分别模拟首帧失败和播放中断。检查可重试，关闭后解码与音频任务退出。 |
| Big Picture | 0.75 | **大屏模式**<br>[大屏主界面](../apps/desktop/src/bigpicture/mod.rs)、[各功能页](../apps/desktop/src/bigpicture/screens.rs)和[菜单](../apps/desktop/src/bigpicture/menu.rs)接受手柄和键盘输入。可用 `--bigpicture` 或 `--steam-deck` 进入。 | 游戏库、商店、下载、好友、文字聊天和设置均有大屏入口。已有快捷菜单和启动失败返回处理。从首页按 Y 可以打开管理页，退出确认会复核进行中的下载。 | 大屏能打开某页不保证桌面全部操作均能用手柄完成。独立会话的直出、HDR、插件及休眠另行验收。 | 只用手柄走遍六个页面，开关快捷菜单，触发并关闭启动失败提示。重复用键盘核对 F1、F2、Esc 和焦点返回。 |

## 上游明确不支持的两项

| 上游英文原名 | 桌面分值 | ARM64 入口、依赖与源码 | 记录范围 | 明确排除的能力 | 边界复核 |
| --- | ---: | --- | --- | --- | --- |
| Remote Play | 0 | **远程畅玩**<br>[游戏接口表](../crates/steamclient/src/tables.rs)保留接口名称，未提供可用的串流入口。 | 接口声明用于兼容。 | 不支持游戏串流或 Remote Play Together。 | 复核菜单、文档和能力说明，不把直播观看或大厅邀请标为远程畅玩。 |
| Game Recording | 0 | **游戏录制**<br>[截图](../apps/desktop/src/ingame.rs)与[直播观看](../crates/video/src/live.rs)均无游戏片段录制入口。 | 截图和观看直播分别验收。 | 不支持录制游戏片段。 | 复核菜单和能力说明，不把截图、帧率显示或直播回看标为游戏录制。 |

## 如何更新

1. 在源码根目录运行 [离线检查](../tools/odin3-core-coverage.py) `python -B tools/odin3-core-coverage.py --check`。检查读取本地 README 的 Status 表，核对固定基线的名称、分值、分组及本页相对文件链接。它不访问外站，也不验证设备或服务行为。
2. 更换上游基线时，复核原名、分值和排除项，再同步固定版本与检查脚本的摘要。实现合入后分别检查桌面、大屏、游戏内入口和 ARM64 打包条件，更新源码核对版本。
3. 对照最后一列记录构建、平台、依赖、动作、结果及可复核证据链接。部分通过时只标明已验证的场景，保留其余待验动作。更新游戏模式清单时仍按该清单的独立标准判断。
