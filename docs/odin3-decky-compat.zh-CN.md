# Odin 3 上的 Decky 原装前端兼容性审计

2026-12-15，离线静态复核。目标是让标准 Decky Loader 承载原装插件界面，Aurora 提供宿主能力。沿用[验收表](odin3-game-mode.zh-CN.md)的 D01–D04、P01–P10 编号。本次没有运行插件、连接 Loader、启动 Steam、访问账户或操作掌机。后续在 Odin 3 上完成的独立前端验证见[虚拟屏记录](odin3-decky-host.zh-CN.md)。

## 离线复跑

[原装模块离线预览](../tools/odin3-decky-preview/README.zh-CN.md)可用显式指定的本地插件和合成回复复核 WebKit 内容，和下方静态审计分开运行。插件包与截图不随源码分发。

[审计工具](../tools/odin3-decky-audit.py)和[回归测试](../tools/test_odin3_decky_audit.py)只用 Python 3.9+ 标准库。从仓库根目录执行，最后一条需要本地已备好的九份原样本。

```sh
python -B tools/test_odin3_decky_audit.py -v
python -B tools/odin3-decky-audit.py target/odin-dev/decky-samples
python -B tools/odin3-decky-audit.py target/odin-dev/decky-samples --verify-nine
```

- 指定目录只查本层 UTF-8 的 `.js` 普通文件，跳过子目录，拒绝符号链接样本和超过 8 MiB 的文件。工具不执行脚本、不追踪 source map、不下载依赖。标准输出为 JSON，审计结果留在临时目录，不随产品分发。失败返回非零。
- `plugins[]` 按文件名排序。`sha256` 对应原字节。`connect` 给出目标、版本与行号。`first_line` 记录各成员路径或方法名第一次出现的行号，从 1 开始。声明、注册、调用和成功执行是不同证据。报告不导出源码片段、请求参数、WebSocket 地址或响应值。
- `inference` 是人工检查调用点、挂载条件和数据消费方式后给出的推断。只匹配这批样本的完整摘要与名称。新样本仍可做普通扫描，推断为 `null`。`--verify-nine` 对缺失、重复、额外、被改动的样本以及不完整的连接或方法识别报错。更新时先复查新调用点，再改摘要和分类。
- 工具识别这批构建产物里的连接变量、`call`、`callable`、Vela 的 `wrap`、直接成员访问和部分别名。注释与字面量文本不作为调用。可选链归一为点号。动态名称显示为 `?` 或归入 `unresolved`。词法扫描不完整解析作用域、动态属性、反射、异步控制流或后端实现。Steam 全局经局部别名调用时可能只列出对象。未知项须查原样本。

## 直接发现

九份样本的第 1–17 行均通过窗口里的 Decky 初始化对象尝试 `connect(2, manifest.name)`，抛错后尝试版本 1。这里记录的是前端连接版本。[早期调研](archive/odin3-decky-research.zh-CN.md)中的安装清单 API 字段需单独核对。每个插件按自身方法名去重后共 164 个，另有 1 个跨插件方法与 3 处 Loader 直接路由调用。DFL 共 47 个顶层成员、61 条不同访问路径，包含枚举、样式、路由、函数和控件。

