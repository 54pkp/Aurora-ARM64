# Decky 前端的 SteamUI 共用接口

本目录为单个插件 WebView 提供应用快照、订阅和受限宿主请求。只覆盖静态核对过的调用形式。实际数据、权限与操作结果由 Aurora 提供。没有内置账号、示范游戏、定时刷新、插件名判断或启动官方客户端的路径。

## 接入

在宿主安装 React、DFL 和 Router 后、导入插件模块前调用一次。DFL.Router、DFL.Navigation 与 window.Router 共用一个可扩展的 router 对象。

```js
import {installServices} from "./services.js";

const services = installServices({
  context, router, send, on, off, toasts, changed, request: serviceRequest,
});
// Native snapshots only
services.update(data);
// After unmounting the plugin
services.dispose();
```

`serviceRequest(method, args)` 必须走专用的宿主通道，返回 Promise。可发送 `{type:"service",id,method,args}`，由宿主按 id 关联 `{id,result}` 或 `{id,error}`。前端拒绝不符合约定的结果。缺少实现、超时、拒绝、取消均须 reject。宿主管理超时、请求上限和卸载清理。保留 on、off 参数以兼容宿主签名，数据通过 update 传递，插件事件不能修改宿主快照。

## 快照

每次只传变化的顶层字段。数组和设置字典为完整替换值。快照发布后保持只读。宿主在写入成功后推送最新快照。缺少值时省略，明确清空时传符合约定的空值。

| 字段 | 语义 |
| --- | --- |
| language、messages | Steam 语言名，如 schinese、french、spanish、russian。messages 可传当前语言的操作错误提示字典。服务同步设置文档 lang，宿主无需再覆盖 |
| game、viewedAppId | 前者为实际运行的应用对象或 null，后者为库中当前详情页的 AppID 或 null。相互独立 |
| apps | 完整游戏库。应用对象含 appid（正 u32）、display_name、app_type、installed。快捷方式类型为 1073741824。可附 launch_options、compat_tool、compat_priority、resolution、icon_url。图标仅接受 PNG、JPEG、WebP 的 base64 data URL。没有图标可传 null |
| settings | 已知键为 gamescope_game_resolution_global 字符串、system_enable_low_power_downloads 和 system_allow_battery_low_power_downloads 布尔值。缺失或类型不符时不提供写入器 |
| downloads、downloadsPaused | 队列数组及暂停状态。每项含 remote_client_id、update_state、paused 和 item_data。item_data 数组或对象的值含 appid |
| batteryState | 可选的真实 bHasBattery、eACState、flLevel |
| accountScope、collections | 当前账号的稳定、非敏感本地作用域标识，以及完整的 [{id,name,appids,dynamic?}] 数组。禁止传登录名、凭据或 PIN。切换账号须新建 WebView |
| readOnly | true 会阻断本页所有服务写操作及启动，生效后不能就地放开。原账号退出或更换时也会锁定当前页。Loader 通道须单独执行只读限制 |

## 能力清单

- Router.MainRunningApp 返回运行中的应用。Router.WindowStore.GamepadUIMainWindowInstance、SteamUIStore.ActiveWindowInstance、GetFocusedWindowInstance() 指向同一个窗口，详情路径为 `/library/app/<id>`。CloseSideMenus 延迟一个微任务，允许同一调用栈的 Navigate 保持插件页面打开。插件自己的路径交回原 router。
- App.WaitForServicesInitialized() 等待已安装的本页服务。LocalizationManager 提供 m_strLanguage、GetLanguage、m_rgLocalesToUse。SteamClient.Settings.GetCurrentLanguage() 异步返回 Steam 语言名。
- appStore.GetAppOverviewByAppID、GetIconURLForApp 及概要的 GetPerClientData("local") 同步读快照。appDetailsStore.GetAppDetails 读缓存，RequestAppDetails 合并同一 ID 的并发请求。SteamClient.Apps.RegisterForAppDetails 返回带 unregister() 的句柄，首份已知快照在微任务中送达。strDisplayName、strLaunchOptions、strShortcutLaunchOptions、strCompatToolName、nCompatToolPriority 均由真实字段映射。未知启动参数与已确认的空串严格区分。
- settingsStore.GetClientSetting 返回值与独立 setter。SteamClient.Settings.RegisterForSettingsArrayChanges、SteamClient.Downloads.RegisterForDownloadItems 返回可注销句柄。downloadsStore.m_DownloadOverview 和 SystemPowerStore.batteryState 仅展示宿主提供的数据。
- collectionStore.allGamesCollection.allApps 支持库预览。loginStore.m_strAccountName 仅返回本地作用域标识。GetCollection、GetUserCollectionsByName、NewUnsavedCollection 用于处理集合。AddApps 只改草稿，Save 只提交新增成员。动态集合、缺少快照、同名创建和过期作用域会被拒绝。

