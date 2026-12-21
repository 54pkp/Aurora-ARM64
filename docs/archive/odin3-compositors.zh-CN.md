# Odin 3 上的 Wayland 游戏合成器对照

2026-12-15。目标是 Aurora 独立游戏会话。先验证原生直出和游戏模式功能，再比帧时间及输入延迟，接近时比较能耗。保留 KWin 作对照，优先验证 Sway。没有找到同一台 Odin 3、同一画质和同一游戏场景足以直接选出赢家的公开对照。数据包括这台掌机的隔离测试与[首轮内屏实测](#odin-3-首轮内屏实测)。

[Clarion 验证记录](../odin3-clarion.zh-CN.md)包含 ARM64 构建、软件 Vulkan 下的 Aurora 菜单、横屏方向回写和边界触摸实验。其实体输出受颜色管理策略限制，需独立验证。

## 决定直出的关键条件

1. 内屏 DSI-1 的时序是 1080×1920，60 或 120 Hz。游戏一般提供 1920×1080 横向图像。既要核实是否创建了原生 Wayland 窗口，也要追踪实际游戏缓冲区有没有直接交给扫描输出平面。客户端使用 DMA-BUF、全屏、GPU 渲染或者帧数达到刷新率均不足以证明直出。
2. [Armada 的内核改动](https://github.com/armada-os/armada/blob/55f73167ee8a856f6cb5e05561151ee3fb2d82b9/packages/kernel/patches/0066-drm-msm-dpu-enable-inline-rotation.patch#L4-L21)给特定 VIG 平面开放 90°/270°，要求支持的 UBWC 格式和不超过 1088 的旋转前高度。1080 满足高度条件。线性缓冲区、格式或 modifier 不匹配仍可能失败。本机只读查询发现主平面公布四个方向，观察时的旋转掩码为 8。它只描述当时的会话，仍要检查具体程序的缓冲区。
3. [KWin 6.8.4](https://github.com/KDE/kwin/blob/v6.8.4/src/compositor.cpp#L487-L537)计算相对变换，[检查硬件平面](https://github.com/KDE/kwin/blob/v6.8.4/src/backends/drm/drm_egl_layer.cpp#L125-L135)并[提交旋转属性](https://github.com/KDE/kwin/blob/v6.8.4/src/backends/drm/drm_pipeline.cpp#L261-L279)。驱动导入、主平面能力、色彩、裁剪和实际提交都可能阻止直出。它是本次应保留的原版对照。
4. [Sway 1.12](https://github.com/swaywm/sway/blob/1.12/sway/desktop/output.c#L270-L295)使用 wlroots 场景。核对了 [0.20.2 源码](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/types/scene/wlr_scene.c#L2091-2102)，客户端缓冲区变换与输出变换不相等时，在到达 KMS 测试前就排除直出。[默认 atomic 路径](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/backend/drm/atomic.c#L452-476)也没有给这类帧提交旋转属性。普通游戏即使全屏也可能持续合成。预旋转的客户端有机会满足该条件，旧游戏和 Xwayland 仍需另一条路径。
5. 开菜单会改变可见表面数。要测菜单弹出时是否改为合成、菜单收回后多少帧恢复直出。协议支持 layer-shell 只说明能请求覆盖层，不能保证物理叠加平面可用。
6. [Armada 的自动 HDR](https://github.com/armada-os/armada/blob/55f73167ee8a856f6cb5e05561151ee3fb2d82b9/packages/gamescope/patches/0038-drm-add-direct-auto-hdr.patch#L4-L19)另有逆色调映射、3D LUT 与合成回退。[Sway 1.12 的 Vulkan HDR10](https://github.com/swaywm/sway/releases/tag/1.12)和 KWin 的颜色管理均不足以证明原有效果已复现。LSFG、超分、自动 HDR、原生 HDR 和无特效五种情况应分别核对。

## 同机数据

[逐轮摘要和单位](../odin3-compositor-samples.json)记录合成器进程、计时条件、回调、丢弃数和协议标志。测试环境是 ARM64、Armada、内核 7.2.6、Adreno 830、Mesa 26.3.1。仅向子环境提供 renderD128，未开放真实 KMS、输入、用户目录、网络、系统总线或登录数据。当前真实会话始终保留。Sway 由 [Fedora 44 ARM64 构建](https://github.com/54pkp/Aurora-ARM64/actions/runs/49363810458)配合掌机的 wlroots 0.20.2。Fedora 44 [默认 Sway 1.11 依赖 0.19](https://packages.fedoraproject.org/pkgs/sway/sway/fedora-44.html)，没有替换系统库。

### 1920×1080 虚拟输出，60 Hz

每个组合进行三轮，次序为正序、倒序、轮换。每轮在新命名空间独立运行两个任务。第一项运行 [Aurora 3c0a674](https://github.com/54pkp/Aurora-ARM64/actions/runs/49360909026) 简中演示页，检查原生句柄、DMA-BUF 和至少两次全尺寸帧回调。第二项运行[单独的 EGL 测试程序](https://github.com/54pkp/Aurora-ARM64/actions/runs/49365111354)，每轮预热 30 帧后按绝对时间提交 180 帧。所有组合均收到 540/540 次呈现报告，没有丢弃或超时。

| 合成器及渲染器 | 主进程 PSS，MiB | Aurora 两次全尺寸回调，ms | 合成器 CPU，单核 % | 帧间隔 P95，ms | P99，ms | 超过 25 ms 的间隔总数 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| KWin 6.8.4 GLES | 170.4 | 173.1 | 2.23 | 16.667 | 16.667 | 0 |
| Sway 1.12 GLES | 57.6 | 129.8 | 0.56 | 16.703 | 16.734 | 0 |
| Sway 1.12 Vulkan | 43.5 | 128.7 | 0.28 | 16.699 | 16.726 | 0 |
| Cage 0.3.1 GLES | 49.3 | 128.7 | 0.56 | 16.708 | 16.727 | 0 |
| Cage 0.3.1 Vulkan | 35.9 | 126.7 | 低于分辨率 | 16.698 | 16.724 | 0 |
| Weston 15.0.2 GL | 51.2 | 165.8 | 0.56 | 16.667 | 16.667 | 0 |
| Weston 15.0.2 Vulkan | 40.0 | 168.0 | 0.56 | 16.667 | 16.667 | 0 |
| Wayfire 0.10.1 GLES | 54.7 | 167.3 | 0.28 | 16.066 | 32.080 | 21 |

除超限总数外取三轮中位数，分位数先逐轮按最近秩计算。PSS 为看到两次全尺寸回调后再等 650 ms 读取的合成器主进程比例内存，不含 Aurora，不代表整机内存。启动观测含约 20 ms 轮询粒度，未计入合成器自身启动。CPU 为微测试启动至退出的主进程时间差除以墙钟时间，含预热，约 0.28 个百分点的计量粒度，极低值不应细分。

**虚拟时钟不等价。** KWin 和 Weston 的帧间隔会出现整齐的 16.667 ms。Sway 与 Cage 报告的刷新周期为 0，代表未指定。KWin 的虚拟后端即使没有 KMS 也能报告硬件时钟和完成标志。各后端的反馈时机不同，不能横向解释为实屏输入延迟。Wayfire 每轮出现 7 次长间隔，需要单独复查。Sway 的内存优势成立于此次负载，不能据此推算游戏增帧。

### 为什么 Sway 的 P95 和 P99 偏离标称周期

60 Hz 每次刷新约隔 16.667 ms，120 Hz 约隔 8.333 ms。[探针](../../tools/odin3-present.c#L607-L636)用相邻两次已呈现反馈的时间戳相减得到帧间隔。P95 和 P99 取排序后第 95% 和 99% 的位置。刷新周期描述节奏。测量手柄到亮屏的延迟，还需记录实际输入和面板亮起的时刻。

两种虚拟时钟记录的事件有区别。

- [KWin 6.8.4 的虚拟输出](https://github.com/KDE/kwin/blob/v6.8.4/src/backends/virtual/virtual_output.cpp#L157-L160)使用[软件垂直同步时钟](https://github.com/KDE/kwin/blob/v6.8.4/src/utils/vsyncsource.cpp#L27-L51)。它先按刷新周期对齐预计的垂直回扫时刻，定时器触发时回报已算好的时刻。即使回调有少量调度波动，相邻时间戳仍可相差恰好一个周期。[KWin 的呈现协议实现](https://github.com/KDE/kwin/blob/v6.8.4/src/wayland/presentationtime.cpp#L67-L97)在虚拟后端也能附上硬件时钟和完成标记，序号的高低位都填 0。不能单凭这些标记判断实屏直出，也不能用这组序号与 DRM 翻页一一配对。
- [wlroots 0.20.2 的虚拟输出](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/backend/headless/output.c#L69-77)在提交时只填序号和已呈现标记。[事件循环稍后发出反馈](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/types/output/output.c#L864-918)时再读取 `CLOCK_MONOTONIC`。提交、调度与回调处理时机的变化会影响这个间隔。Sway 与 Cage 使用同一类虚拟后端，切换 Vulkan 和 GLES 仍能看到这种现象。
- [60 Hz 三轮存档](../odin3-compositor-samples.json)中，Sway Vulkan 每轮 P95 都是 16.699 ms，P99 依次为 16.723、16.726、16.741 ms。三轮 P99 相差 18 微秒。上表相对 KWin 的差为 32 和 59 微秒。两组均呈现 540/540 帧。另一个更重的 60 Hz 预旋转负载中，开菜单时 P99 增至 19.44 和 19.46 ms，仍须排查。已有汇总无法把这段增量分摊给 GPU 或调度。
- P99 会漏掉很少出现的长间隔。后面的 120 Hz、横屏 8 位菜单对照中，KWin 三段 P99 的轮间中位数均为 8.33 ms，仍有 15 次长间隔和 23 次丢弃。Sway Vulkan 三段为 8.48、8.43、8.52 ms，呈现 1,800/1,800 帧，长间隔为 0。虚拟结果只用于发现待复测的场景。

[实体内屏摘要](../odin3-internal-panel.json)的 Sway Vulkan 横屏全屏稳定段如下。每格仅一轮，约五秒。菜单、切换和恢复另计，最右列统计整轮。120 Hz 硬件旋转两行均在全屏段持续直出，60 Hz 原版一行全程没有零拷贝标记。

| 内屏、路径与格式 | P50（ms） | P95（ms） | P99（ms） | 全屏段直出 | 整轮呈现 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 60 Hz 原版 XR30 | 16.643 | 16.647 | 16.648 | 0/74 | 300/300 |
| 120 Hz 原版 XR30 | 8.322 | 8.325 | 8.326 | 0/148 | 600/600 |
| 120 Hz 硬件旋转 XR30 | 8.322 | 8.326 | 8.327 | 149/149 | 598/600 |
| 120 Hz 硬件旋转 RGBA8888 | 8.321 | 8.325 | 8.326 | 148/148 | 594/600 |

在最后一行，菜单关闭后的稳定段有一次 16.644 ms 间隔，P99 仍只有 8.327 ms。首个零拷贝反馈和持续直出的起点分别在关闭检测后 9.307 和 159.077 ms。三个稳定段分别呈现 148/148、106/106 和 213/214 帧。整轮没有反馈超时，6 次丢弃中 1 次在恢复稳定段，另 5 次在三个稳定窗口之外。恢复段的 212 个间隔按最近秩取第 210 个作为 P99，最大的两次都不会体现在这个数里。缺少当时的逐帧记录，无法确认那次丢弃和 16.644 ms 是否指向同一帧。KWin 实屏采样未完成。后续对照须使用同一内屏模式、缓冲格式、旋转路径和场景，并分别报告丢弃、长间隔和菜单恢复。

### 旋转虚拟输出，120 Hz

[第二版探针](https://github.com/54pkp/Aurora-ARM64/actions/runs/49365658596)在同一绘制通道直接生成两种方向的缓冲区。输出时序 1080×1920，逻辑窗口 1920×1080。Sway 的 [transform 270 按顺时针解析](https://github.com/swaywm/sway/blob/1.12/sway/commands/output/transform.c#L49-L55)，对应 Wayland 的逆时针 90°。Weston 需用 rotate-90 才能统一方向。下表仅列统一后复测的同一轮，每格预热 60 帧，正式 360 帧。

| 合成器 | 横屏缓冲 P99，ms | 预旋转缓冲 P99，ms | 呈现反馈 | 零拷贝标志 |
| --- | ---: | ---: | ---: | ---: |
| Sway GLES | 8.391 | 8.408 | 720/720 | 0 |
| Sway Vulkan | 8.433 | 8.642 | 720/720 | 0 |
| Weston GL | 8.333 | 8.333 | 720/720 | 0 |
| Weston Vulkan | 8.333 | 8.333 | 720/720 | 0 |

八组均无超时、丢弃、跳过提交时隙或超过 12.5 ms 的间隔。预旋转组实际缓冲区为 1080×1920，协议方向值为 1，普通组为 1920×1080、方向值 0。该对照没有改变任何游戏。该轮 KWin 使用默认 60 Hz，未参与 120 Hz 对照。后续采用独立虚拟模式实测了 120 Hz，见[双时钟复测](#双时钟复测)。该轮虚拟屏测试的 ZERO_COPY 计数都是 0，不能据此认定真实屏幕无法直出。

## 功能差异与候选范围

| 候选 | 本次证据 | 仍需解决 |
| --- | --- | --- |
| KWin 6.8.4 | 隔离输出开放 layer-shell、激活、显式同步、颜色管理、FIFO、撕裂控制、分数缩放及文本输入 v3 | 验证旋转直出、菜单和键盘焦点、实际帧时间与功耗 |
| Sway 1.12 | 两条路径均有 layer-shell、激活、显式同步、撕裂控制、分数缩放和文本输入。仅 Vulkan 组公布了颜色管理，wlroots 运行日志将其标为实验性 | 普通横屏直出受限，见下方试验。默认使用原设置，[max_render_time](https://github.com/swaywm/sway/blob/1.12/sway/sway-output.5.scd#L135-L165)过短可能造成迟帧，需要按实际画面验证 |
| Weston 15.0.2 | 两种渲染器均确认 Adreno 830，能模拟旋转和不同刷新率。虚拟 kiosk 模式未发现 layer-shell、激活、文本输入 v3 | [kiosk-shell](https://wayland.pages.freedesktop.org/weston/toc/kiosk-shell.html)窗口策略需要改造。上游 [16.0.2 的平面分配](https://github.com/wayland-mirror/weston/blob/16.0.2/libweston/backend-drm/state-propose.c#L1664-L1719)不作本机实测结果 |
| Cage 0.3.1 | [单应用](https://github.com/cage-kiosk/cage)对照，内存最低。当前测试未发现 layer-shell、激活、颜色管理、文本输入 v3 | 多窗口、快捷菜单和独立键盘缺少相同入口 |
| Wayfire 0.10.1 | 使用发行版配套的独立 wlroots 0.19.3，能以精简插件配置显示全屏窗口，有 layer-shell | 60 Hz 长间隔规律重复，未确认实际屏幕是否重现 |
| Niri 26.04、COSMIC Comp 1.12.0 | 发行版直接启动时均要求获取会话，改用隔离 Weston 作为宿主。两个嵌套窗口均提交全尺寸 DMA-BUF。复测分别取得 45、28 次全尺寸回调，COSMIC 另有 4 条 EGL_BAD_SURFACE | 嵌套数据只作功能记录，不与独立模式排序。[Niri 的正式入口](https://github.com/niri-wm/niri/blob/87b894424e1e190517690de099542679a0eddb97/src/main.rs#L202-L210)及 [COSMIC 后端选择](https://github.com/pop-os/cosmic-comp/blob/e98f65924e5f03aae96977748e83a3fc5834a4e0/src/backend/mod.rs#L25-L45) |
| [Denial 0.7.1](../odin3-denial.zh-CN.md) | 官方 Fedora ARM 包含需要 KMS 的主程序。单独编译的嵌套程序只画显示拓扑，无法接入 Aurora | 当前外壳依赖 Flutter，未实测 |
| [Jay 1.15.0](#jay-的虚拟输出) | [普通横向缓冲的方向限制](https://github.com/mahkoh/jay/blob/26cca1079b73e7a626d2428d83624eef6a00bb6d/src/gfx_api.rs#L1558-L1568)。原版遇到分配器限制，独立 GBM 实验版完成 24 轮，预旋转时验证虚拟零拷贝退出和恢复 | 继续保留为诊断对照，未验证实体显示 |
| [Hyprland](https://github.com/hyprwm/Hyprland/blob/main/src/output/Monitor.cpp#L2002-L2031) | 所查版本对变换不匹配的客户端限制直出。Fedora 44 官方 ARM 源中未找到主包 | [Aquamarine 无头后端](https://github.com/hyprwm/aquamarine/blob/9d7b551719e11646bc3238f33e701c347ff3db6c/src/backend/Headless.cpp#L133-L139)缺少独立 DRM fd。未实测，不能判为性能落后 |
| [gamecomp](https://github.com/Ericky14/gamecomp/blob/8ab9d57477b26b8d7ef9a84a36b52fc84a102fe2/README.md#L62-L80)、[Ferriscope](https://github.com/hgaiser/ferriscope/blob/v0.5.1/README.md#L7-L48)、[Mir](https://github.com/canonical/mir/blob/v2.32.0/src/platforms/atomic-kms/server/kms/display_buffer.cpp#L121-L208) | 上游资料分别涉及专用 DRM 游戏窗口、无头串流及嵌入式合成 | 叠加和触摸、实体输出、硬件旋转各有缺口，尚无同机性能数据 |

协议有无只指本轮后端、配置与版本。没有发现协议时，仍可另行开发进程内界面或专用窗口策略。没有测到的功能不记为通过，也不把缺少测试的项目打零分。

## 实验性硬件旋转

[私有 wlroots 实验补丁](../../packaging/odin3/experiments/wlroots-0.20.2-rotation.patch)和 [ARM64 构建](https://github.com/54pkp/Aurora-ARM64/actions/runs/49366757327)与系统安装分开。该归档来自固定版本 Sway 和 wlroots，二者须配套加载。只在试验进程启用 `WLR_ODIN_SCANOUT_ROTATION=1`。本机默认库保持不变。

- 只尝试单 GPU、atomic、主平面、全屏单层、不透明、无裁剪、无缩放的 90°/270° 变换。保留原有色彩、同步和 DMA-BUF 检查。检查可写的旋转位，包括能复位到 ROTATE_0。多 GPU、libliftoff、旧式提交或不满足条件时回原路径。
- 使用 0.20.2 内部状态的第 29、30 位携带逐帧方向，不改公开结构大小。升级前必须核对位分配，并复查状态复制及回退。普通合成接替时请求清除平面旋转。试提交失败时回合成。试提交通过但正式提交失败时，尝试停用当前主平面的实验并请求下一帧。
- 虚拟输出没有 KMS，开关实验变量只检验非 DRM 路径未被破坏。实体测试还须覆盖主平面方向、四角、撕裂、同步、颜色、菜单恢复、外屏热插拔、休眠恢复和提交失败后的复位。若异常，停用变量并切回原版 Sway 或 KWin。不得覆盖系统 libwlroots。
- 实体直出至少交叉核对实际游戏表面、合成器决定、[wp_presentation](https://wayland.app/protocols/presentation-time) 的 ZERO_COPY 和活动平面、FB、格式、modifier、源目标矩形及旋转值。0x2、0x8、0x1 分别是 DRM 逆时针 90°、270°、0° 的属性掩码。主平面方向本身不证明扫描的是游戏原缓冲区。若证据冲突或缺失，结果保持未确认。
- 关闭屏幕捕获与会强制合成的外部叠层，先测普通横屏缓冲和预旋转对照，再测真实游戏。每种条件至少区分主界面、原生 Wayland、Xwayland、Proton、菜单开合与画质增强开关。锁定显示时序、亮度、功耗档位、电量和热条件。实体测量同时记录 P95/P99、长帧、丢帧、输入至亮屏、焦耳每帧以及恢复用时。端到端延迟需额外物理测量。

### 试验构建回归

掌机在独立命名空间从 302ebe8 的包启动，核对合成器进程加载了专用 libwlroots，未修改 /usr。开关试验变量各运行一轮 GLES 和 Vulkan 的 Aurora 演示界面，共 4 项成功。开关两种状态与两种渲染器、两种缓冲方向组合的 8 组 120 Hz 虚拟测试，各 360 帧全部收到反馈，零超时、零丢弃、零跳过提交时隙、零拷贝标志共 0 次。**这验证了虚拟后端的回退行为，真实 DRM 分支未执行。** 临时目录已清理，原前台进程、焦点和系统库不变。

[只读平面工具](../../tools/odin3-planes.c)面向已启动的 Odin 3 实体显示会话。它只报告活动平面的元数据，不映射或读取像素。打开只读描述符，仅为这个描述符启用 atomic 属性查询。两次读取的帧缓冲或方向有变化时标记 stable=false。没有显式 modifier 时返回 null，不推断为线性。对照 [Linux DRM UAPI](https://docs.kernel.org/gpu/drm-uapi.html) 和 [旋转位定义](https://github.com/torvalds/linux/blob/master/drivers/gpu/drm/drm_blend.c#L264-L285)。不能靠一次采样判断持续直出。

### 实体内屏的只读基线

用[2dd7069 构建](https://github.com/54pkp/Aurora-ARM64/actions/runs/49367679730)的工具在原有 Gamescope 会话、Aurora 前台时取三次快照，间隔约 150 ms。每次读取中，两个活动主平面 68、89 的属性在查询缓冲区前后一致。两者的源区和缓冲区均为 1920×1080，目标为 1080×1920，AR24，modifier 为 0x0500000000000001（高通压缩），旋转掩码为 8。不同快照间允许切换缓冲区。未记录实际像素、账户数据或绝对时间。

这说明本机驱动及当前显示链路能够处理这种压缩格式和硬件旋转，尚不清楚缓冲区来自游戏还是合成器。不能把此次观察记作 Sway 或 KWin 的直出结果。原会话使用的 DRM 270° 与 Sway 配置字符串中的数值没有直接对应关系。首次独立实屏应先用不对称的四角图案、触摸坐标和属性快照确认方向，再比较常规合成和旋转直出。

[8c9d810 工具](https://github.com/54pkp/Aurora-ARM64/actions/runs/49400056202)进一步核实 DSI-1 当前连接控制器为 257，两张主平面都属于该控制器。原会话 24 组属性读取均稳定。68 在三个缓冲编号之间切换，89 只见一个。独立属性检查两者 zpos 都是 0，alpha 均为 65535，像素混合模式均为 0。不能仅按层级、更新次数或全局透明度认定像素归属。因此同一控制器出现多个活动主平面时，结果保留“主平面不确定”，不把其中之一自动算成游戏。此处数字只描述本次开机，测试脚本每次重新解析路由。

## 三阶段直出核验

[私有打包工具](../../tools/odin3-bundle.py)对每份输入核对 SHA-256。取新客户端、标准 Sway、可选实验 Sway 和旧整包中的 WebKit 子树，略过 RPM 调试索引。保留许可证且不覆盖已有文件。整包解包目录为 Aurora。软件包只供本地试验。

[三阶段测试](../../tools/odin3-scanout-test.py)用全屏测试窗口和实际的 Aurora 演示菜单。以同源单调时间分开统计主窗口独占、菜单稳定呈现、菜单销毁后三段。剔除动画过渡区，独立计数丢弃帧。首个零拷贝恢复时间只计入销毁后新提交的帧。按 [Wayland 协议](https://wayland.app/protocols/presentation-time)的 zero_copy 标志判断单次更新有无复制。硬件叠加层也能给出这个标志，必须同时对比平面角色、尺寸、旋转和合成器决策。单凭虚拟屏、帧率、硬件时钟或全屏标志均无法证明物理直出。

`deb59c1` 整包在掌机虚拟显示器完成 11 组演练，含 KWin 60 Hz、Sway 两个渲染器的 60 / 120 Hz、预旋转、实验补丁开与关。5700 次提交有 5694 次呈现、6 次丢弃、0 次超时，虚拟零拷贝为 0。额外以两个独立沙箱演练 KWin 和 Sway 各一次，仅向演示客户端挂载本次合成器的显示套接字。两个测试均正常退出。实体屏启用前必须从独立登录取得空闲席位。测试工具不会停止现有会话。

```sh
python3 tools/test_odin3_scanout.py
python3 tools/odin3-scanout-test.py "$testdir" --rehearse sway --hz 120
python3 tools/odin3-scanout-test.py "$testdir" --rehearse sway-vk --hz 120 --pre-rotate
python3 tools/odin3-scanout-test.py "$testdir" --rehearse kwin --hz 60
```

第二轮使用 98645af 的客户端及 8c9d810 的采集工具。五种虚拟模式合计提交 2700 帧，呈现 2692 帧，丢弃 8 帧，无超时。包括 KWin 60 Hz、Sway GLES 与 Vulkan 各自的 120 Hz 旋转试验和预旋转输入。全部按虚拟屏处理，未推断硬件直出。掌机 Linux 跑过全部 12 项模拟计时、路由、启动保护和打包测试。

### 内屏识别与恢复判据

测试只读 [DRM 当前连接器](https://docs.kernel.org/gpu/drm-kms.html)，以 DSI-1 的 CRTC_ID 选择内屏，不从编号或分辨率推断。每个阶段计划采样四次，取样时刻避开双缓冲和三缓冲的固定周期。每份样本校验连接器路由和缓冲属性是否稳定，并与该阶段实际呈现的单调时钟窗口比对。采样期间控制器改变、读不到格式或内屏关联不明确时保留未知。仅观察元数据，不读取像素。

- `first_zero_after_close_ms` 记录菜单销毁后新提交的第一帧零拷贝。`sustained_zero_after_close_ms` 记录首次连续约四分之一秒的零拷贝序列起点。60 Hz 需要连续 15 次提交，120 Hz 需要 30 次。时间戳相同不重复累计，丢弃和超时打断序列。卡顿、长帧与此分开统计。
- `primary-consistent` 需要整个阶段已呈现帧均有零拷贝、硬件时钟和硬件完成标记，满足连续帧数、无超时，且至少三组样本由同一内屏主平面覆盖全部输出，观察到至少两个不同的缓冲编号，方向、源区、目标区和格式匹配。其他叠加平面、对应日志明确关停直出或实验旋转失败时不能作此判断。硬件光标单独处理。
- wlroots 的[场景日志](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/types/scene/wlr_scene.c#L2441-2470)仅在决策切换时打印。未收到日志保留未知。方向分为横向客户端缓冲交给 KMS 旋转、客户端已预旋转两类。记录结果代表各项信号吻合，无法仅从内核帧缓冲编号反推出所属进程，仍需检查四角方向、HDR 和触摸对应关系。独立物理测试前不选定最终合成器。虚拟输出统一记录为 `physical: null`。

### 用翻页完成事件核对每帧

只对独立实验包的实体测试额外传入 `--flips`。工具在专用 Sway 进程内设置 `WLR_ODIN_TRACE_FLIPS=1`。虚拟会话、KWin、系统 Sway 和没有指定实验库的测试不能打开这个选项。正常使用不记录每帧。实验库单个主平面至多记录 4096 条，临时日志在测试结束后关闭，只输出统计结果。带逐帧日志的结果用于验证链路，性能对照需要关掉逐帧日志另测。

1. wlroots 0.20.2 在 [DRM 翻页回调](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/backend/drm/drm.c#L2009-2082)中将排队的缓冲设为当前帧，准备呈现序号和时间戳。[Wayland 呈现反馈](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/types/wlr_presentation_time.c#L244-303)沿用这些值，并在合成路径清除零拷贝位。记录已完成翻页的控制器、主平面、缓冲编号、请求的旋转、序号和纳秒时间。提交意图或单独的 TEST_ONLY 不算完成。
2. 按内屏控制器、序号和单调时间戳精确配对。拒绝缺项、序号为零、重复的序号或时间、试验期间更换控制器或主平面。要求同阶段至少两个缓冲编号。DRM 属性查询可能提前看到已排队的下一个缓冲，因此只读快照与相邻的上一次或下一次反馈对照，限制在 1.5 个刷新周期以内，并逐一核对编号和旋转。这个容差不用于反馈和完成事件之间的配对。
3. `flip_trace.state=aligned` 仅说明两种记录与只读快照一致。多主平面、叠加平面、无零拷贝位、合成器报告矛盾等仍按原条件判定。当显式要求对齐时，缺少证据会使结论从 `primary-consistent` 降为无法确认。没有匹配时不据此断言必然发生拷贝。Windows 合成数据只验证判断逻辑，尚未采集候选会话的实体翻页。

[c0f77e9 实验库](https://github.com/54pkp/Aurora-ARM64/actions/runs/49408600209) 和 [同版 Aurora](https://github.com/54pkp/Aurora-ARM64/actions/runs/49408600273) 完成 16 组虚拟输出回归，覆盖 GLES 和 Vulkan、60 和 120 Hz、开关试验旋转和两种输入方向。60 Hz 提交 2400 帧，全部呈现。120 Hz 提交 4800 帧，呈现 4793 帧，丢弃 7 帧。均未超时、漏掉提交时隙或报告硬件完成。60 Hz 组在菜单稳定显示时各出现一次约 32 毫秒间隔，120 Hz 合计 7 次超过 1.5 帧周期。全屏与关闭后这两段均无此类长间隔。此处没有真实的 KMS 回调或逐帧日志，无法从虚拟反馈推断实际面板。

## 复测入口

[隔离脚本](../../tools/odin3-wayland-matrix.py)使用[共用的 Bubblewrap 隔离检查](../../tools/odin3-wayland-probe.py)。工作目录仅放已校验的测试文件。将 Aurora-Linux-aarch64、Sway-Odin3-aarch64、可选 Odin3-Sway-Rotation-Lab 按归档目录解开，将 [odin3-present](../../tools/odin3-present.c) 可执行文件放在同一级。可选的 Fedora 44 已验签 RPM 解至 fedora/usr。客户端只使用演示数据。每行是单独一次测试。

```sh
python3 tools/odin3-wayland-matrix.py "$testdir" kwin ui
python3 tools/odin3-wayland-matrix.py "$testdir" sway present
python3 tools/odin3-wayland-matrix.py "$testdir" sway-vk present --rotate --hz 120 --pre-rotate
python3 tools/odin3-wayland-matrix.py "$testdir" weston present --rotate --hz 120
python3 tools/odin3-wayland-matrix.py "$testdir" niri nested
python3 tools/odin3-wayland-matrix.py "$testdir" sway present --rotate --hz 120 --lab disabled
python3 tools/odin3-wayland-matrix.py "$testdir" sway present --rotate --hz 120 --lab enabled
```

## 内屏色彩能力与原生直出

在同一台 Odin 3 上验证了 [Armada 设备配置](https://github.com/armada-os/armada/blob/55f73167ee8a856f6cb5e05561151ee3fb2d82b9/system_files/usr/lib/armada/devices/ayn-odin-3.conf)和 [ICNA3520 内屏描述](https://github.com/armada-os/armada/blob/55f73167ee8a856f6cb5e05561151ee3fb2d82b9/system_files/usr/share/gamescope/scripts/10-armada/ayn.icna3520.oled.lua)所需的 DRM 能力。设备配置与屏幕描述是上游参考值。P3 原色、D65 白点、Gamma 2.2 和 650 尼特来自配置文件，不能当作亮度或色准实测结果。

| 层次 | 只读结果 | 边界 |
| --- | --- | --- |
| 内屏连接器 | DSI-1，连接器 36，CRTC 257，没有标准 HDR_OUTPUT_METADATA 属性 | 暂不能由标准连接器属性确定原生 HDR |
| CRTC | DEGAMMA_LUT_SIZE 为 256，同时提供 CTM 和 DPU_3D_LUT | 对整个输出的调色会影响菜单 |
| 主平面 | 47、68、89 均报告 AR24、XR24、AR30、XR30 和 270° 旋转 | 需要用实际缓冲区和 modifier 一起做原子测试 |
| 逐平面能力 | 3 个主平面、5 个叠加平面、2 个光标平面均有 257 点线性一维表和边长 17 的四面体插值三维表 | 光标不计入菜单和游戏候选。多个平面可能共享硬件资源，未验证能同时工作 |

2026-12-15 使用 7.2.6 内核与 libdrm 2.4.134 三次读取元数据，三个结果的 SHA-256 均为 `6134b06eb6e6e7947e99d1111202ed1ed2f89f98256e619812fea000ca4b4acd`。工具只在新建的只读文件描述符上协商原子与[平面色彩接口](https://docs.kernel.org/gpu/drm-kms.html#plane-color-pipeline)。它遍历管线枚举和不可变 NEXT 链，限制节点数并检测环路。不会读取像素、查找表内容或设置当前管线。默认快照仍独立，测试后复核 68 和 89 均保持 AR24、270°。

在专用会话里打开快捷菜单 → 性能 → 检测内屏硬件，只有按下按钮才执行。也可使用包内 `libexec/odin3-planes --color-caps`，把输出送入 `aurora --odin-color-check` 离线解析。解析失败、缺少管线或驱动不支持时不声称可用。虚拟演示只从临时只读样本回放。关闭面板可停止尚在进行的查询，无需恢复显示设置。

[Armada 的逐平面实现](https://github.com/armada-os/armada/blob/55f73167ee8a856f6cb5e05561151ee3fb2d82b9/packages/gamescope/patches/0021-drm-per-plane-color-management-through-msm-plane-color-pipelines.patch)使用一维表再接三维表。wlroots 0.20.2 的 [原子输出实现](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/backend/drm/atomic.c)没有这套绑定。仍需核实游戏单独调色、菜单不受影响、原生 HDR 不重复转换、外屏和预旋转、无法分配硬件资源时的合成以及退出后释放。此处保持现有自动 HDR 和整机设置不变。

5dc91b0 的 ARM64 包内工具与独立工作流的 SHA-256 一致。第四次在掌机读取的元数据与前述三次相同。离线解析返回主平面 3、叠加平面 5、AR24 与 XR24 可旋转主平面均为 3。禁止接口和反转两个色彩操作的顺序均得到零个匹配。缺少完整性标记或超过 256 KiB 时拒绝报告。5 组虚拟菜单回放完成，另一次检查图片发现结果展开后按钮会移出视区，后续跟踪手柄焦点时保留用户主动滚动的位置。

### 自动 HDR 离线模型

[独立 Rust 实现](../../apps/desktop/src/odin_sway/color/lut.rs)按 [BT.2446-1 方法 A](https://www.itu.int/dms_pub/itu-r/opb/rep/R-REP-BT.2446-1-2021-PDF-E.pdf)的中性曲线做逆变换，参照 [Armada 变换位置和精度假设](https://github.com/armada-os/armada/blob/55f73167ee8a856f6cb5e05561151ee3fb2d82b9/packages/gamescope/patches/0037-color-add-auto-hdr-inverse-tone-mapping.patch)、[P3 判断](https://github.com/armada-os/armada/blob/55f73167ee8a856f6cb5e05561151ee3fb2d82b9/packages/gamescope/patches/0019-color-p3-red-is-wide-gamut.patch)和 [SDR 色域选择](https://github.com/OpenGamingCollective/gamescope/blob/3.17.0-ogc1/src/color_helpers.cpp#L846-L866)。本轮只覆盖已按面板原生色域解释的 Gamma 2.2 画面，SDR 参考白 100 尼特，目标峰值 650 尼特，增益 1。两端使用相同的色域和白点。对线性 RGB 最大分量计算增益，三个通道共用。原生 HDR、外接屏、改变色域、白平衡、增益和混合编码另测。

`aurora --odin-color-model` 离线运行 4097 阶灰轴和 34³ 彩色网格。采用 257 点一维线性插值，随后 17³ 四面体插值。模拟量化分别为 12 和 10 位，不能推断屏幕的真实位深。Release 测试另外穷举全部 16,777,216 个 RGB8 输入。下表误差是输出编码值相对浮点计算的最大绝对偏差，按满量程百分比表示，不是人眼色差或亮度误差。

| 采样方式 | 灰轴最大误差 | 34³ 网格 P99 | RGB8 穷举最大误差 | RGB8 至少偏差 2 个 10 位码值的输入数 |
| --- | ---: | ---: | ---: | ---: |
| 均匀 | 0.499% | 0.499% | 0.498% | 3,663,165 |
| 一维表匹配中性曲线 | 0.104% | 0.150% | 0.169% | 0 |

两种方式灰阶均无反向或偏色。第二种将逆变换放进一维表，在三维表构造时反推每个采样点的输入，恢复通道比例。二者均生成 82,720 字节的小端 Linux drm_color_lut32 数据，先一维表，随后红色变化最快的三维表。可用 `--odin-color-tables uniform` 或 `--odin-color-tables neutral` 向管道输出。[独立验证脚本](../../tools/odin3-color-test.py)核对输入边界、字节数、顺序、保留字、单色轴和中性节点。以上命令均不连接显示服务器或创建显示配置。实际色彩、是否保持直出与菜单分层必须另有证据。

[dd1af74](https://github.com/54pkp/Aurora-ARM64/actions/runs/49417063763) 的掌机隔离验证重复了 39,304 个网格点和 4,097 阶灰轴，数据与 Windows 一致。两份二进制表的 SHA-256 分别为 `43cbac736fbf0758ce8a1c9692dc3ea9db4b7369e789ef2304ba728dd5981db1` 和 `165de87e0bfe806cd2ce57fd385245a9ac03c3f6bae380f0400d8fc8d3721b97`。从标准输入回放只读平面记录，诊断界面列出 3 个主平面和 5 个叠加平面。无可用管线或次序错误时计为零，不完整及超限输入明确报错。菜单展开时会跟随当前焦点，底部按钮在 1080p 下完整显示。

KWin 6.8.4 的 [DRM 初始化](https://github.com/KDE/kwin/blob/0fc378024a1bc85c6105a347cba626e2e9051bb6/src/backends/drm/drm_gpu.cpp#L203-L207)默认关闭平面色彩管线，显式开关为 `KWIN_DRM_USE_COLOR_PIPELINE=1`。[平面枚举](https://github.com/KDE/kwin/blob/0fc378024a1bc85c6105a347cba626e2e9051bb6/src/backends/drm/drm_plane.cpp#L181-L201)和[四面体插值](https://github.com/KDE/kwin/blob/0fc378024a1bc85c6105a347cba626e2e9051bb6/src/backends/drm/drm_colorop.cpp#L725-L785)提供实现依据。后续仅在独立实体测试中比较默认和启用两组，须核对色彩操作实际绑定的平面。没有修改桌面会话。

## 双时钟复测

KWin 6.8.4 的[虚拟输出](https://github.com/KDE/kwin/blob/0fc378024a1bc85c6105a347cba626e2e9051bb6/src/backends/virtual/virtual_output.cpp#L60-L138)默认运行在 60 Hz，应用自定义模式时会同时更新渲染循环和虚拟垂直同步时钟。根据[输出配置存储](https://github.com/KDE/kwin/blob/0fc378024a1bc85c6105a347cba626e2e9051bb6/src/outputconfigurationstore.cpp#L1099-L1119)，在一次性主目录为 Virtual-0 生成 1080×1920、270°、1 倍缩放的独立配置。120 Hz 用自定义模式，60 Hz 用原模式。每轮都从 `wayland-info` 检查当前模式和横向逻辑尺寸，再逐段核对 `wp_presentation` 周期为 8,333,333 或 16,666,666 ns。19 项掌机测试包括拒绝未选中的 120 Hz、错误方向和混入其他周期。

同一台 Odin 3，Aurora dd1af74。先用 [5dc91b0 的呈现工具](../../tools/odin3-present.c)默认 EGL 配置实测 RGB 10/10/10，再用 [65f386d 构建](https://github.com/54pkp/Aurora-ARM64/actions/runs/49419334281)的 `--rgba8` 精确选择 8/8/8/8。驱动报告的 EGL visual 为 AR24，尚未核验物理平面像素格式。调用 `odin3-scanout-test.py <测试目录> <kwin|sway|sway-vk> --rehearse --instant --hz <60|120>`。预旋转加 `--pre-rotate`，分组交错，每格三轮，每轮 5 秒，不含预热。横向缓冲区 1920×1080、协议方向 0，预旋转缓冲区 1080×1920、协议方向 3。Sway 的配置方向为 90°，对应代号 3。旧版矩阵中的反向测试仍保留在历史记录。

以下各项 P99 为全屏、菜单稳定、关闭恢复三个区间各自 P99 的三轮中位数。长帧为这三个区间里超过 1.5 个刷新周期的间隔总数，呈现数包含开关过渡期。打开菜单计时从发送虚拟 Guide 到收到菜单首次呈现时间戳。CPU 为全屏到恢复两次采样间的合成器进程占单核百分比，PSS 是菜单期合成器按比例分摊后的驻留内存。二者和开菜单时间均取三轮中位数。短窗口的 CPU 采样粒度有限，未测功耗。

| Hz | 合成器 | 缓冲 | 位数 | 呈现/提交 | 跳过时隙 | 三段 P99（ms） | 长帧 | 打开（ms） | CPU（%） | PSS（MiB） |
| ---: | --- | --- | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| 60 | KWin | 横屏 | 8 | 899/900 | 0 | 16.67 / 16.67 / 16.67 | 1 | 47.0 | 1.94 | 164.9 |
| 60 | KWin | 横屏 | 10 | 897/900 | 0 | 16.67 / 16.67 / 16.67 | 1 | 44.1 | 1.95 | 170.4 |
| 60 | KWin | 预旋转 | 8 | 890/900 | 0 | 16.67 / 16.67 / 16.67 | 3 | 47.5 | 2.33 | 171.0 |
| 60 | KWin | 预旋转 | 10 | 899/900 | 0 | 16.67 / 16.67 / 16.67 | 0 | 50.9 | 1.94 | 170.7 |
| 60 | Sway GLES | 横屏 | 8 | 897/900 | 0 | 16.75 / 16.78 / 16.75 | 0 | 28.7 | 1.18 | 52.5 |
| 60 | Sway GLES | 横屏 | 10 | 897/900 | 0 | 16.97 / 16.72 / 16.75 | 0 | 26.4 | 1.18 | 54.6 |
| 60 | Sway GLES | 预旋转 | 8 | 900/900 | 0 | 16.75 / 22.38 / 16.73 | 0 | 28.4 | 0.78 | 54.8 |
| 60 | Sway GLES | 预旋转 | 10 | 900/900 | 0 | 16.82 / 20.52 / 16.76 | 0 | 30.3 | 1.18 | 54.1 |
| 60 | Sway Vulkan | 横屏 | 8 | 900/900 | 0 | 16.91 / 16.73 / 16.71 | 0 | 29.3 | 0.78 | 44.8 |
| 60 | Sway Vulkan | 横屏 | 10 | 900/900 | 0 | 16.77 / 16.74 / 16.77 | 0 | 27.2 | 0.78 | 43.1 |
| 60 | Sway Vulkan | 预旋转 | 8 | 900/900 | 0 | 16.75 / 19.44 / 16.72 | 0 | 29.2 | 0.39 | 43.3 |
| 60 | Sway Vulkan | 预旋转 | 10 | 900/900 | 0 | 18.62 / 19.46 / 16.73 | 0 | 27.0 | 0.39 | 43.2 |
| 120 | KWin | 横屏 | 8 | 1777/1800 | 0 | 8.33 / 8.33 / 8.33 | 15 | 32.2 | 3.92 | 170.3 |
| 120 | KWin | 横屏 | 10 | 1775/1800 | 0 | 16.67 / 8.33 / 16.67 | 14 | 41.9 | 3.90 | 170.2 |
| 120 | KWin | 预旋转 | 8 | 1771/1800 | 0 | 8.33 / 8.33 / 8.33 | 17 | 36.7 | 3.51 | 168.6 |
| 120 | KWin | 预旋转 | 10 | 1781/1800 | 0 | 8.33 / 8.33 / 8.33 | 13 | 41.4 | 3.90 | 168.3 |
| 120 | Sway GLES | 横屏 | 8 | 1797/1800 | 0 | 8.60 / 8.40 / 8.41 | 0 | 28.7 | 1.57 | 54.6 |
| 120 | Sway GLES | 横屏 | 10 | 1796/1800 | 0 | 8.44 / 8.40 / 8.49 | 0 | 26.6 | 1.96 | 56.4 |
| 120 | Sway GLES | 预旋转 | 8 | 1798/1800 | 0 | 8.46 / 8.40 / 8.39 | 1 | 27.9 | 1.57 | 56.2 |
| 120 | Sway GLES | 预旋转 | 10 | 1798/1800 | 0 | 8.41 / 8.41 / 8.52 | 0 | 25.6 | 1.57 | 56.3 |
| 120 | Sway Vulkan | 横屏 | 8 | 1800/1800 | 0 | 8.48 / 8.43 / 8.52 | 0 | 26.6 | 1.18 | 43.4 |
| 120 | Sway Vulkan | 横屏 | 10 | 1800/1800 | 0 | 8.50 / 8.39 / 8.59 | 0 | 24.0 | 1.18 | 43.3 |
| 120 | Sway Vulkan | 预旋转 | 8 | 1800/1800 | 0 | 8.39 / 8.41 / 8.40 | 0 | 24.2 | 0.79 | 43.3 |
| 120 | Sway Vulkan | 预旋转 | 10 | 1800/1800 | 0 | 8.40 / 8.46 / 8.41 | 0 | 23.0 | 0.79 | 43.3 |

72 轮没有超时或跳过时隙。Sway Vulkan 合计 10,800/10,800，Sway GLES 10,783/10,800，KWin 10,689/10,800。Sway Vulkan 在此组丢弃率、长帧和内存上占优。60 Hz 预旋转时 Sway 两条路径在菜单阶段 P99 都高于横屏，需要保留这项回归。KWin 虚拟同步时钟按整周期推进，少数丢帧不一定反映在 P99。wlroots 无头模式在提交后安排呈现回调，不能由它的回调时差推断实体按键延迟，所有测试的物理直出字段都为空。

KWin 虚拟全屏另用 420 帧的 vkcube 运行掌机 LSFG 与 SGSR 图层，缩放宽度 1280 → 1920。图层状态在 120 Hz 时为 59.76 → 119.52 帧，在 60 Hz 时为 30.00 → 60.00 帧。打开插件菜单前和关闭后，KWin 都确认测试窗口全屏且持有焦点。隔离图层关闭后又记录到 502 和 657 次缓冲挂接。状态来自图层，不能推算实际游戏帧率。

### 动画和独立会话复核

[65f386d](https://github.com/54pkp/Aurora-ARM64/actions/runs/49419334395) 的启动器在 KWin 60/120 Hz 下各测横向和旋转虚拟屏，四次退出均已清理。带菜单的 60 Hz 横向和 120 Hz 旋转组分别呈现 420/420 和 840/840 帧，单独游戏窗口的另外两组为 119/120、240/240。预旋转测试客户端在 KWin 和 Sway 的旋转输出上均报告方向 3。

另做 24 组 RGBA8888 动画对照，横屏和预旋转、60 和 120 Hz，每格一轮，分别开关菜单和不发菜单键。Sway Vulkan 开动画 1,799/1,800 帧，无菜单 1,800/1,800，GLES 为 1,797 和 1,800，KWin 为 1,790 和 1,793。KWin 两组各有 6 个长间隔，不能全部归因于菜单。各组没有超时或跳过提交时隙。旧版从发送返回到确认主菜单绘制线程消失为 290.8～304.3 ms，其中包含 280 ms 滑动和检测间隔。

### Jay 的虚拟输出

[Jay 1.15.0 原版](https://github.com/54pkp/Aurora-ARM64/actions/runs/49419334071) 在 [headless 后端](https://github.com/mahkoh/jay/blob/26cca1079b73e7a626d2428d83624eef6a00bb6d/src/backends/headless.rs#L161-L182)能用只读 sysfs 元数据找到 GPU，只打开 renderD128。虚拟屏和嵌套在 Sway 中的 Wayland 后端均在同一处失败。[锁定的分配器](https://docs.rs/crate/dmabuf-allocator-impl/1.0.0/source/src/allocator.rs#263-264)遇到 msm 选择 dumb buffer。渲染节点拒绝 DRM_IOCTL_MODE_CREATE_DUMB。没有授予主节点权限。仅在私有沙箱实测 Mesa GBM，6 种像素格式 × 3 种尺寸都能创建、导出单平面线性缓冲。

[976a556 实验构建](https://github.com/54pkp/Aurora-ARM64/actions/runs/49421455866)保留原二进制和独立的 `jay-virtual`。后者只在测试标记、渲染节点身份及设备隔离条件同时成立时走 [GBM 适配](../../packaging/odin3/experiments/jay/odin3_gbm.rs)。禁止分配扫描输出用途、跨设备共享、非线性和多平面缓冲，不改 Jay 的直出判断。运行 `odin3-scanout-test.py <测试目录> jay-virtual --rehearse --jay-sha256 <已核对的 SHA-256> --hz 120 --instant --pre-rotate --rgba8`。实测二进制摘要 `620a1e79fe23d02b469456937810433cfb4eef0210c5b7d82e71e727f7479dfa`，Aurora 为 65f386d，脚本来自 [979a7f9](https://github.com/54pkp/Aurora-ARM64/tree/979a7f9/tools)。校验 Wayland 套接字的 UID、直接父子进程、二进制和参数。将启动器匹配到单独的 home 工作区，防止与测试游戏争夺全屏。正式会话的焦点返回尚未验证。

Jay 的[虚拟呈现流程](https://github.com/mahkoh/jay/blob/26cca1079b73e7a626d2428d83624eef6a00bb6d/src/virtual_output.rs#L521-L552)可以保留客户端缓冲或执行渲染。[反馈标记](https://github.com/mahkoh/jay/blob/26cca1079b73e7a626d2428d83624eef6a00bb6d/src/virtual_output.rs#L758-L776)能在无 KMS 的情况下报告零拷贝、硬件时钟和硬件完成。工具始终输出 `physical: null`。下面按上述两种颜色格式、两种方向、两个刷新率各三轮合计。零拷贝列只统计稳定窗口中已呈现的帧，恢复时间从检测到绘制线程退出算起，要求连续约四分之一秒的零拷贝序列。

| Hz | 缓冲 | 呈现/提交 | 错过提交时隙 | 全屏、菜单、恢复的零拷贝帧 | 持续恢复起点（ms） |
| ---: | --- | ---: | ---: | --- | --- |
| 60 | 横屏 | 1692/1800 | 0 | 0 / 0 / 0 | 无 |
| 60 | 预旋转 | 1643/1800 | 0 | 410/410、0/240、730/730 | 18.6～39.5 |
| 120 | 横屏 | 3440/3600 | 39 | 0 / 0 / 0 | 无 |
| 120 | 预旋转 | 3200/3600 | 36 | 683/683、0/535、1468/1468 | 18.5～29.5 |

合计 9,975/10,800 帧，丢弃 825，另错过 75 个提交时隙，无反馈超时。四组不显示菜单的 RGBA8888 对照为 1,712/1,800。预旋转的两个无菜单对照里，模拟菜单期的 98 和 53 帧仍全部标记为零拷贝。导航另测 12 个步骤，经过首页、库、系统、性能、逐层返回和关闭，两轮结束均为 34 个文件描述符。Jay 作为判断直出前提和菜单回退的补充对照，实验版的虚拟屏丢帧不能作为官方版本的真实面板成绩。

## Odin 3 首轮内屏实测

2026-12-15，获得一次实体会话许可后短暂退出原 Aurora。在新的本机登录中先测 DSI-1，期间没有运行 Gamescope 或官方 Steam。每个候选使用临时主目录和独立总线，全屏客户端是[原生 EGL 固定负载](../../tools/odin3-present.c)，菜单由 [e1be3b5 的 Aurora](https://github.com/54pkp/Aurora-ARM64/actions/runs/49428418709) 实际绘制，应用未登录。Sway 1.12，系统 wlroots 或 [c0f77e9 的私有构建](https://github.com/54pkp/Aurora-ARM64/tree/c0f77e9/packaging/odin3/experiments)。每项只跑一轮。权衡以功能、帧时间和延迟、能耗为序。现阶段 Sway Vulkan 为首选，KWin 保留对照。

[匿名数据](../odin3-internal-panel.json)与[生成工具](../../tools/odin3-panel-report.py)保留了实际丢弃、连续直出、DRM 匹配数、帧时间以及未完成的测试。每组 5 秒，提交 300 或 600 帧。下表全屏、菜单、恢复三列只统计避开切换边界后的稳定区间，分子为零拷贝标记数，分母为实际呈现数。最后一列从菜单关闭检测点开始计时，分别列出下一张直出画面与第一个持续至少 30 帧的直出序列起点，单位为毫秒。关闭检测点晚于菜单退出动画及释放，按键到亮屏延迟需要另测。

| Sway 渲染器 | 输入与变换 | 呈现 / 提交 | 全屏 | 菜单 | 恢复 | 首帧 / 连续 |
| --- | --- | --- | --- | --- | --- | --- |
| Vulkan | 原版，横屏 | 600/600 | 0/148 | 0/106 | 0/215 | 无 |
| GLES2 | 原版，横屏 | 599/600 | 0/148 | 0/107 | 0/213 | 无 |
| Vulkan | 私有，硬件旋转 | 598/600 | 149/149 | 0/105 | 213/213 | 7.645 / 7.645 |
| Vulkan | 私有，硬件旋转关闭 | 600/600 | 0/148 | 0/106 | 0/215 | 无 |
| Vulkan | 私有，硬件旋转关闭，预旋转 | 599/600 | 148/148 | 0/106 | 215/215 | 5.118 / 5.118 |
| GLES2 | 私有，硬件旋转 | 599/600 | 148/148 | 0/106 | 214/214 | 5.334 / 5.334 |
| GLES2 | 原版，预旋转 | 599/600 | 148/148 | 0/106 | 214/214 | 4.742 / 4.742 |
| Vulkan | 原版，预旋转 | 599/600 | 148/148 | 0/106 | 215/215 | 13.200 / 13.200 |
| Vulkan | 原版，横屏，60 Hz | 300/300 | 0/74 | 0/53 | 0/107 | 无 |
| GLES2 | 原版，横屏，60 Hz | 300/300 | 0/74 | 0/54 | 0/106 | 无 |
| Vulkan | 私有，硬件旋转，RGBA8888 | 594/600 | 148/148 | 0/106 | 213/213 | 9.307 / 159.077 |

- 无标注时为 120 Hz，XR30 测试缓冲。Sway 输出方向 90°，比例 1。1920×1080 横屏在硬件旋转时用 DRM 主平面 47、旋转位掩码 8、目标 1080×1920。预旋转缓冲本身为 1080×1920，Wayland transform 3，位掩码 1。主平面在全屏和恢复时的缓冲区、压缩格式和呈现标记一致。菜单覆盖时合成，旋转标记复位。各组均无 atomic commit 失败或超时。
- 私有构建 5 轮共 2,340 次稳定区间硬件翻页与呈现反馈按序号及时间戳逐次对齐，含无直出的对照。6 轮出现直出的实验中，三段合计 889/889、0/635、1284/1284。6,000 次总提交里丢弃 13 次，其中 6 次来自 RGBA8888 组。该组恢复期另有一次 16.644 ms 间隔。30 帧连续条件会被丢弃或断档打断，首帧直出不保证之后立刻稳定。
- 硬件旋转 XR30 组全屏 P99 为 Vulkan 8.327 ms、GLES2 8.328 ms。菜单首次呈现各为 28.453 和 34.155 ms。三个进程采样点的 Sway 最大 PSS 各为 53.7 和 63.2 MiB。整机功耗、触摸方向、输入至亮屏、视觉色准和游戏帧率没有据此下结论。XR30 格式本身不能证明 HDR 工作。
- KWin 在打开实体输出后，采集器读取受限的 `smaps_rollup` 被拒绝。该轮不参与评分，后续 KWin 条件未启动。已将 PSS 改为可缺失字段，继续保留实际反馈和 KMS 验证。未提高权限。其他候选仍以各自隔离数据为限。
- 一次性试验共 91.7 秒。结束后恢复原 Aurora 及启动参数。确认游戏模式窗口重新取得焦点、手柄目标恢复、内屏亮度与原值一致、刷新率回到 120 Hz。清除本次临时入口、测试客户端与合成器目录。系统默认会话未变更。