| 清单名称 | 文件与 SHA-256 前缀 | 本插件 RPC | DFL 路径 | 界面及宿主依赖举例 |
|---|---|---:|---:|---|
| Armada Control | armada-control.js · 39fd7e81557f | 51 | 48 | Focusable、Dropdown、Menu、ModalRoot、控件补丁、App、SteamClient、appStore、appDetailsStore、下载/电源/休眠对象 |
| Armada Emulation | armada-emulation.js · ee337d6054bc | 16 | 9 | ButtonItem、Menu、Router.MainRunningApp、SteamClient 的 Apps、Input、URL、Settings |
| Armada Store | armada-store.js · ef45c892a5d4 | 19 | 12 | 同上，另有 TextField、肩键和 API.openFilePicker |
| Wine Cellar | decky-wine-cellar.js · 70c263f6bef5 | 0 | 22 | DFL.definePlugin、SidebarNavigation、routerHook、toaster、WebSocket、SteamClient.Settings 与 User |
| Decky Clash ARM64 | Decky_Clash_ARM64.js · 7c996db2d27d | 32 | 27 | SidebarNavigation、下拉/滑块/弹窗、routerHook、SteamClient.Settings.GetCurrentLanguage、localStorage、fetch |
| LSFG-VK + SGSR | lsfg-vk-sgsr.js · 4e4e29b1a30d | 14 | 14 | Tabs、SliderField、findClassModule、DFL.useQuickAccessVisible、Router、appStore、SteamUIStore |
| Odin3 NPU Power | odin3-npu-power.js · d715ea68304c | 3 | 7 | Focusable、DialogButton、ToggleField、DFL.useQuickAccessVisible |
| Tech Collections | tech-collections.js · cc011dff52c9 | 1 | 3 | PanelSection、PanelSectionRow、DialogButton、collectionStore、loginStore、localStorage |
| Vela | upscale.js · f42b050131df | 28 | 10 | GamepadButton、TextField、API.useQuickAccessVisible、Router.WindowStore、SteamClient.Apps、appStore、LocalizationManager |

### 注册、路由与事件

- 所有面板都依赖 `SP_REACT`。还需按报告核对 `SP_JSX`、上下文和 hooks，特别是 `useSyncExternalStore`。Armada Control 在模块初始化期读取 `DFL.classMap` 数组、`DFL.Dropdown.prototype` 和样式对象，并查找模块导出。LSFG 在第 395 行直接调用 `DFL.findClassModule`，允许结果为空。只补面板按钮可能在首次渲染前就失败。
- Armada Control 第 3827–3835 行导航到游戏详情并尝试选中 Decky 活动插件。Emulation 第 781 行、Store 第 785 行直接走 `loader/reload_plugin`。Vela 第 5647 行直接走 `utilities/install_plugin`。它们与插件 RPC 分列，演练中全部拒绝。
- Wine Cellar 第 27993–28143 行注册、打开、移除 `/wine-cellar`，下有 dashboard、动态工具分支、preparing、about。注册阶段已另开通知 WebSocket，意外断开后 5 秒重连。Manage 再开管理连接，取全局兼容工具，发送 RequestState 并消费 UpdateState。隔离测试只用内存连接，禁止 Task 消息和客户端重启。
- Clash 第 5816–5893 行注册 `/decky-clash`，含 manage、import、upgrade、backup、about。插件监听 core_exit、sub_update、upgrade_notice，升级页另将 dl_plugin_progress 和 dl_core_progress 传给动态监听器。卸载回调未见逐一移除插件级监听或路由。Vela 第 6742–6760 行订阅和移除 vela_report_prompt。测试重进时核对事件与路由没有重复注册。

## 首屏推断与风险

假设打开快捷面板，未启动游戏、未停留在游戏详情、无账号，浏览器存储为空。下表以原文件行号指出推断依据。首屏读取候选共 21 项，另有 5 项启动时需特别隔离，3 项只为可选预览准备。**任何一类都不构成真实 RPC 授权。** `conditional_effects` 单列可能随状态自动发生的操作，`other_rpc_needs_review` 收纳其余方法。两者均不提供模拟成功值。

