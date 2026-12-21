# Odin 3 的手柄、动作层和游戏内菜单

2026-12-15。源码基线为 `5b9f7a6`。掌机侧只查系统软件包、设备描述、D-Bus 属性与接口，未订阅按键、切换目标或启动游戏。下文分别记录公开约定、当次观测和待验证的设计。

## 公开约定

| 范围 | 已知行为与依据 |
| --- | --- |
| 游戏收什么 | [Valve 的手柄模拟说明](https://partner.steamgames.com/doc/features/steam_controller/steam_input_gamepad_emulation_bestpractices)区分传统手柄模拟、键鼠模拟与 Steam Input 动作 API。Linux 通过驱动提供模拟输入。公开文档没有指明这台机器上 Steam 使用哪一个驱动。Linux 的 [uinput](https://docs.kernel.org/input/uinput.html) 能从用户态创建其他进程可见的虚拟设备。 |
| 动作从哪里来 | [动作清单](https://partner.steamgames.com/doc/features/steam_controller/action_manifest_file)按控制器类型及优先级引用布局。[ISteamInput](https://partner.steamgames.com/doc/api/ISteamInput?language=english) 按手柄句柄设置动作集，更新帧后查询数字、模拟动作及来源。全手柄句柄可广播设置。`GetActiveActionSetLayers` 的输出数组上限为 16 个句柄。 |
| 动作层 | [Valve 的动作层规则](https://partner.steamgames.com/doc/features/steam_controller/action_set_layers)要求切换到另一动作集时清空旧层，重复启用同一集时保留。多层按启用次序叠加，后层覆盖冲突。重复启用已有层不会改变顺序，移除再启用才到顶层。 |
| 菜单与输入焦点 | [Steam Deck 快捷键](https://help.steampowered.com/en/faqs/view/69E3-14AF-9764-4C28)确认 Steam + X 唤起键盘。[覆盖层通知](https://partner.steamgames.com/doc/api/ISteamFriends#GameOverlayActivated_t)告知游戏覆盖层的开关状态。[Gamescope 上游](https://github.com/ValveSoftware/gamescope/blob/master/src/steamcompmgr.cpp)通过 `STEAM_INPUT_FOCUS`、`isOverlay` 和 `inputFocusMode` 处理窗口焦点。单凭焦点变化不能证明游戏已暂停或停止读取手柄。 |
| 手柄事件去向 | [SDL3 后台事件选项](https://wiki.libsdl.org/SDL3/SDL_HINT_JOYSTICK_ALLOW_BACKGROUND_EVENTS)允许失焦应用继续接收事件。[InputPlumber 0.83.0](https://github.com/ShadowBlip/InputPlumber/blob/v0.83.0/docs/usage.md#intercept-mode)支持不拦截、默认由 Guide 触发拦截、拦截全部、仅拦截手柄四种模式。其 [set_intercept_mode](https://github.com/ShadowBlip/InputPlumber/blob/v0.83.0/src/input/composite_device/mod.rs) 在开始拦截时清理相应目标状态。 |

## 本机与 Aurora 的证据

- Armada 软件包为 InputPlumber 0.83.0、SDL3 3.4.20、terra-gamescope 3.17.0 系列。`org.shadowblip.InputPlumber` 的 `CompositeDevice0` 当时名为 AYN Odin 3，`InterceptMode=0`，目标为 `deck-uhid`、`xb360`、`keyboard`、`mouse`。`DbusDevices` 指向的接口声明了 `InputEvent` 和 `TouchEvent`。此时枚举到两个手柄目标，是否导致游戏双输入仍需实测。
- 系统文件 `/usr/share/inputplumber/devices/50-ayn_odin3.yaml` 声明实体手柄、背键和 IMU。其 `capability_maps/rsinput_type1.yaml` 将 BTN_BACK 映射为 QuickAccess，将 BTN_Z、BTN_C 映射为左右背键。D-Bus 能力表包含 Guide、QuickAccess、陀螺仪和加速度计。能力声明无法证明方向、死区、震动、背键或传感器数据可用。
- [Rust 手柄监护进程](../../apps/desktop/src/odin_controller.rs)使用 pidfd、退出信号和 D-Bus 比对主程序、服务实例、设备名称和目标列表，按需临时增加 Xbox 360，退出时只对仍然匹配的集合尝试还原。已打开输入设备文件不等于 SDL 已识别可用手柄。原先基于窗口标题和 X11 属性的探测已从新会话移除。
- [pads.rs](../../crates/client/src/pads.rs) 的 Linux `read_loop` 开启 SDL3 后台接收和 Deck HIDAPI，初始化失败时回退到 evdev/js。`run_sdl_linux` 可驱动 [vpad_linux.rs](../../crates/client/src/vpad_linux.rs) 的 uinput 手柄和震动回传，按 `aurora-vpad/` 标记排除自己的虚拟设备。这无法直接排除 InputPlumber 映射出的第二个同源设备。
- [大屏输入](../../apps/desktop/src/bigpicture/input.rs)在单独松开 Guide 时发菜单事件，Guide + A 或独立 misc 键发快捷菜单，Guide + X 发键盘事件。[handle_pad_press](../../apps/desktop/src/bigpicture/mod.rs) 在窗口失焦且游戏运行时忽略 Guide。窗口内快捷键能用，仍须单独验证游戏内唤起。
- [input_config.rs](../../crates/client/src/input_config.rs) 的 `inspect_local` 与 `binding_document` 读取布局。[动作实现](../../crates/steamclient/src/input.rs)基线中的 `activate_set` 切换时未清空旧层，`activate_layer` 仅改指定句柄。`Bindings::active` 以整个 source 合并，局部覆盖待测。该 crate 的单测通过也不能证明 ARM64 游戏已接入动作 API，须核对[构建产物](../../.github/workflows/linux-arm64.yml)和实际启动路径。

## 游戏内按钮恢复

`347a2b1` 开始在 ARM64 对专用菜单进程做私有 D-Bus 测试。接管需独立 Odin 会话、Wayland、非演示、显式开启 `AURORA_MENU_CONTROLLER=1` 和游戏正在运行，默认关闭。模拟测试不连接系统总线。

- 只支持已核对的 InputPlumber 0.83.0 设备、默认文件和活动 YAML 摘要。只把 Guide 和 QuickAccess 追加到内存副本。保留原映射和虚拟目标。
- 菜单内临时接管手柄，等图层退出和按钮松开后归还。四秒未响应或长按 Guide 三秒触发恢复。关闭后漏掉松键最多等待 850 毫秒。
- GUI 通过匿名套接字保留本次服务实例和映射凭据，双方确认后才允许写入。GUI 退出由监护进程恢复，监护进程被强杀由 GUI 读取线程重新核验并恢复。不改写目标列表。服务换主、配置被外部接管或未取得拦截权时不强制覆盖。
- 两进程同时被强杀、总线中断、休眠唤醒、摇杆方向、双发和游戏实际收到的输入仍须实测。

## KWin 原生会话的接管边界

本机 0.83.0 的设备能力表含独立 Guide 与 QuickAccess。只读查询当前配置时有八条映射，其中 QuickAccess2 映射为截图，Keyboard 映射为 Guide 加 North，未发现对独立 QuickAccess 的重新映射。只核对了配置和信号类型，未采集实体按键。

| 阶段 | 上游实现 | 在 Aurora 中需要验证的行为 |
| --- | --- | --- |
| 设备翻译 | [handle_event](https://github.com/ShadowBlip/InputPlumber/blob/v0.83.0/src/input/composite_device/mod.rs#L952-L1018)先处理设备配置，再决定是否拦截；[write_event](https://github.com/ShadowBlip/InputPlumber/blob/v0.83.0/src/input/composite_device/mod.rs#L1121-L1156)把 D-Bus 事件定向到 D-Bus 目标 | 要在虚拟设备输出前处理专用按键。先用隔离配置测试，不能静默替换其他按键、截图、背键或用户自定义规则 |
| 手柄输出 | [Xbox 目标](https://github.com/ShadowBlip/InputPlumber/blob/v0.83.0/src/input/target/xpad.rs#L242-L268)把 QuickAccess 排成 Guide、South 和相应释放事件；[D-Bus 动作](https://github.com/ShadowBlip/InputPlumber/blob/v0.83.0/src/input/event/dbus.rs#L186-L199)可独立表示 Guide、Quick 和 Quick2 | SDL 已看到组合键时，游戏可能已经收到确认键。不能把菜单弹出当成输入接管成功。对照菜单和游戏两个接收端，逐次记录误触和未释放的按键数量 |
| 拦截模式 | [单键及组合激活逻辑](https://github.com/ShadowBlip/InputPlumber/blob/v0.83.0/src/input/composite_device/mod.rs#L1983-L2108)对多个触发键按组合处理，激活后要管理拦截模式的恢复 | Guide 与 QuickAccess 分开。先验证后端可用，再考虑临时切换模式。进程崩溃、断开或菜单显示失败时必须限时归还。禁止把两键列表当成任选其一 |
| 呈现与焦点 | [XDG 激活协议](https://wayland.app/protocols/xdg-activation-v1)要求合成器决定激活请求是否有效；[Layer Shell](https://wayland.app/protocols/wlr-layer-shell-unstable-v1)可选择覆盖层与键盘交互 | 现有 Wayland Activator 使用托盘提供的令牌。手柄按钮不会自动提供托盘令牌。先验证独立覆盖层显示和撤销，再验证窗口焦点和手柄归属各自恢复。不能靠假造用户激活或反复置顶 |

## Rust 复现与验收方向

1. 用每手柄独立的动作集和有序层栈处理切换。新增的 `cargo test --locked -p steamclient --lib -- input::tests::action_set_` 覆盖多手柄、广播、重复启用、移除再启用、跨集清空及输出边界。对真实游戏另测动作来源、图标、震动和本地多人。
2. 分开管理窗口焦点和手柄事件接收者。候选流程是游戏接收输入、菜单接管、松开组合键后归还。通过 D-Bus 动态发现设备，记录原模式，只有仍持有自己设置的状态时才还原。不可直接把全局拦截常驻。先确认本机 Guide、QuickAccess 是否均可触发，如何避免同源设备双发，以及异常退出后由谁恢复。
3. 分别验证 SDL、原生动作游戏、Proton 和非 Steam 游戏。覆盖长按、摇杆未回中时开关菜单、软键盘、手柄断接、休眠和异常退出。每次菜单只打开一次，游戏不收到菜单操作，返回后无卡键、无重复手柄。对比进入前后的目标、拦截模式和焦点。菜单不可用时报告原因，禁止自动启动官方 Steam 界面。
