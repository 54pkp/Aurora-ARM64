# Odin 3 游戏内快捷菜单与 Decky 兼容性调研

**当前实现见[原装插件宿主](../odin3-decky-host.zh-CN.md)。** 已退役逐插件手写面板。以下保留早期原型的调研、测量与已知风险，旧界面和写入操作不再进入当前构建。

2026-12-15 早期记录。**需要分别验证菜单能否显示、输入能否独占和插件能否完成操作。** 本文核对公开文档、上游源码、本地 Aurora 实现及此前只读记录的九份插件清单和源代码。没有通过本轮调研操作掌机或调用插件。完整进度以[实机验收表](../odin3-game-mode.zh-CN.md)为准。

## 公开证据

| 层次 | 公开实现或行为 | 对 Aurora 的意义 |
|---|---|---|
| Steam 游戏模式 | Valve 的[客户端更新记录](https://store.steampowered.com/news/posts/?enddate=1777417588&feed=steam_community_announcements)明确提到游戏中从快捷菜单打开聊天。[Steam Overlay](https://partner.steamgames.com/doc/features/overlay) 还提供游戏内叠加功能。[激活回调](https://partner.steamgames.com/doc/api/ISteamFriends#GameOverlayActivated_t)允许游戏自行暂停或继续。 | 快捷菜单、Steamworks 叠加请求和游戏暂停分别验收。没有公开证据表明每次展开快捷菜单都会发出该回调，不能模拟全局暂停。 |
| 窗口与输入 | Valve [gamescope 的焦点选择](https://github.com/ValveSoftware/gamescope/blob/master/src/steamcompmgr.cpp#L5153-L5170)在满足单输出等条件时把输入和键盘焦点切至叠加窗口，否则选择原窗口。[Steam Input 官方说明](https://partner.steamgames.com/doc/features/steam_controller/steam_input_gamepad_emulation_bestpractices)指出 Linux 上的模拟手柄输入由驱动提供。 | 仅将窗口置顶无法证明游戏收不到手柄事件。需单测原生游戏、直接读取手柄的程序和模拟输入。上游主线实现不能证明掌机的窗口管理器版本、输出模式或手柄路由。 |
| Decky 前端 | Decky Loader v3.3.1 的 [TabsHook](https://github.com/SteamDeckHomebrew/decky-loader/blob/v3.3.1/frontend/src/tabs-hook.tsx#L40-L122)查找 Steam 快捷菜单组件，插入页签并向组件传递可见状态。[PluginLoader](https://github.com/SteamDeckHomebrew/decky-loader/blob/v3.3.1/frontend/src/plugin-loader.tsx#L82-L209)注册插件视图、商店和设置路由，按启用状态载入插件界面。 | 既有 React 插件假设 Steam UI、路由和应用对象存在。原生适配需补齐页面、焦点、通知、生命周期、应用对象和客户端操作。 |
| Decky 后端 | [启动逻辑](https://github.com/SteamDeckHomebrew/decky-loader/blob/v3.3.1/backend/decky_loader/main.py#L76-L101)分别调度插件加载和界面注入。[路由](https://github.com/SteamDeckHomebrew/decky-loader/blob/v3.3.1/backend/decky_loader/loader.py#L84-L105)提供加载清单和[公开插件方法分派](https://github.com/SteamDeckHomebrew/decky-loader/blob/v3.3.1/backend/decky_loader/loader.py#L195-L208)。[WSRouter](https://github.com/SteamDeckHomebrew/decky-loader/blob/v3.3.1/backend/decky_loader/wsrouter.py#L72-L125)接入新前端时会关闭旧连接。 | 可按版本适配现有本机后端，所有面板共享单个前端名额。该协议属于 Decky 实现，Valve 未承诺此接口。无 Steam 时每个插件仍须独立测试。 |

## 本地实现核对

- [手柄输入](../../apps/desktop/src/bigpicture/input.rs)已将专用键、Guide+A 和 F2 映射至快捷访问，包含组合键抑制和边沿测试。[大屏界面](../../apps/desktop/src/bigpicture/mod.rs)路由按键并绘制[快捷抽屉](../../apps/desktop/src/bigpicture/quick_access.rs)，含系统、性能、通知、好友和受限制的 Decky 入口。
- [游戏事件](../../apps/desktop/src/app.rs)、[叠加窗口](../../apps/desktop/src/overlay.rs)和[游戏内绘制](../../apps/desktop/src/ingame.rs)另有处理路径。Linux 前台探测使用 Hyprland 或 X11 窗口与进程归属信息。检查这些入口时未见把大屏 Decky 抽屉直接接到游戏内绘制的完整路径。全屏游戏、非 Steam 快捷方式、外置显示和休眠后焦点归还仍需验证。
- [Decky 菜单](../../apps/desktop/src/bigpicture/quick_access/decky.rs)限定专用 ARM64 Linux 会话。[清单](../../apps/desktop/src/bigpicture/quick_access/decky/inventory.rs)区分磁盘安装与 Loader 返回情况。[传输](../../apps/desktop/src/bigpicture/quick_access/decky/loader.rs)按需独占连接，认证前后检查进程，限制请求类型、超时和消息大小，用请求 ID 匹配并确认响应。目前仅有清单与指定版本 [NPU 状态读取](https://github.com/54pkp/Aurora-ARM64/blob/d3abcf98f6ea4bf2ccba6dbcd3aee1e876ab319f/apps/desktop/src/bigpicture/quick_access/decky/npu.rs)的代码路径。进程名检查未覆盖 steamhost，也不足以证明没有官方库或其他前端。连接前仍需验证会话归属。
- 此前只读快照观察到官方 Steam 未运行时 Loader 进程仍存在。安装清单均为 API 1，其中六项要求 root。进程存在、插件安装、后端加载、实际功能生效是四项独立证据。本轮未把任何插件标为实机通过。

## 九个插件的能力和缺口

版本及能力来自安装的 manifest、后端方法、前端引用和匹配的本地源码。下表给出兼容目标和风险，不保证每个公开方法已在当前会话运行。

| 插件及版本 | 能力分类与需补齐的行为 | 主要风险或验收点 |
|---|---|---|
| Decky Clash ARM64 1.3.4 | 网络服务、订阅、仪表板、升级、地理数据、外部访问、WebDAV | 原页面另用浏览器存储和本地服务。保护凭据，分开确认联网、导入、外部访问及恢复。 |
| Armada Control 0.1.0 | 硬件控制、手柄和校准、功耗、散热、灯效、服务、休眠、逐游戏参数与兼容工具 | 部分逻辑依赖 Steam 应用详情和设置事件。校准、清缓存、切服务与重启需独立验证。 |
| Armada Emulation 0.1.2 | 模拟器目录、安装更新、替换、任务、配置与快捷方式 | 后端记录快捷方式后还需 Aurora 建立可启动条目。移除时核实归属，保留用户创建项。 |
| Armada Store 0.2.0 | 应用目录、Android 搜索和导入、安装更新、任务与快捷方式 | 验证取消、失败回退、名称图标和启动参数。不得写回已有 Steam 库。 |
| Wine Cellar 0.1.7 | 兼容工具、设置、安装与移除 | 主插件公开的五个异步方法主要涉及设置和重启。工具操作另有本地 WebSocket，需先核对协议及重启边界。 |
| LSFG-VK + SGSR 1.0.4-motion862.research.2 | 补帧、超分、调度、逐游戏配置、面板校准、任务管理及 Turnip | 后端 main.py 206–284 的 `get_panel_state` 会维护 Vela，可能持久化提示。live_settings.py 271–325 读取旧配置可能触发迁移。没有完整无副作用快照。Turnip 另依赖 Armada Control。 |
| Odin3 NPU Power 0.1.1 | 仅查看 NPU 档位、实测状态与 Vela 服务，已确定暂不写入 | 原说明与实际休眠行为有出入，当前值可能包含原面板无法选回的档位。保留实况，后端修复并重新确认前禁止调档、切服务和重装。 |
| Tech Collections 0.1.3 | 数据集、筛选和收藏夹管理 | 后端只提供数据集，原来的创建、添加和保存依赖 Steam 收藏夹对象。先验证 Aurora 本地副本，避免更改原库。 |
| Vela 0.25.1 | 模型、逐游戏超分和补帧、分辨率、NPU、更新、修复与报告 | 需处理非 Steam 参数、窗口和启动事件。与 LSFG 共用启动配置，不重复包装，不借此改动冻结的 NPU 选项。报告需预览和单独授权。 |

## Rust 兼容方案与验收

以下是根据上述证据提出的设计，尚未实施。

1. **将菜单状态与窗口分离。** 大屏与游戏内展示同一份导航、草稿及请求状态。打开时记录原游戏窗口和输入归属，菜单期间独占导航，关闭、失焦、断连或异常时恢复。分别测试触摸、手柄热插拔、快捷键长按与连按、中文输入取消、休眠和恢复，确认游戏不会误收按键。对应 G09–G10、D01。
2. **由 Aurora 提供游戏上下文。** 分开记录运行游戏、详情页游戏、目标配置和快捷方式标识。异步结果绑定游戏及请求代次。切换、退出或取消后丢弃旧结果。单独合并环境、分辨率、兼容工具和包装器，保持原参数、引号和 HDR。未知目标禁止回退为全局写入。对应 D03、P10。
3. **按插件与版本限制后端操作。** 在专用会话中复用现有 Loader，界面保持普通用户权限。只读、写设置、管理进程、安装、校准和外发分开授权。连接中断后停止竞争，不自动重放写操作。分别模拟清单损坏、版本变化、禁用、超时、热重载及前端接管。记录菜单关闭后的空闲开销。对应 D02、D04。
4. **逐插件验收。** 使用隔离样本逐项核对显示、操作、实际进程、持久化、取消和回退。原生前端还须覆盖排序、隐藏、启停、商店、设置、版本、升级、失败与回滚。无法验证的能力显示具体原因。逐项关联 P01–P10，禁止以调用成功代替实际行为。

## 早期原型遗留事项

- 若要通过插件获取 LSFG 完整只读状态，需要新的后端接口。先确认是否允许修改匹配实装的插件，再单独确认重载时机。重载会重新检查或安装运行时、部署 DLL、同步配置并启动 Vela 维护。在决定前保留缺口。
- 当不同插件同时要求接管同一游戏的超分、启动参数或渲染路径时，展示具体冲突与影响后由用户选择。涉及温控、校准、清理、服务重启或报告外发时另行说明并确认。保留原装插件界面，NPU 只读，保护原 Steam 数据。

## 迁移到 KWin 独立 Wayland 会话

本项目已选定 KWin 6.8.4 的独立 Wayland DRM 会话。Aurora、快捷菜单和插件面板原生运行在 Wayland，旧游戏按需使用 Xwayland。上文的 Gamescope 行为仅作为原体验对照，新会话不启动 Gamescope，也不模拟其环境变量或根窗口属性。

**证据范围。** 本节只核对本地已有材料。九项均有安装清单、公开方法和前端引用的审计记录。仅 LSFG 有与安装版匹配的前端和 Python 源码可逐行复核，其本地 C++ 层尚未与设备激活的二进制核对。其余八项缺少对应版本的完整本地实现和外部工具，表中“待核”表示不能据方法名或未发现引用断定兼容。KWin 版本来自已有系统记录，本节没有进行会话或设备测试。

### 客户端与会话

- 审计时 [Decky 入口](../../apps/desktop/src/bigpicture/quick_access/decky.rs) 用架构和专用会话标记判断可见性，[Loader 通道](../../apps/desktop/src/bigpicture/quick_access/decky/loader.rs)使用本机连接。这两处没有依赖 X11 窗口。仍需验证在没有 Steam 网页前端的会话下 Loader 能否持续运行、加载九项并独占连接。
- 旧版主窗口登记使用 Xlib/XCB 句柄和 `STEAM_GAME` 等属性，旧版[启动代码](../../crates/client/src/launch.rs)还按 Gamescope 环境决定是否创建独立的 systemd scope。迁移后应分别追踪游戏实例、启动器及其子窗口、当前输出与键盘焦点。[Wayland 激活代码](../../apps/desktop/src/wayland_activate.rs)处理托盘激活令牌，无法据此证明可从全屏游戏呼出快捷菜单。需验证 KWin 窗口激活和焦点归还，并与[手柄路由](odin3-input-research.zh-CN.md)及[中文输入](odin3-keyboard-research.zh-CN.md)共同测试。
- 由 Aurora 提供当前游戏、详情页、显示模式、可见事件、对话框、通知和本地库操作。保持游戏标识与进程归属分离。非 Steam 快捷方式要核对 `STEAM_COMPAT_APP_ID` 和 `SteamGameId` 高 32 位，不能只看值为零的 `SteamAppId`，也不能再要求先取得 XID。

### 九项依赖与迁移目标

| 插件 | 已知依赖及移植目标 | 合成器或 X11 证据 |
|---|---|---|
| Decky Clash ARM64 | 原界面依赖 Decky 路由、浏览器存储与本机仪表板。需提供原生导航、授权输入和状态回显。 | 仪表板外部窗口的激活和返回待核。 |
| Armada Control | 替代 Steam 的应用详情、设置事件、分辨率及兼容工具。区分游戏渲染尺寸、显示输出和面板硬件校准。 | `get_panel_rate`、手势、休眠和桌面切换调用的系统工具待核。须先核实 `restart_game_mode` 目标，防止启动旧会话。 |
| Armada Emulation | 替代 SteamClient 快捷方式增删与启动，保留任务及条目归属。 | `switch_to_desktop`、`restart_decky` 的实际会话目标待核。 |
| Armada Store | 接管快捷方式准备、入库、启动与结果回传，覆盖 Android 导入。 | 外部应用交接、返回和切换桌面待核。 |
| Wine Cellar | 替代 Steam 全局兼容工具查询，另查工具管理服务协议与重启对象。 | 本机 WebSocket 不能证明安装脚本和工具界面脱离 X11 后可用。 |
| LSFG-VK + SGSR | 替代 `Router.MainRunningApp`、`appStore`、菜单可见事件并保留 Armada Control 的逐游戏 Turnip 设置。 | 本地 Vulkan 实现存在明确 Gamescope 与 X11 依赖，详见下文。 |
| Odin3 NPU Power | 只读显示状态和档位说明。 | 已审计的状态接口未提供对窗口的要求，底层工具待核。保持写入冻结。 |
| Tech Collections | 将 `collectionStore` 的筛选、创建和保存移到 Aurora 本地库。 | 仅见数据集与前端业务，尚无合成器要求的直接证据。 |
| Vela | 替代 Steam 应用详情、启动参数及分辨率，核对逐游戏包装器与 LSFG 的执行次序。 | `window_fix`、`launch_fix` 和模型运行组件对 X11 或 Gamescope 的要求待核。不能把修复调用原样用于 KWin。 |

### LSFG 需要单独验证的渲染路径

以下行号对应与插件 1.0.4-motion862.research.2 一起保存在本地的项目工作树。原生菜单完成后仍需验证 Vulkan 层。

1. **输出尺寸。** `layer/src/layer_entry.cpp` 458–484 登记 XCB/Xlib 表面。`gamescope_override.cpp` 135–241、305–396 依赖专用显示连接、`gamescope_swapchain_factory_v2` 和 Xwayland 窗口标识。仅启动 Xwayland 无法补足该协议。`zero_copy_swapchain.cpp` 335–352 在应用表面容不下目标尺寸且专用表面创建失败时会退回渲染尺寸。应验证普通 Vulkan 表面可支持的尺寸，另为固定小窗口实现目标分辨率输出和输入映射。不能把配置中的 1080p 当作实际输出。
2. **帧率和呈现。** `live_config.cpp` 70–74 的 RandR 路径要求 Gamescope 和 X11 环境。`zero_copy_swapchain.cpp` 782–787、3454–3459 在其他会话尝试取 Vulkan 刷新周期，失败时可能为零。690、3470–3546 的四倍合批、均匀低帧呈现、分相位、低延迟双倍、三倍迟到处理都有 Gamescope 条件。需为 KWin 核对输出时钟、真实呈现反馈及各模式启用条件。现有证据不能推断所有基础补帧均失效。
3. **进程隔离。** `live_config.cpp` 191–221、263–344 的忽略名单含 Gamescope 和 Steam，未见 KWin 或 Aurora。非空可执行名即可成为候选，缺少游戏 ID 不保证排除。若客户端或合成器使用 Vulkan，需验证隐式层是否误入。可按进程验证 `runtime/install_runtime.py` 93–94 的层禁用机制，不能把禁用值扩散到游戏或覆盖其原偏好。`runtime/cpu_booster.py` 70–84、200 和 `system_optimizer.py` 491 的识别及调度对象也需复核，避免把旧后台压制策略套用到新会话。

**验收补充。** 分别以无 X11 的原生 Wayland 游戏和使用 Xwayland 的旧游戏，测试启动、呼出面板、切换焦点、手柄独占、中文输入、外接屏、休眠恢复及退出。记录渲染和输出尺寸、HDR、原生帧率、生成帧率、实际显示节奏和菜单关闭后的开销。任何降档或缺失模式单列缺口，先交用户决定，不自动切回旧合成器。

### 原生补帧和超分编辑

[98645af](https://github.com/54pkp/Aurora-ARM64/actions/runs/49398768676) 用 [Rust 界面](https://github.com/54pkp/Aurora-ARM64/blob/d3abcf98f6ea4bf2ccba6dbcd3aee1e876ab319f/apps/desktop/src/bigpicture/quick_access/decky/lsfg/editor.rs) 分离原生帧率、输出帧率、已保存配置和当前运行状态。四秒后旧读数自动消失。该版本只在用户按刷新时重新读取，后续增加仅限帧率的文件事件监听。用游戏 ID 精确匹配配置和帧报告。多游戏或无法识别的快捷方式只显示全局摘要。退出、换游戏和换标签时丢弃未确认草稿。

手柄左右键调整，A 切换。查看改动后焦点回到“后退”，必须另选“确认保存”。B 从确认页回草稿，再按一次离开编辑。可单独为补帧或 SGSR 恢复全局值。补帧含后端、模型、倍率、精度、光流和呈现节奏。SGSR 含开关、分辨率、锐度、方向性边缘检测和处理顺序。底层温控、调度、Vela 强制覆盖和 DLL 路径均不在本次编辑范围内。NPU 面板没有接入写操作。

[保存程序](https://github.com/54pkp/Aurora-ARM64/blob/d3abcf98f6ea4bf2ccba6dbcd3aee1e876ab319f/apps/desktop/src/bigpicture/quick_access/decky/lsfg/apply_profile.py) 在重新确认 Loader 的实际版本后，由普通用户以隔离 Python 运行。核对本机 main.py、package.json、live_settings.py 的 SHA-256，检查 Vulkan 注册路径。不执行插件主程序。只运行已核对的配置合并代码，替换其文件读取，不调用迁移或维护。对照读取时的摘要，先暂存和检查，再按顺序发布两处运行缓存和持久配置。失败时尝试恢复，检测到其他程序的新内容则停止覆盖，并提示复核。逐文件替换无法保证突然掉电或不遵守锁的外部写入下的多文件原子性。修改范围仅限指定分组和受全局继承影响的缓存。旧格式不自动转换。已保存不等于游戏已应用。

掌机隔离测试只挂载已核对的三份插件程序文件及合成样本。9 项继承、版本和故障用例（历史脚本 `tools/test_odin3_lsfg.py`，当前基线不含该文件）通过。另用与 GUI 相同的 Python 参数和标准输入校验 17 个字段、三份文件、旧摘要拒绝、全局继承与温控拒绝。五组虚拟输出各完成 13 个步骤，覆盖打开、样本失效、720p 改 810p、审阅、取消和重开。重开显示 720p，测试前后样本文件及修改时间未变。真实游戏运行时和 Loader 的连通保存仍待验证。回退可以使用 31b964d 的只读界面，已主动保存的设置需另行从原插件调整或按组恢复。

专用会话用插件清单中的 DISABLE_LSFG_SGSR 隔离合成器、客户端和辅助页面。只对游戏命令恢复登录时的原值，包括未设置和空串的区别，保留游戏专属启动参数。未改全局 Vulkan 清单、Steam 启动选项、Vela 配置或自动 HDR。

### 原生 Vulkan 游戏窗口与补帧

在 Odin 3 上使用 [Vulkan 虚拟输出脚本](../../tools/odin3-layer-test.py)。内置 vkcube 指定 Wayland 后端，测试应用编号 999901。程序校验已激活的 1.0.4-motion862.research.2 配套运行库，按清单逐项检查本地库、着色器、模型数据，隔离环境中只读挂载。使用临时图层清单、模拟配置和全新 D-Bus。不载入真实游戏文件、DLL 或账户，不接触实体会话、手柄与 DRM 主设备。

- 三组基本组合为 Sway GLES 120 Hz、Sway Vulkan 120 Hz、KWin 60 Hz。每组分别测试关闭图层、图层直通、单独 SGSR、单独 Odin 2 倍补帧和两者同时启用，另在 Sway GLES 60 Hz 测试两种补帧组合。17 轮各请求 180 帧，均正常退出。关闭图层时进程未映射该库，其他模式均映射，合成器均未映射。无驱动错误或软件渲染日志。
- 开启 SGSR 后，图层上报 1280×720 输入，Wayland 新建 DMA-BUF 为 1920×1080。使用 Odin 的 r38_h1 时每轮都记录到 354 次带缓冲的 surface 提交。程序结束时队列可能尚未清空。VK_GOOGLE_display_timing 不可用，本次应用没有逐帧请求 wp_presentation，不用提交次数推断实际显示帧数。
- 这覆盖了 Odin 原生模型与 SGSR 的基本路径。Lossless Scaling 的 DLL、特殊节奏控制、固定尺寸 X11 窗口、实际游戏、Vela、HDR 和物理扫描输出仍须分别验证。

另做 12 轮每次请求 150 帧的对照。根据 Wayland 客户端 attach 时间戳去掉前 30 个和最后 2 个事件，再比较间隔。下表为每种条件单轮中位数，单位为毫秒。

| 虚拟合成器 | 目标 Hz | 关闭图层 | Odin 2 倍和 SGSR | 同时开启时图层上报 FPS |
| --- | ---: | ---: | ---: | ---: |
| Sway GLES | 50 | 20.131 | 20.095 | 49.71 |
| Sway GLES | 60 | 16.094 | 16.093 | 62.16 |
| Sway GLES | 100 | 10.095 | 10.095 | 99.14 |
| Sway GLES | 120 | 8.090 | 8.091 | 123.67 |
| Sway Vulkan | 60 | 未测 | 16.097 | 62.16 |
| Sway Vulkan | 120 | 未测 | 8.099 | 123.52 |
| KWin | 60 | 16.674 | 16.338 | 59.99 |

[wlroots 无头后端](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/backend/headless/output.c#L25-77)用整数毫秒定时器。名义 60 / 120 Hz 时周期截为 16 / 8 ms，实测中位数与之相符。KWin 测试中 Mesa 按提交设 FIFO 屏障，Sway 对照中按提交申请 frame 回调。以上只是虚拟计时和输出队列的特征。界面将图层上报的输出帧率与原生帧率分开。上报值可以超过标称刷新率。

### 图层热切换、焦点和帧率数据

0133586 在私有输出中运行真正的 Vulkan 图层与 vkcube。Sway GLES 和 Vulkan 各测 60、120 Hz，KWin 测 60 Hz。五组 `--switch` 每组请求 420 帧。临时目录下逐次修改配置，等待独立的新上报确认 2 倍、关闭、3 倍、2 倍，每次都保持 1920×1080 和 SGSR。另五组 `--drawer` 用真实上报与虚构配置打开快捷菜单，进入 Decky 和插件，返回再关闭。共十组完成，未改掌机配置。尚未验证真实后端保存、设置回退和不同游戏。

[50e855b](https://github.com/54pkp/Aurora-ARM64/actions/runs/49404180050) 用同一图层再次测试焦点。Sway 四组通过窗口树核对游戏的进程、可见、全屏与焦点，关闭菜单、绘制线程退出后到应用结束间另有 606 至 718 次带缓冲提交。KWin 以[脚本接口](https://develop.kde.org/docs/plasma/kwin/api/)在私有会话中核对活动窗口和进程。普通 1920×1080 窗口前后均有焦点但不带全屏状态，关闭后 705 次提交。额外的 `--kwin-fullscreen` 只对测试进程的活动窗口设置全屏，再次确认菜单前后全屏和焦点，关闭后 687 次提交。每组仅一次。提交数只是画面仍在更新的证据，不用于性能排名或实体直出判断。

第一次抓取虚拟屏时，图层已生成四帧，帧率窗口还没填满。旧版只读一次，导致两个数字暂时缺失。现在[帧率订阅](https://github.com/54pkp/Aurora-ARM64/blob/d3abcf98f6ea4bf2ccba6dbcd3aee1e876ab319f/apps/desktop/src/bigpicture/quick_access/decky/lsfg/live.rs)只在查看当前游戏状态时开启，通过 Linux inotify 等待已存在的上报目录内对应游戏 ID 的写入或替换。合并频繁变化，最多每秒两次读取。没有写入就不定时读取。未计算时显示等待，四秒过期。进入编辑、改全局范围、切游戏、退出插件或关菜单都撤掉订阅。配置仍由用户手动刷新，读数不覆盖编辑内容。目录不存在或内核资源不足时保留手动读取。测试检查进入前、页内、退出页及关闭后的 inotify 数量，额外的 `--screens` 只允许私有 Sway 虚拟样例。

[8550756 复测](https://github.com/54pkp/Aurora-ARM64/actions/runs/49407224503)中，6 组虚拟 Vulkan 运行加 1 组 Sway GLES 截取演示输出，7 次都先展示等待状态，首次可用的帧率卡片在请求页面后 532 至 545 毫秒呈现。此值包含图层统计预热，不能作为菜单输入延迟。进入前、页内、退回和关菜单后的 inotify 数量每组均为 0、1、0、0，游戏窗口恢复焦点，关闭后到退出还有 534 至 689 次带缓冲的提交。另 5 组固定的四秒过期和取消流程均结束于 36 个文件描述符。未使用用户配置、实际登录、物理显示或游戏存档。

### Turnip 渲染路径

[原生面板](https://github.com/54pkp/Aurora-ARM64/blob/d3abcf98f6ea4bf2ccba6dbcd3aee1e876ab319f/apps/desktop/src/bigpicture/quick_access/decky/turnip.rs)由 Armada Control 和 LSFG-VK + SGSR 两个入口共用。[Mesa 的说明](https://docs.mesa3d.org/drivers/freedreno.html)说明 Turnip 能在 sysmem 和 GMEM 之间动态选择。面板管理的是已保存的选择，驱动实际采取的路径仍需另行验证。

- [Rust 读取与启动](../../crates/client/src/odin_turnip.rs)仅取 TU_DEBUG。按本机 armada_game_tweaks.py 的规则，将 /etc 的全局值浅合并到出厂值，存在 games 键时替换整张逐游戏表。游戏被禁用时继承全局值。独立 ARM64 会话在已识别游戏与快捷方式的子进程中应用，显式启动参数优先。启动器与合成器不注入。其他环境变量、FEX 设定、时钟和 HDR 有各自的适配任务。直接复用 armada-game-launch 还可能触发控制器修复和进程调度，因此此处未调用。
- 目标为单一运行中的游戏，其次是无游戏运行时的库详情页。多游戏、无标识的快捷方式或没有目标时不编辑。自动选择移除 sysmem 和 gmem，保留其他标志和次序。若全局强制了渲染路径，单独选择自动时保留明确覆盖。与全局标志完全相同时才清除冗余的游戏覆盖。
- [Loader 写入](https://github.com/54pkp/Aurora-ARM64/blob/d3abcf98f6ea4bf2ccba6dbcd3aee1e876ab319f/apps/desktop/src/bigpicture/quick_access/decky/loader/turnip.rs)经用户确认后才执行。核对 Armada Control 0.1.0、API 1、安装清单、模块散列、活动后端、目标与磁盘旧值。按 [Loader 3.3.1](https://github.com/SteamDeckHomebrew/decky-loader/blob/v3.3.1/backend/decky_loader/loader.py#L224-L233)的参数约定调用 patch_tweaks。已查本机空列表分支只读。再次确认当前模式和标志未改变后，仅提交 games 下当前 ID 的 env.TU_DEBUG，检查回包和磁盘。插件没有跨 RPC 的条件写接口，两次请求之间依然存在并发修改窗口。无法核实时不自动重发，也不擅自恢复。要回退，重新选择原有路径，在下次启动时生效。
- 原生 NPU 页仍只能查看状态。Turnip 的虚拟测试只使用模拟配置和独立进程内的测试服务。正式 Loader、真实配置和真实游戏单独验收。

82ef8f4 的 ARM64 工作流共通过 206 个测试，另有 1 个忽略。Odin 3 虚拟输出运行 6 次手柄事件序列，包括 Sway GLES2、Vulkan 的 60 和 120 Hz、KWin 60 Hz 和一次额外截图复核。每轮 17 步，包含等待失效、编辑、预览、取消、进入 Turnip、切换至 sysmem 确认页、取消和返回。独立五组回归结束后演示进程均为 36 个文件描述符。另以真实 Vulkan 图层和 vkcube 的临时 2 倍补帧及 SGSR 配置交叉检查，中文面板分列原生与输出帧率，退出后仍有 536 次游戏缓冲区挂接，游戏保持焦点，监视器已经释放。后端写入、真实手柄拦截和显示器扫描输出不在本次范围内。