## 结构化请求

下表所有参数为对象。写入、导航和启动只接受布尔值 true 作为确认，新增快捷方式须返回新 AppID。不可把队列收件回执当作操作成功。未实现的方法应明确拒绝。

| JS 方法 | method | args 字段及读取结果 |
| --- | --- | --- |
| RequestAppDetails、RegisterForAppDetails | get_app_details | appid，返回同 ID 的应用对象 |
| Settings.GetGlobalCompatTools、Apps.GetAvailableCompatTools | get_compat_tools | 全局传空对象，单项传 appid。返回含 strToolName、strDisplayName、is_incompatible 的数组 |
| Apps.GetResolutionOverrideForApp | get_resolution | appid，返回字符串或 null。已有快照时直接读取 |
| Apps.SetAppResolutionOverride | set_resolution | appid、resolution |
| Apps.SpecifyCompatTool | set_compat_tool | appid、tool，空串表示恢复默认 |
| Apps.AddShortcut | add_shortcut | name、exe、start_dir、launch_options，返回正 u32 |
| Apps.SetShortcutName、Apps.RemoveShortcut | set_shortcut_name、remove_shortcut | appid，改名时另传 name |
| Apps.SetShortcutLaunchOptions、Apps.SetAppLaunchOptions | set_launch_options | appid、launch_options、shortcut 布尔值。保留原始引号和空白 |
| Apps.RunGame、URL.ExecuteSteamURL | run_game | appid。快捷方式的 64 位 GameID 用 BigInt 解析，只接受低 32 位为 0x02000000 的编码。仅识别 rungameid 链接，不向系统透传 Steam 协议 |
| Input.GetConfigForAppAndController | get_controller_config | appid、index（0 到 15），返回 {bConfigurationEnabled,nControllerType} 或 null |
| Input.SetSelectedConfigForApp | set_controller_config | appid、index、template。仅接收指定格式的控制器模板 |
| GetClientSetting 返回的 setter | set_setting | key、value |
| 集合 Save | save_collection | scope、id、name、create、appids。既有集合只传新增 ID，宿主执行幂等合并 |
| Router.Navigate 进入应用详情、NavigateToExternalWeb | navigate_app、open_external_url | 分别传 appid、url。外链只接收不带用户名密码的 HTTP(S)，须由宿主确认并限制目的地。不得记录 URL 或查询串 |

## 安全与未覆盖项

- JavaScript 校验不能替代宿主鉴权。宿主独立核验插件实例、作用域、当前用户授权、AppID 及所有权。只操作 Aurora 本地条目，保护既有配置。不能把程序路径、启动参数、链接或模板当作任意命令执行。插件在初始化期间也可能发出写请求。
- 有插件调用删除快捷方式后直接向 Loader 清记录。适配层同步拦截已知无效操作，按 AppID 排序写入，异步拒绝时发出提示。跨通道的后续记账仍需宿主等待删除成功。插件自己的定时器由宿主卸载 WebView 停止。
- 未知服务属性返回 undefined 并限量发送去重警告。重启官方客户端、休眠及其确认对话框均明确拒绝。不暴露锁屏凭据、内部消息总线、任意 Steam URL、系统命令或插件后端。快捷菜单选页、Loader 事件与 React 可见性钩子由宿主提供。
- 从本目录运行 `node --test services.test.mjs`。测试使用合成快照和内存请求。它们不执行插件，不证明真实 Loader、Rust 服务、WebKit 或设备行为已经通过。
