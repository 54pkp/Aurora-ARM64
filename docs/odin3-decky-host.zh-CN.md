# 在 Aurora 中运行 Decky 原装插件界面

从快捷菜单选择 Decky，刷新本机插件列表，打开一个已启用的插件。列表对照已安装的清单和 Loader 的当前回报。只有名称、版本、API 和启用状态一致的项目才会启动前端。页面沿用安装目录里的原版代码和资源。布局、标签页和操作流程由插件提供，共用控件、导航焦点和文字输入由 Aurora 适配。

## 运行边界

1. [Rust 清单](../apps/desktop/src/bigpicture/quick_access/decky/inventory.rs)与[源文件读取](../apps/desktop/src/bigpicture/quick_access/decky/bundle.rs)检查类型、路径、大小、唯一性和同次读取的一致性。首次读取摘要无法证明安装来源。只应安装自己信任的插件。
2. [原装入口](../packaging/odin3/decky/host.jsx)以浏览器 ES 模块方式载入 `dist/index.js`，使用 React、DFL 和 Decky API 连接约定。插件可以注册内容、事件、提示和内部路由。兼容范围见[界面审计](odin3-decky-compat.zh-CN.md)与[系统接口](../packaging/odin3/decky/services/README.md)。此版本只处理自包含的模块入口，独立静态资源、分包导入和任意页面注入仍有限制。
3. [渲染器](../apps/desktop/src/bigpicture/quick_access/decky/renderer.rs)与[虚拟屏](../packaging/odin3/decky/start-host)为当前打开的页面建立独立子进程。依赖系统的 Bubblewrap、GTK 4 Broadway、WebKitGTK 6.0、Python 3 GI 和 D-Bus 工具。进程内无真实桌面总线、手柄、显卡、网络、用户目录或登录密钥。插件自身的已安装 Python 后端仍由外部 Decky Loader 管理。此隔离范围仅覆盖新开的前端。
4. [Rust 宿主](../apps/desktop/src/bigpicture/quick_access/decky/host.rs)接收因内容变化产生的 PNG 帧，在 Aurora 界面内绘制。WebKit 不参与游戏画面合成。关闭或换页时撤销该页面的请求，释放订阅和子进程。每次重新打开页面都使用新的临时存储。持久化 localStorage 和常驻插件钩子未实现。
5. [后端连接](../apps/desktop/src/bigpicture/quick_access/decky/loader/standard.rs)由 Rust 管理。协议参考 [Decky Loader 3.3.1 前端](https://github.com/SteamDeckHomebrew/decky-loader/blob/v3.3.1/frontend/src/plugin-loader.tsx)及[消息路由](https://github.com/SteamDeckHomebrew/decky-loader/blob/v3.3.1/backend/decky_loader/wsrouter.py)。仅允许当前插件自己的方法和位置参数，凭据、原生确认和隔离测试开关均不由插件指定。经核实的读取才可自动发出。可能改变状态的请求需要核对具体方法和参数，取消、过期或断线不会重试。Odin3 NPU Power 0.1.1 只允许无参数的 `get_npu_status`，写入继续禁用。
6. [游戏上下文](../apps/desktop/src/bigpicture/quick_access/decky/context.rs)仅共享可见的库项目与可信导入记录。登录身份、游戏路径和非空启动命令不进入页面。输入框与[手柄拼音](odin3-web-input.zh-CN.md)之间用按页面递增的请求号绑定。密码等受保护字段不接入此通道。

## 2026-12-15 掌机隔离测试

Odin 3 在原有前台会话保持运行的情况下使用临时虚拟屏。每个插件都读取其本机原始入口并对照摘要。每个入口启动一个新进程，使用演示游戏和完全隔离的合成回复，严格匹配方法、参数及类型。未向真实后端下发请求。

| 验证范围 | 观察值 |
| --- | --- |
| 9 个原装入口 | 挂载 9/9，全部收到可见帧，均正常退出 |
| 590 × 694 画面的首帧 | 384 至 456 毫秒，中位数 402 毫秒。每个插件一次，包含进程启动和虚拟屏准备。不能用于推断游戏帧时间 |
| 请求与按键 | 32 次插件调用、4 次系统接口请求均匹配隔离样本，共 49 帧 |
| 原版 LSFG 与 Armada Control | 可切换补帧、超分和帧数优化等原有标签，原版搜索字段收到中文回执。Turnip 依赖跨插件操作，尚未开放 |
| Wine Cellar | Manage 与 About 可打开，工具列表依赖独立的本地连接。连接被隔离时通知不可用，不能安装或移除工具 |
| Vela | 提供演示分辨率和演示参数后离开加载页。实际会话的逐游戏分辨率、启动参数和图形状态需分别验证 |
| Rust 与 WebKit | 文件/清单 13 项，渲染进程 9 项，另以合成模块跑一次完整 WebKit 进程链。检查了满队列退出、异常帧、取消回收与正常返回 |

这轮验证覆盖原版前端和虚拟输入。宿主正式包、真实 Loader 连通性、真实设置读回、跨插件依赖、快捷菜单打开和关闭时的游戏焦点、页面持续功耗均须另行验收。原版文字与翻译由各插件保留，Aurora 提供的中文界面不自动翻译第三方内容。详见[整体验收表](odin3-game-mode.zh-CN.md)。