| 面板与行号 | 预计首屏调用或条件 | 隔离要求与回退 |
|---|---|---|
| Control 2529–2568、2647–2674、3659–3670、7271–7319、7523–7607 | 注册和兼容性页读取 get_initial_config、get_installed_games、get_compat_applied。初始配置就绪后预读 get_device_config、get_controller_config、get_profiles_config、get_experimental_config、get_about_config、get_fans_state、get_sleep_logs_status。RGB 不支持时跳过 get_rgb | 未选中的标签页也可能首次读取。约 3 秒后可能 save_compat_applied，锁状态检查可能 set_companion_locked。禁止保存、校准、服务切换、改启动参数、清理或删除。 |
| Emulation 654–727、768–869，Store 658–731、772–873 | get_catalog、get_status，另有 check_updates(false)。每秒刷新状态 | 目录与状态版本相同，jobs、pending、reload 均为空。禁止真实更新检查、重载、重启、安装和自动改快捷方式。 |
| Wine Cellar 28063–28143 | 首屏仅 Manage，无插件 RPC | 保持模拟通知连接至卸载，管理页另测。连接失败应能退出，不允许实际访问本机端口。 |
| Clash 5444–5509、5531–5589、5876–5879 | get_version 先传 core 再传 plugin，另取 get_config、get_subscription_list、get_dashboard_list、get_ip。默认 5 秒后 check_update | 两个版本为非空测试字符串，核心关闭，无订阅、无外部访问。阻断本地 HTTP、流式请求、更新、WebDAV 及导入页可能自动调用的 set_external_status。 |
| LSFG 210–246、1372–1402 | get_panel_state(0)。挂载和可见状态变化先刷新，可见时每秒尝试刷新 | [旧调研](archive/odin3-decky-research.zh-CN.md)指出读取可能伴随维护或配置写入，仅模拟。清理可能经 flushSlider 保存，不能透传。有效游戏时另连 Armada Control 调 patch_tweaks，即使传空数组也不放行。 |
| NPU 26–35、85–141 | 仅 get_npu_status，可见时读取，单次超时 6 秒，结束后再等 1 秒 | **只读**。拒绝 set_npu_profile 和 set_vela_service_enabled。隐藏停止续排，超时或错误可返回。 |
| Tech Collections 69–146 | 首屏无调用，预览检查账号与库对象后才取 dataset | 无账号时应报告不可用。不得伪造身份。集合对象能直接新增、保存和修改应用，无写 RPC 也须隔离。 |
| Vela 5211–5249、5610–5619、5684–5719、5803–5846、5890–5934、6065–6134 | 无游戏时 get_settings、update_state(true)。系统页另有 npu_update_status(false)、check_npu_update(3600) | 保留插件自身的 ok/data 包装。有效游戏可触发 game_state、自动修复、修改启动参数/分辨率。禁止修复、安装、更新、报告外发和 NPU 写入。 |

## 隔离 GUI 演练接口

仅供主控的独立测试环境使用。本轮临时目录为 `target/odin-dev/teams/04`。合成数据不进产品、不作为断线兜底，不复制插件源码。真实 Loader、Steam、主机服务、网络、用户文件和持久存储全部与演练隔离。绝不在有系统权限的环境加载样本。

1. 先核对样本摘要。使用 `fixtures.json` 的清单名称 → 方法名 → Promise 解析值。用 `arguments.json` 的同名两级键匹配参数数组列表，按 JSON 类型和值精确匹配。`[[]]` 表示仅无参，`[[false]]` 与 `[[0]]` 不同。每次返回独立深拷贝。`null` 是有效值，缺失方法、参数不匹配、跨插件和直接 Loader 调用一律拒绝，禁止回落到真实服务。
2. 提供空游戏路由，`MainRunningApp = null`，不要传空对象。语言由宿主提供，例如简中时 Steam 风格语言名 `schinese`，浏览器语言 `zh-CN`。检查简中、英文及其他目标语言回退、长文本、肩键切页、十字键导航、A 确认、B 返回和弹窗焦点。原装插件未提供本地化时记录缺口。
3. 模拟断连、拒绝、延迟、重复打开与关闭。使用可控测试时钟检查延迟触发和清理。Control 第 7042–7069、7335–7337、7475–7519、7607 行涉及休眠入口重试、游戏上下文轮询、250 毫秒锁状态检查和 alwaysRender。Clash 延迟检查与 Wine Cellar 重连也要覆盖。隐藏与完整卸载分别观察，关闭后无残余请求、定时器、重复监听或迟到写入才可通过。保留返回快捷菜单的路径。
4. 运行 `python -B target/odin-dev/teams/04/verify.py` 可在持有本轮临时文件的机器核对摘要、报告、参数及合成结构。未提供本地样本时只跑合成回归测试。不得把静态结果登记为实机通过。
