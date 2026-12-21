# 从点击游玩到返回游戏库

2026-12-15。先研究 Armada Linux 现有 Gamescope 会话作为基线。最终实现采用[独立 Wayland 会话](../odin3-wayland.zh-CN.md)，不依赖 Gamescope。每次扩展功能先确定公开行为和可观察事实，记录本机差异，再写 Rust 并在隔离环境复现，最后做实机对照。[验收清单](../odin3-game-mode.zh-CN.md)区分实现、CI 通过和实机通过。

## 证据边界

- **公开约定**来自 Valve 的 Steamworks 文档、公开的 Gamescope 和 Proton 源码、systemd 手册。Gamescope 代码链接固定在 3.17.0，上游实现不能证明发行版未打补丁。
- **本机观测**来自系统包信息、会话脚本、已安装目录结构、历史日志的分类计数及窗口属性。没有登录官方客户端或采集键盘输入。实际版本为 Armada 打包的 terra-gamescope 3.17.0 系列、gamescope-session 08e65a6、gamescope-session-steam 82c45fc、systemd 259 和 InputPlumber 0.83.0。
- **待验证**包括官方客户端在这台设备上的事件顺序和每款游戏真正发起的请求。公开接口只能说明游戏可以请求什么，不能证明游戏一定调用，也无法还原闭源客户端的内部设计。官方会话的对照测试须先征得同意。

## 游戏模式分工

