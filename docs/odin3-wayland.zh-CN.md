# Odin 3 的原生 Wayland 游戏会话

2026-12-15。当前以掌机已有的 **KWin Wayland 独立会话**为基线，优先验证 Sway。最终依据[同机对照](odin3-compositors.zh-CN.md)选择，先验收原生直出和功能完整性。目标由独立合成器通过 DRM/KMS 管理实体屏幕，Aurora 是主界面。会话不启动 Gamescope 或 Plasma 桌面。游戏优先使用自身支持的窗口系统，旧游戏通过 Xwayland 进入同一个合成器。

## 选择依据

- 设备已安装 Armada 打包的 KWin 6.8.4、Cage 0.3.1、wlroots 0.20.2、Xwayland 24.1.15 和 Mesa 26.3.1。KWin 具有可直接调用的 DRM、虚拟输出、Xwayland 及跟随主客户端退出的运行选项。实机已用帮助命令核实，对应的公开实现见 [main_wayland.cpp](https://github.com/KDE/kwin/blob/master/src/main_wayland.cpp)。
- [Cage](https://github.com/cage-kiosk/cage)专注单个最大化应用。本任务还要同时管理启动器、游戏、确认框、触屏键盘和快捷菜单。[Smithay](https://github.com/Smithay/smithay)支持用 Rust 构建合成器，但选用它需要自行完成输出管理、窗口策略、输入、热插拔和休眠恢复。KWin 已在本机提供成熟基础，Rust 开发集中在 Aurora 的游戏会话、菜单和交互。
- [Xwayland](https://wayland.freedesktop.org/docs/html/ch05.html)让 X11 客户端兼容 Wayland 桌面。分别检查主界面和每个游戏。会话变量或出现 Xwayland 进程均不足以判断某个窗口的类型。
- [直接扫描输出](https://zamundaaa.github.io/wayland/2021/12/14/about-gaming-on-wayland.html)有机会减少合成开销。旋转、缩放、颜色处理、缓冲区格式和叠加层都可能使某一帧必须合成。选用 KWin 不代表延迟或功耗已经优于旧会话。

另见 [Denial 0.7.1 的兼容性评估](odin3-denial.zh-CN.md)。它有 Fedora 44 ARM64 包，直出值得对照测试。官方外壳依赖 Flutter，当前不纳入默认会话。

## 本机显示证据

| 观察位置 | 结果 | 意义 |
| --- | --- | --- |
| 只读 DRM 连接器信息 | msm_dpu 驱动的 DSI-1 内屏，物理方向 1080×1920，时序为 120.000 Hz 和 60.000 Hz，首选 120 Hz | 两种模式均应可选。横屏目标为 1920×1080。触控四角、方向和横竖屏恢复需要实测 |
| 现有 Plasma 的输出配置 | 旋转 270°，缩放 1.35，刷新率 120 Hz，VRR 策略为 Never，HDR 和宽色域关闭 | 仅代表桌面的配置。首次独立会话可复用本机输出方向和模式，需核对游戏实际缓冲尺寸，不能把逻辑尺寸当成渲染分辨率 |
| DRM 只读接口 | EDID 长度为 0。本次只读查询未返回 VRR、HDR 或色彩空间属性 | 不能据此断言面板物理上不支持，也不能宣布 HDR 或 VRR 可用。继续核对 KWin 的实际输出能力、系统补丁和外接屏幕 |
| KWin 上游 [DRM 输出实现](https://github.com/KDE/kwin/blob/master/src/backends/drm/drm_output.cpp) | 检查连接器能力、色彩与 HDR 元数据等条件 | 分别验证软件色调映射、原生 HDR、自动 HDR、实际输出及还原。不得为了通过测试覆盖原配置 |

## 三种验证环境

1. **开发环境**　[ARM64 工作流](../.github/workflows/linux-arm64.yml)分别检查旧式 X11 桌面窗口和 Weston 无头 Wayland 窗口。Wayland 测试没有 DISPLAY，使用临时 HOME 和运行目录。Rust [验证窗口句柄](../apps/desktop/src/odin_session.rs)，只接受 RawWindowHandle::Wayland。测试覆盖启动，不能替代 KWin 或硬件测试。
2. **掌机虚拟屏幕**　单独授权后，使用私有 HOME、运行目录、会话总线和只允许渲染的 GPU 节点。不给予真实账号、游戏库、控制器、物理输出、系统服务或外部网络访问。检查 KWin 虚拟输出、原生窗口、提交画面、退出和清理。与原前台会话分开。
3. **实体屏幕**　先确认无游戏和后台任务，取得本次会话切换同意后，通过独立登录会话从空闲 seat 启动。禁止在已有桌面内嵌套或抢占 DRM。验证 KWin、Aurora 和输入监护进程的启动、退出、异常处理及回退。安装包只提供入口，不写显示管理器或系统默认会话。

[启动脚本](../packaging/odin3/start-aurora-wayland)提供实体和隔离虚拟两种入口。专用 KWin 配置目录与已有 Plasma 配置分开，实体首次启动仅复制已有输出配置。启动 [Aurora](../packaging/odin3/launch-aurora) 前还原原用户配置目录，继续使用原账户与设置。只有实体入口启用 [Rust 手柄监护进程](../apps/desktop/src/odin_controller.rs)，临时目标失效时不得覆盖新设备配置。关闭或切换主会话前要先保存游戏进度。

## 掌机虚拟输出记录

2026-12-15 在隔离环境单独运行掌机自带的 KWin，临时用户目录、私有 D-Bus、软件渲染，没有挂载真实输入设备或 DRM 节点。wayland-info 确认输出为 1920×1080、60 Hz，并有 wp_presentation、zwlr_layer_shell_v1、xdg_activation_v1、wp_fifo_manager_v1、wp_color_manager_v1、wp_fractional_scale_manager_v1 和 wp_tearing_control_manager_v1 等接口。子程序正常退出后，KWin 返回 0，原会话进程和焦点保持不变。这次仅枚举协议，后续发现完全隐藏 GPU 时 KWin 报告合成未启用，测试窗口只有初始 560×400 缓冲区。仅成功连接、收到 configure 或标题正确不足以证明持续全屏显示。

随后仅向命名空间开放 /dev/dri/renderD128，并保留私有用户目录和会话总线。3c0a674 通过 KWin 虚拟入口收到 11 次对应已提交 1920×1080 缓冲区的帧回调。测试结束时向独立命名空间内该客户端发送 SIGTERM，KWin 跟随退出，返回值为 255，无遗留进程。此项覆盖客户端异常退出，尚未覆盖正常注销。单独去除虚拟入口对客户端的软件渲染限制后，KWin 报告使用 Adreno 830 的 OpenGL ES 3.2，Aurora 提交全屏 DMA-BUF 并观察到 64 次全尺寸回调。两次回调数只用于确认有后续帧，采样时长不同。原前台进程和窗口焦点保持不变。

### 复现虚拟屏幕测试

[隔离测试工具](../tools/odin3-wayland-probe.py)用于已核对来源和校验值的解包目录。它在独立的 Bubblewrap 命名空间创建临时 HOME、运行目录和会话总线。只挂载该包的三个可执行文件和可选的 Sway 工具。禁用物理输入、真实网络、自动登录和显示控制节点，允许 GPU 渲染。会话内临时保存 Wayland 协议跟踪，仅打印窗口类型、尺寸、缓冲区计数和进程清理结果。测试进程收到 SIGTERM 后检查合成器是否退出。这个退出路径和用户正常注销分开验证。

```sh
python3 tools/odin3-wayland-probe.py /path/to/unpacked/Aurora-Linux-aarch64
```

[同机对照工具](../tools/odin3-wayland-matrix.py)分别验证每个合成器的功能和呈现反馈，记录方式和启动参数见[对照说明](odin3-compositors.zh-CN.md)。测试不使用系统默认会话，不启动游戏，不需要改动手柄配置。请勿直接在真实用户环境手动设置隔离标志来运行虚拟入口。

## Sway 独立入口和前台窗口

[会话管理进程](../apps/desktop/src/odin_sway.rs)使用私有配置启动与系统分开的 Sway 1.12。启动时从合成器取得 Wayland 和 IPC 地址，并核对两个 Unix 套接字的对端 PID、UID。Aurora 单独继承筛选出的显示地址。实验开关和实验库目录仅传给 Sway。无图形环境、专用登录会话、已确认的回退入口均就绪后才可以进行实体屏幕测试。隔离模式拒绝 KMS 节点、实体输入和系统总线，正常入口拒绝已有的图形会话。

打包时将原版 Sway 目录内容置于 Aurora 安装目录的 `libexec/sway/`，可选实验包放在 `libexec/sway-rotation/`。两份均保留许可证。默认使用原版、GLES2、120 Hz、1 倍缩放。Sway 的 90° 和 270° 分别做单独试验，应用层旋转、KMS 的 rotation 掩码与实际手持方向必须分别核实。

| 2026-12-15 实验 | 结论 |
| --- | --- |
| [c1d9f2d](https://github.com/54pkp/Aurora-ARM64/actions/runs/49371346591) 的演示应用和虚拟屏幕 | SHA-256 `bf619fa7307abdb29674d7a448fbe3bbcf8958c7ae17152fa70078f888b9c9f4`。157 个测试通过，1 个忽略。掌机上 6 组分别覆盖 Sway 原版、私有库关闭和开启旋转试验，GLES2 和 Vulkan，60 和 120 Hz。各次均有 1920×1080 DMA-BUF、原生全屏及焦点。分别向管理进程、客户端和合成器发送 SIGTERM，各 2 组，均清理完毕。管理进程每次 1.1 秒空闲观察中 CPU tick 增量均为 0，不代表整个会话的开销 |
| c1d9f2d 再开全屏测试客户端 | 两种渲染器都复现游戏失去全屏。测试客户端已经收到 1920×1080，随后捕捉到启动器额外的 set_fullscreen 请求。旧逻辑在失去全屏后会间隔 500 毫秒再次要求全屏。新增 [Sway IPC](https://github.com/swaywm/sway/blob/1.12/sway/sway-ipc.7.scd) 关闭事件恢复策略，回归要求同时验证第二窗口持续呈现及关闭后的返回 |
| [4a39331](https://github.com/54pkp/Aurora-ARM64/actions/runs/49373741198) 双窗口回归 | SHA-256 `8f9b13afd928384a4ac7a4f8f36d5ca06315aca3f03dd7b39238e8df036b228b`。159 个测试通过，1 个忽略。为下列前 6 条命令分别增加 `--game`。5 组 120 Hz 各收到 240 帧，1 组 60 Hz 收到 120 帧。6 次均观察到 Aurora 失去全屏和焦点，探针取得全屏和焦点，探针退出后 Aurora 恢复全屏和焦点。退出会话无测试进程残留。虚拟屏回调数不能推算真实帧率、延迟或直出 |

在已核对的解包根目录使用[测试工具](../tools/odin3-session-test.py)。测试窗口使用 [EGL 呈现探针](../tools/odin3-present.c)，不启动实际游戏。按 [Sway 的窗口匹配规则](https://github.com/swaywm/sway/blob/1.12/sway/sway.5.scd)区分平铺和浮动窗口。生产环境仍需覆盖非全屏游戏、启动器、多窗口、对话框、外屏和 Xwayland。

```sh
python3 tools/odin3-wayland-matrix.py "$testdir" sway session --hz 120
python3 tools/odin3-wayland-matrix.py "$testdir" sway-vk session --hz 120 --stop client
python3 tools/odin3-wayland-matrix.py "$testdir" sway session --hz 60 --rotate --stop compositor
python3 tools/odin3-wayland-matrix.py "$testdir" sway session --hz 120 --lab disabled --stop client
python3 tools/odin3-wayland-matrix.py "$testdir" sway session --hz 120 --lab enabled --stop compositor
python3 tools/odin3-wayland-matrix.py "$testdir" sway-vk session --hz 120 --lab enabled
python3 tools/odin3-wayland-matrix.py "$testdir" sway session --hz 120 --game
```

### 游戏内菜单与直出的关系

在 [layer-shell](https://wayland.app/protocols/wlr-layer-shell-unstable-v1) 上按需创建独立的透明图层，先空提交，收到 configure 后应答并创建 EGL 窗口。主界面和游戏无需共享渲染上下文。关闭时必须销毁窗口、图层和连接。菜单在场时允许合成，关闭后由合成器和 DRM 共同决定是否能再次直出。在物理会话中，另查平面与 [wp_presentation](https://wayland.app/protocols/presentation-time) 的对应关系。虚拟屏没有面板响应时间。

[d16fd57](https://github.com/54pkp/Aurora-ARM64/actions/runs/49375171475) 的测试包 SHA-256 为 `69286c3f2ce80575095bc99008f85abcc033c1a4237a437263e1fd0b87dc9195`。161 项通过，1 项忽略。掌机隔离会话中，测试输入依次打开主菜单、系统、Decky、关闭、系统、性能、关闭。实测 6 组 Sway、2 组 KWin 均创建及销毁两次，启动器文件描述符数回到原值，第二轮关闭的线程数与第一轮关闭一致。隔离画面中简体中文和半透明背景可见。没有连接实际 Decky、手柄、账号或实体面板。KWin 下没有通过 Sway IPC 确认焦点。

| 合成器 | 并行探针 | 已呈现 / 测量帧数 | 首次打开 / 再开，毫秒 |
| --- | --- | ---: | ---: |
| Sway GLES2，120 Hz | 不取图 | 838 / 840 | 49.3 / 49.3 |
| Sway Vulkan，120 Hz | 不取图 | 840 / 840 | 49.1 / 49.4 |
| Sway GLES2，60 Hz，反向 | 不取图 | 419 / 420 | 49.0 / 49.2 |
| Sway Vulkan，120 Hz，实验开 | 不取图 | 840 / 840 | 49.1 / 49.5 |
| Sway GLES2，120 Hz | 取 4 幅画面 | 834 / 840 | 49.2 / 49.4 |
| KWin，60 Hz | 不取图 | 420 / 420 | 40.4 / 16.4 |

上述打开时间仅为发送模拟指令至测试程序发现 UI 状态标志的时间，受 8 毫秒采样步长影响。取图可能干扰合成。单次结果不能判断物理延迟、是否直出或谁更快。另两组不带测试窗口。新探针将测试程序观察值、主线程处理时刻和含可见内容的首帧呈现时刻分开，只有同源单调时钟才计算时间差。

```sh
python3 tools/odin3-wayland-matrix.py "$testdir" kwin session --menu --game
python3 tools/odin3-wayland-matrix.py "$testdir" sway session --hz 120 --menu --game
python3 tools/odin3-wayland-matrix.py "$testdir" sway-vk session --hz 120 --menu --game
```

`--screens` 仅允许在 Sway 隔离菜单用例下附加，要求根目录提供已校验的 Fedora ARM64 grim。只截取隔离虚拟输出并导出至新建临时目录。示例画面与原始跟踪不提交仓库。

## 菜单首次呈现对照

`09fa8b6` 收到输入时直接唤醒被遮挡的窗口逻辑，并合并重复请求。无需周期性刷新。Odin 3 轮换五种配置，每种从全新隔离会话开始运行五次。保持测试游戏全屏，打开主菜单、切换到系统和插件，关闭后重开系统菜单、切换性能页并关闭。无截图。单位为毫秒，首开和重开各取五次中位数，切页取十五次操作的中位数。

| 虚拟输出 | 主线程确认首开 | 首次可见呈现 | 切页呈现 | 重开呈现 | 游戏收到呈现反馈 |
| --- | ---: | ---: | ---: | ---: | ---: |
| KWin 60 Hz | 5.66 | 48.01 | 30.84 | 41.63 | 2097 / 2100 |
| Sway GLES2 60 Hz | 5.75 | 27.73 | 14.66 | 23.38 | 2100 / 2100 |
| Sway Vulkan 60 Hz | 5.80 | 29.31 | 11.70 | 22.53 | 2100 / 2100 |
| Sway GLES2 120 Hz | 5.71 | 23.17 | 9.45 | 26.86 | 4196 / 4200 |
| Sway Vulkan 120 Hz | 5.05 | 23.70 | 9.41 | 25.18 | 4200 / 4200 |

起点是隔离测试端发送事件。呈现计时取含可见顶点的帧的 `wp_presentation` 反馈，需要同源单调时钟。旧方法每 8 毫秒观察一次，本轮该口径首开中位数为 KWin 8.1、Sway 各组 8.3，不能与呈现时间混用。125 个菜单呈现时刻均有反馈。游戏分母为提交数，未收到反馈的提交不自动归因为掉帧。

25 次都正常退出，关闭后客户端文件描述符数回到初始值。Sway 20 次均通过 IPC 确认退出后启动器重新全屏。KWin 无同一 IPC 指标。两者虚拟输出时钟和实现不同，仍须用实体屏核实输入延迟、功耗、直出与切回。保留 Sway 两个渲染器做实体对照。

## 菜单空闲与释放

2026-12-15，掌机虚拟输出，Aurora `a320b4a`，包 SHA-256 `63cc7edc1b31b797b432794de14f52bcab79c3b2a558228acdea78f79376a764`。用 `0c09d42` 的 `odin3-present` 和 [压力测试](../tools/odin3-scanout-test.py) 的 `--rehearse --stress`。每组交替开关主菜单和快捷菜单各 6 次。合成器和演示界面均在隔离环境中运行，游戏样例最后一帧确实显示后停绘，继续响应 Wayland 事件。

| 后端 | 覆盖期间 CPU | 12 次关闭后 CPU | 主菜单关闭响应 ms | 快捷菜单关闭响应 ms |
| --- | ---: | ---: | ---: | ---: |
| KWin 60 Hz | 0.228% | 0.266% | 288.2 | 254.5 |
| Sway GLES2 60 Hz | 0 | 0 | 302.9 | 243.5 |
| Sway Vulkan 60 Hz | 0 | 0 | 302.1 | 254.0 |
| Sway GLES2 120 Hz | 0 | 0 | 286.4 | 249.6 |
| Sway Vulkan 120 Hz | 0 | 0 | 289.2 | 248.8 |

CPU 取 Aurora 演示进程各线程 `schedstat` 运行时间增量之和除以约 3 秒实测间隔，100% 等于一个核心。上述窗口两端线程一致。零表示该窗口没有记录到调度时间。未包含登录、下载、真实手柄与用户插件，也没有测电池功耗。关闭响应是发送返回键到界面决定销毁图层的中位数，受 280 和 240 毫秒动画影响。每次都另行确认绘制线程消失。60 次关闭后文件描述符数均为 36。第二次到第十二次关闭的 PSS 变化为 −10004 至 +1044 KiB，尚不能据此证明长时间无泄漏。

大屏设置的「即时开关菜单」默认关闭。打开后主菜单和快捷菜单直接显示并取消滑出等待，仍保留二次确认、逐级返回和释放手柄前的清理。取消勾选恢复原动画。

即时模式复测使用 `8698800`，包 SHA-256 `04137d69a1e0f20114b20e724db812a381457eab3d028fe590a5e1e5c952322c`。测试在空白主目录中写入 eframe 的 `app.ron`，经应用的正常启动路径载入。每组 12 次，开关合计 60 个周期。以下各时间单位为毫秒。

| 后端 | 打开至首个可见帧 P50 | 主菜单关闭响应中位数 | 快捷菜单关闭响应中位数 | 线程消失 P50 / P95 |
| --- | ---: | ---: | ---: | ---: |
| KWin 60 Hz | 45.09 | 0.1 | 7.6 | 12.50 / 25.09 |
| Sway GLES2 60 Hz | 21.81 | 0.5 | 11.0 | 12.71 / 24.91 |
| Sway Vulkan 60 Hz | 25.24 | 0.8 | 7.4 | 12.70 / 25.12 |
| Sway GLES2 120 Hz | 22.37 | 0.1 | 5.0 | 12.59 / 25.18 |
| Sway Vulkan 120 Hz | 26.46 | 0.1 | 4.0 | 12.61 / 25.14 |

P50 和 P95 按最近秩统计，单侧菜单 6 次的中位数取中间两个值的均值。线程消失用 12 毫秒间隔采样，包含观察延迟。60 次均释放线程，关闭后文件描述符均为 36。覆盖与关闭后的空闲窗口，KWin 上的 Aurora 占单核 0.245% 和 0.226%，Sway 四组均为 0。此处没有实体扫描输出、手柄回交或端到端延迟的测量结果。

## 虚拟首页驻留

在同一台掌机用 0133586 的 `--demo` 前台和原生 Wayland 全屏，分别让 [会话测试](../tools/odin3-session-test.py) 的 `--idle 60` 每 5 秒取样。每组一次。CPU 取第 5 至第 60 秒的用户和内核 tick 差，100% 为一个核心。PSS 取第 60 秒的比例分摊内存，合计先相加再取整。最后一列为这 55 秒内 Aurora 的 PSS 增量。每次采样均来自目标进程，不含守护进程或其他会话。

| 合成器和标称 Hz | Aurora CPU | 合成器 CPU | Aurora MiB | 合成器 MiB | 合计 MiB | Aurora 变化 KiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| KWin 60 | 0.20% | 0.09% | 117.9 | 171.0 | 288.9 | +280 |
| Sway GLES 60 | 0.18% | 0.04% | 116.5 | 56.9 | 173.3 | +248 |
| Sway Vulkan 60 | 0.18% | 0.04% | 118.3 | 44.1 | 162.4 | +204 |
| Sway GLES 120 | 0.18% | 0.04% | 113.7 | 55.5 | 169.1 | +204 |
| Sway Vulkan 120 | 0.16% | 0.02% | 128.3 | 43.9 | 172.1 | +8492 |

60 Hz 组中 Sway Vulkan 的合计值最低。120 Hz 组的一次额外分配足以改变排序，需长时间复测。五次末次取样的 SwapPss 均为零，合成器 PSS 在第 5 和第 60 秒相同。这里保留了协议追踪，未登录，未连接真实手柄，也没有加载真实游戏库。不能据此预测登录后的内存、整机功耗、直出或游戏帧率。

## 游戏内页面

`1dd215b`，ARM64 测试 186 项通过、1 项忽略。包 SHA-256 `cda526e712720d429bea36ebbb1bbd3eeb15a2a2c1711b0b49f45e25f9c56998`。2026-12-15 在掌机的 KWin 虚拟 60 Hz、Sway GLES2 和 Vulkan 虚拟 60/120 Hz 五组上，用 [--pages](../tools/odin3-scanout-test.py) 分别开启和关闭即时菜单。每轮先从 Guide → 主页 → 库 → 快捷菜单 → 性能 → 库 → 退出，再从 Guide → 主页 → 库 → 主页 → 退出。

共 10 轮、20 条路线，100 个可见页面收到呈现反馈、20 次收到关闭通知且绘制线程退出，关闭后文件描述符数均为 36。另一次 Sway 120 Hz 隔离截屏确认主菜单的「返回游戏」、简中主界面、库的筛选焦点和性能页。演示环境无真实安装游戏或用户账号。进游戏后的手柄交接、触控、游戏详情、网页和在线页面另测。游戏内浏览不会继承启动器自己的页面堆栈。关闭游戏后的登录和桌面操作仍留在启动器。

## 必须独立验收的环节

- **窗口与输入**　游戏分组供跟踪后代进程使用。应用 ID 和进程组不授予抢焦点权限。需要在真实 KWin 下检查激活令牌、游戏子窗口、焦点回退、手柄事件是否穿透菜单，以及 Guide、快捷键和输入法是否在后台可用。
- **呈现**　比较同一游戏、相同渲染分辨率、刷新率、电源状态和热稳定条件。分别记录无菜单、开菜单、关菜单、开启补帧和关闭补帧。若合成器提供 [wp_presentation](https://wayland.app/protocols/presentation-time)，按提交与呈现反馈计算帧间隔 P50、P95、P99、丢弃次数和跨刷新周期次数。60 Hz 与 120 Hz 每周期约为 16.67 ms 和 8.33 ms。显示反馈、游戏内部帧时间和输入到屏幕延迟分开报告。
- **显示与功耗**　记录直接扫描输出、显式同步、撕裂控制、可变刷新、分数缩放、HDR 和功耗的实际支持与启用情况。菜单、键盘、游戏和后台空闲分开测。保持原自动 HDR 和独立游戏设置。
- **插件**　[迁移审计](odin3-decky-research.zh-CN.md)指出 LSFG 的专用输出表面与部分时序逻辑依赖 Gamescope；需要独立的 Wayland/Vulkan 适配。须实测实际输出尺寸、重复帧、输入坐标和时序，不能把能打开配置页当作已兼容。
- **恢复**　只退出本次创建的进程，不按名称批量结束用户的程序。游戏、桌面配置、存档、SD 卡和固件保持不变。保留旧启动包供回退。原会话只作对照和恢复，最终方案不依赖 Gamescope。

## 菜单停留期间的长帧

在 Odin 3 上用 c0f77e9 的客户端和新增计时脚本做 40 轮隔离测量。每轮 5 秒，记录同一单调时钟上的游戏提交、呈现和 Guide 图层呈现。首批 14 组有菜单与 14 组无菜单配对，再增加 12 轮图层时间对齐。17 轮无菜单对照的 5700 次提交均呈现。23 轮有菜单共提交 7500 次，其中 7485 次呈现，15 次被丢弃。菜单稳定窗口内有 15 个超过 1.5 个游戏帧周期的间隔。丢弃数是整个测试时段的统计，长间隔仅统计稳定窗口，两者不可互相替代。

- 60 帧游戏配 Sway 虚拟 60 Hz，GLES2 和 Vulkan 在开启动画和即时菜单两种情况下各出现一次 32.17～32.30 毫秒的间隔，同时游戏提交间隔约 16.67 毫秒。只改虚拟输出至 63 Hz 时变为 30.16～30.24 毫秒，改为 120 Hz 后四轮均低于 25 毫秒。KWin 一轮出现 50 毫秒，另一轮未出现。
- 额外 12 轮中，6 个长间隔中间均有一次 Guide 呈现。60 Hz 下的两次间隔约 16 毫秒，120 Hz 下约 8 毫秒。与 [wlroots 无头后端的整毫秒相对计时](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/backend/headless/output.c#L25-32)有关，实体 DRM 采用另一条路径。不能据此判定内屏丢帧、触控延迟或合成器排名。
- [脚本](../tools/odin3-scanout-test.py)的 `--control` 模式不发 Guide，`--virtual-hz` 只改变 Sway 虚拟输出。两项均拒绝物理模式。对连续呈现的两个端点，呈现间隔等于中间所有提交间隔之和加末帧等待与首帧等待之差。脚本同时保留跳过的提交数和最长提交间隔。此处等待从调用 eglSwapBuffers 前起算，包含交换及调度，不能把它全部算作合成器或 GPU 耗时。

### 相同画面的重提交

fce86e8 在游戏内图层比较相邻的 egui 画面。只在静止状态、缩放、裁剪、网格、顶点颜色、纹理号和索引全部一致且本帧没有纹理修改时省略提交。动画帧、回调绘制、尺寸变更和释放纹理照常发往渲染线程。保存上一次几何数据时设 2 MiB 上限。未向合成器提交时保留当前可用的帧回调名额，不引入刷新循环。测试日志只在无账号的隔离演示中启用。

同机复跑最后 12 组，每版 4800 次提交，均有 3 组无菜单对照。菜单稳态长间隔从 6 个降到 0 个。有菜单的 9 组各省略 3 次内容相同的提交。下面列出游戏在菜单稳态时的帧间隔第 99 百分位，单位毫秒。

| 测试场景 | c0f77e9 | fce86e8 |
| --- | ---: | ---: |
| Sway GLES2，60 Hz | 32.225 | 16.726 |
| Sway GLES2，60 Hz，即时 | 32.189 | 16.748 |
| Sway Vulkan，60 Hz | 32.226 | 16.706 |
| KWin，60 Hz，即时 | 16.667 | 16.667 |
| Sway GLES2，120 Hz | 8.582 | 8.433 |
| Sway Vulkan，120 Hz，即时 | 9.740 | 8.464 |

全时段丢弃 12 → 9，两版均有 7 次来自游戏 60 帧、虚拟输出 58 Hz 的错频对照。新版剩余 2 次在 Sway 和 KWin 的即时菜单测试，均在稳态窗口之外。120 Hz 时少数长帧可能落在 P99 以外，因此另外记录超限次数。真实 LSFG 图层和 vkcube 的 6 组回归全部更新了实时状态，关闭后还收到 541～695 次游戏缓冲区挂接，两个焦点检查均通过。虚拟画面不计入实屏直出或实际游戏验收。