| 阶段 | 已知机制 | Aurora 已有实现及下一项验证 |
| --- | --- | --- |
| 会话启动 | Armada 的 gamescope-session-plus 以 `--steam` 和多个 Xwayland 运行合成器，默认会话脚本把客户端设为游戏手柄界面。主客户端退出会影响整个会话 | 仅一次性会话覆盖启动命令。主窗口由 Aurora 持有，应用崩溃、手柄退出还原和默认会话恢复分开验证 |
| 建立库与选择程序 | 已有安装清单描述游戏、目录和本地选项。Linux 版与 Windows 版进入不同执行环境。[Proton](https://github.com/ValveSoftware/Proton)提供 Wine 和配套组件，[兼容说明](https://partner.steamgames.com/doc/steamdeck/proton)记录适用范围 | [linux::plan 和 Plan::command](../../crates/client/src/launch.rs)核对可执行文件、显式选择、兼容工具架构和运行环境。先检查缺文件、缺工具、挂载失效。不能把这些错误误报为需要完整 Steam |
| 启动前 | [Steam Cloud](https://partner.steamgames.com/doc/features/cloud)描述会话前后同步。Auto-Cloud 文件规则和游戏主动调用的 Remote Storage 是两条不同路径 | [session.rs](../../crates/client/src/session.rs) 的 launch_cloud! 先看账号、运行方式、游戏云配置和禁用状态，再由 [cloud::sync](../../crates/client/src/cloud.rs)判定差异。需实测已禁用、离线重连、文件冲突、用户取消以及两种系统下的路径匹配 |
| 创建进程 | [Gamescope 的 GetAppIdFromPid](https://github.com/ValveSoftware/gamescope/blob/3.17.0/src/Utils/Process.cpp#L666-L804)优先识别进程的 cgroup 名称，再查父进程链。单独设置环境变量不能保证合成器识别 | 仅在 Aurora 主会话为有明确 ID 的游戏创建用户级临时 scope。保留启动参数、环境、工作目录和进程组。游戏和其子进程共享分组，桌面、无 ID 启动和系统工具不受影响 |
| 游戏出图 | [窗口归属](https://github.com/ValveSoftware/gamescope/blob/3.17.0/src/steamcompmgr.cpp#L6043-L6086)由 PID 等线索判断。[主窗口标记](https://github.com/ValveSoftware/gamescope/blob/3.17.0/src/steamcompmgr.cpp#L5818-L5864)与 [769 的含义](https://github.com/ValveSoftware/gamescope/blob/3.17.0/src/steamcompmgr.cpp#L1319-L1323)说明怎样识别游戏模式主界面 | 仅作历史对照。最终会话由 eframe 取得并验证原生 Wayland 句柄，不设置 Gamescope 属性，也不依据窗口标题标记游戏 |
| 窗口切换 | [选择逻辑](https://github.com/ValveSoftware/gamescope/blob/3.17.0/src/steamcompmgr.cpp#L4357-L4428)区分指定窗口和候选应用。[候选窗口列表](https://github.com/ValveSoftware/gamescope/blob/3.17.0/src/steamcompmgr.cpp#L5183-L5208)按窗口、应用、进程三元组发布。焦点请求不代表焦点已经转移 | 本机只有主 Xwayland 根窗口返回候选列表，当前主界面为 769。新会话改由 KWin 管理活动窗口，核实窗口、游戏 ID 和进程归属。启动器交给主程序、子窗口、多显示器、崩溃退出均需另测 |
| 调菜单 | Gamescope 独立处理覆盖窗口和输入焦点。[Steamworks Overlay](https://partner.steamgames.com/doc/features/overlay)还允许游戏收到界面激活通知。通知能让游戏自行暂停，系统菜单弹出不保证暂停 | [游戏内绘制](../../apps/desktop/src/overlay.rs)和[大屏主菜单](../../apps/desktop/src/bigpicture/mod.rs)是不同入口。需分别实现菜单绘制、手柄路由、游戏恢复、界面激活通知。ARM64 Vulkan 层也不能直接视为 x86 图形路径可用 |
| 结束游戏 | 进程退出、分组清空、窗口关闭和云上传完成可以发生在不同时间。[动态云同步](https://partner.steamgames.com/doc/features/cloud#dynamic_cloud_sync)还要求游戏适配休眠期间的变化 | GameStopped 触发返回和重新扫描，退出同步由 session.rs 处理。单独验收崩溃、启动器先退出、子进程残留、存档占用和跨设备冲突。不能因首个窗口关闭就上传或清理无关进程 |

## 两类实机样本

1. 可移动存储上的 Linux x86-64 游戏带有 libsteam_api.so，系统有 FEX。机身的 Windows 游戏带有 Unity、Steamworks.NET 标记和 steam_api64.dll，已有独立 Proton 前缀。历史记录里两者均有控制器和云同步事件，Windows 样本另有 Proton 记录。文件存在不能证明游戏要求启动客户端或启用云存档。
2. 在当前 Aurora 会话之外的 SSH 子进程中，使用 [systemd-run 用户 scope](https://www.freedesktop.org/software/systemd/man/latest/systemd-run.html)与无窗口测试命令。命令读取自身 cgroup，确认旧基线分组名称匹配、带美元符号和中文的参数原样传入、当前目录和环境保留、独立进程组有效。命令退出后临时单元被回收。没有运行游戏，未验证真实游戏窗口的焦点。新会话采用 Aurora 自己的分组名称，不依赖旧版名称识别规则。
3. 在旧版会话观察到一组前缀编号为 0 的 Proton 初始化进程，wineboot 持续占满一个核心。经确认无游戏运行且取得用户同意后，只结束该组并复核退出。环境中有 Aurora 启动变量，原父进程已退出，不能据此断定是谁触发初始化。检验每种启动方式时都要检查脱离父进程的后代。

## 翻译层图形样例

2026-12-15。在 Odin 3 上使用同一份[自制图形样例源码](../../tools/odin3-translation-sample.c)，[沙箱入口](../../tools/odin3-compat-test.py)只开放渲染节点、只读 CPU 拓扑、系统文件和指定的独立运行工具。独立临时目录、空前缀、无网络、无系统总线、无游戏目录、无用户输入。Wayland 组禁用 Xwayland。用 Sway IPC 按样例窗口标题核对窗口类型、焦点和尺寸，退出后再检查窗口数。启动到首次采样的时间含前缀初始化，每 120 毫秒观察一次，只用于诊断。

| Win64 GUI 样例 | Sway GLES2 | Sway Vulkan | 观察到的驱动 |
| --- | --- | --- | --- |
| GE-Proton11-7-aarch64，Wayland | 3 / 3 | 3 / 3 | winewayland，xdg_shell |
| GE-Proton11-7-aarch64，X11 | 3 / 3 | 3 / 3 | winex11，Xwayland |
| Proton 11.0 ARM64，X11 | 3 / 3 | 3 / 3 | winex11，Xwayland |

每轮 180 次 D3D11 Present 返回成功，均观察到样例窗口获焦和全屏 1920×1080。合计 3240 次提交，不能换算成面板实际帧率。日志确认 DXVK 和 Turnip。部分兼容组件另有警告或错误，未据此认定 HDR、输入或其他模块正常。Proton 11.0 ARM64 和 Experimental ARM64 在这台机器上的包仅找到 winex11。GE 包具备两个驱动。没有变更任何真实前缀、兼容工具设置或系统配置。

- 沙箱缺少 CPU 拓扑时两个 ARM64EC 启动都报 `c000001d`，唯独补上只读 CPU 信息即可进入样例。Proton 自带的 Wine 启动程序与独立的官方客户端分开统计。测试没有挂载官方客户端、账号和用户库。
- 将 Windows 样例编译成 console 子系统时，会有额外窗口偶尔抢占 Sway 焦点，不能按“任意窗口全屏”判为通过。换成与待测游戏一致的 GUI 子系统后上述 18 轮均只有样例窗口。保留多窗口问题，后续核查启动器和游戏弹框。裸 Wine 没有 DXVK 的对照在这台设备上未能创建 D3D11 设备。
- Linux x86-64 测试用 FEX 自动转译和来宾系统的 SDL2。默认 X11 可用。原生 Wayland 首次报 `drmGetDeviceFromDevId` 缺失，来宾和宿主 libdrm 均有该符号，FEX 转发库里没有。仅关闭 drm 转发曾在退出时崩溃。用[进程级 FEX_APP_CONFIG](https://github.com/FEX-Emu/FEX/blob/main/Source/Tools/LinuxEmulation/LinuxSyscalls/FileManagement.cpp#L194-L234)只在样例进程关闭 drm 与 GL 转发后，Sway GLES2 和 Vulkan 均收到 1920×1080 原生画面，SDL 报 Adreno 830，正常提交 180 帧并退出。游戏自带的 SDL 仍须实测。

用 Zig 0.15.2 编译。在存有 Aurora 整包目录和辅助脚本的私有目录中运行。用 Windows PowerShell 传递带逗号的选项时保留单引号。仅测试自己信任的本地工具包。

```sh
zig cc -O2 -s -Wall -Wextra -Werror -target x86_64-linux-gnu tools/odin3-translation-sample.c -ldl -o odin3-sample
zig cc -O2 -s -Wall -Wextra -Werror -target x86_64-windows-gnu tools/odin3-translation-sample.c '-Wl,--subsystem,windows' -ld3d11 -luser32 -o odin3-sample.exe
python3 tools/odin3-compat-test.py "$testdir" fex wayland --fex-override drm,GL
python3 tools/odin3-compat-test.py "$testdir" proton wayland --tool "$arm64_ge"
python3 tools/odin3-compat-test.py "$testdir" proton x11 --tool "$arm64_proton" --vulkan
```

### 逐游戏显示选择和双接口复测

在大屏游戏页的“兼容性”中选择显示方式。默认优先请求原生 Wayland。只有识别到所选工具或游戏自带的驱动时才会增加参数。可以选择 Xwayland 或“沿用游戏显示设置”恢复不添加参数的行为。Aurora 不会因此切换 Proton、重建前缀或写回 Steam。自定义环境变量、启动选项中的变量和已有的逐游戏 FEX 配置优先。页面每次进入和更改兼容工具后重新检查，启动时再核对一次。功能限于专用 Odin Wayland 登录。

- Linux 路径只考虑带有两个显示后端的 x86-64 SDL2 游戏。打包的 `libexec/odin3-fex-wayland.json` 内容须与可执行文件预期完全一致。只在子进程中设置 `FEX_APP_CONFIG` 与 SDL 视频驱动，不写用户配置。遇到脚本、未识别的程序、缺少文件或手动配置时沿用原设置。
- Windows 路径先核对 ARM64 工具、对应位数的 Wine 模块和启动脚本的 Wayland 支持。GE-Proton11-7-aarch64 和系统的 CachyOS 11.0 ARM64 支持这条路径，二者启用后可能关闭工具自身的 Steam Input。检测到 Aurora 需要手柄转译时不追加显示变量。当前检查只说明驱动具备相应入口，不能证明输入、HDR 和硬件直出。
- 系统目录内的 CachyOS 工具支持原生 Wayland，现有 Windows 样本的逐游戏映射与前缀版本都与它一致。样例没有使用该前缀。直接调用 Proton 的沙箱测试尚不覆盖完整 Steam Linux Runtime 容器、游戏内 SDK 或发行商登录。

增加 `--coexist` 模拟同时开放两种显示接口，保留运行工具默认输入选项。先做 4 组单接口、8 组双接口，再轮换追加 20 组。共 32 组，31 组通过。其中双接口下 CachyOS + Wayland + Sway Vulkan 有 1 次在 180 次呈现后销毁交换链异常，退出码 3，窗口未及时回收。原组合合计 5 / 6，CachyOS + Wayland + Sway GLES2 为 6 / 6，GE + Wayland + Sway Vulkan 为 6 / 6。样例在临时命名空间结束后均未留下进程。保留失败记录和两个渲染器。Wayland 组的 Wine 日志包含 BT.2100、scRGB 和输入法协议警告，不能把 SDR 通过等同于 HDR 或中文输入通过。

## Steamworks 调用与使用许可

Aurora 用 Rust 实现可观察的交互行为。界面、输入状态、合成器和系统会话管理可以通过已有开源组件的公开接口实现。涉及 Valve 服务、专有二进制或游戏要求的授权时，按具体功能单独核对。

| 请求 | 公开资料能确认的行为 | 实现边界与需要说明的差异 |
| --- | --- | --- |
| 游戏初始化 | [Steamworks API 概览](https://partner.steamgames.com/doc/sdk/api)说明 SteamAPI_Init 的成功条件。游戏也可调用 SteamAPI_RestartAppIfNecessary 尝试重新启动 | 游戏携带的 SDK、Aurora 自有实现、官方库、无界面宿主和官方客户端界面分开记录。禁止自动打开官方界面。游戏自主要求重启的路径也须实测 |
| 成就和统计 | [Valve 的统计说明](https://partner.steamgames.com/doc/features/achievements)区分本地状态、提交和成功回调 | 显示已有成就、游戏上报、服务端确认是三个验收点。仅有缓存不能当成已上传。不得伪造服务端确认 |
| 输入和键盘 | 公开手柄动作和键盘 API 有明确的状态、事件与回调时序 | 先以本地合成事件验证 Rust 逻辑，再核对目标架构实际接入情况。参见[输入研究](odin3-input-research.zh-CN.md)、[键盘研究](odin3-keyboard-research.zh-CN.md)和[快捷菜单与 Decky](odin3-decky-research.zh-CN.md) |
| 登录、库、下载、好友及在线状态 | [Web API 条款](https://steamcommunity.com/dev/apiterms)和[接口说明](https://partner.steamgames.com/doc/webapi_overview)授权范围限于对应的 API 和条件。SDK [分发文件说明](https://partner.steamgames.com/doc/sdk)也只说明对应 SDK 文件 | 不能将 Web API 范围扩大到客户端通信协议。现有 Aurora 代码或可用的本机文件不能替代授权证据。已有功能按实际服务和调用方式逐项复核 |

[Steam 订户协议第 2.G 节](https://store.steampowered.com/subscriber_agreement/#2)对专有软件的复制、逆向、修改以及网络功能的通信协议仿真和重定向设有限制。核对时须考虑协议例外、适用法律、另行授权和具体用途。编程语言本身不能决定许可，公开文档也没有给出对所有客户端接口重写或加载官方库的通用授权。

每项需要 Steamworks 的功能应留下记录，说明实际触发条件、可复现证据、公开来源、允许范围、Rust 可实现部分、仍受限部分、候选官方组件及其联网、资源和退出行为。证据不明确时标为待确认，不自动推定禁止，也不据此自动加载。必须使用官方组件时先说明依据，确认该使用方式允许且符合用户决定。官方界面每次另行确认，未确认时保持当前会话。
