# Clarion 在 Aurora ARM64 上的验证

2026-12-15。**已能在 Fedora 44 ARM64 容器内使用软件 Vulkan 显示 Aurora 演示窗口和菜单。内屏直出、掌机 GPU 和整机功耗仍待验证。**

本次固定 [123llyrr/clarion 的 a758930](https://github.com/123llyrr/clarion/tree/a75893039c983f555b82240ce90ca14abe3e606f)。[测试工作流](../.github/workflows/odin3-clarion.yml)核对源码归档摘要，按上游锁文件下载依赖。编译、单测和运行使用断网环境及独立用户，未提供真实显卡、输入设备、登录数据或游戏。外层是 Sway 的无头 Pixman 显示，内层使用 Clarion 的 winit 后端。测试只检查软件组合和消息往返。

## 可复现的结果

| 运行 | 条件 | 观察 |
|---|---|---|
| [首次编译](https://github.com/54pkp/Aurora-ARM64/actions/runs/49482066616)与[第一次修订](https://github.com/54pkp/Aurora-ARM64/actions/runs/49482863397) | ARM64、上游锁定的 winit 0.31.0-beta.3 | 随附的 Smithay 与事件 API 不一致。先遇到拖放和滚轮枚举，接着是按钮和指针来源 |
| [兼容版首编成功](https://github.com/54pkp/Aurora-ARM64/actions/runs/49484247273) | 加入 [C 字符类型适配](../tools/odin3-clarion/abi.patch)和 [winit 适配](../tools/odin3-clarion/winit-beta3.patch) | 编译得到 AArch64 ELF，核心 191 项及时序 44 项通过。外层显示启动时权限失败，尚未到 Clarion |
| [兼容版界面](https://github.com/54pkp/Aurora-ARM64/actions/runs/49485092344) | 外层使用字节一致、去除文件特权的私有副本，容器保持零额外能力 | Vulkan 初始化，未触发 GLES 回退。77 步，72 次目标呈现，5 次完整关闭 |
| [面板实验版](https://github.com/54pkp/Aurora-ARM64/actions/runs/49486519171) | 在兼容修复上增加下方的三项可选改动 | 核心 191 项、时序 44 项、面板 4 项通过。相同五段路径均通过，Vulkan 未回退 |
| [焦点异常复现](https://github.com/54pkp/Aurora-ARM64/actions/runs/49487981660) | 加入独占焦点和关闭后回焦检查 | 第 11 步第二次关闭时读到图层属性变化。该次记录没有保存图层明细 |
| [回焦复测](https://github.com/54pkp/Aurora-ARM64/actions/runs/49490709346) | 将撤销时的默认属性视为等待中，保持两次空列表与同一窗口回焦条件 | 实际观察到属性归零再消失。72 次显示时原窗口均失焦，5 次关闭均回到原窗口，未使用备选渲染器 |
| [翻页试验构建](https://github.com/54pkp/Aurora-ARM64/actions/runs/49492441045) | 额外编入仅限面板实验的翻页诊断 | 原 4 项面板和 3 项翻页单测分别通过，嵌套环境再次通过 77 步、72 次呈现和 5 次回焦 |

[原生窗口检查](../tools/odin3-clarion/fixture.py)分别识别外层的 Clarion 窗口和内层的 Aurora 进程。必须在日志中确认[实际 Vulkan 初始化](https://github.com/123llyrr/clarion/blob/a75893039c983f555b82240ce90ca14abe3e606f/src/backend/winit.rs#L184-L215)。只设置渲染器、收到窗口映射或发现协议名均不足以通过。测试按[固定的五段操作](../tools/odin3-wayland-ui/check.py)依次打开快捷面板、主菜单、页面、手柄拼音和单游戏语言界面。每次呈现要求匹配当前步骤，关闭检查撤销与销毁。成功的界面测试均检查了 71 份临时配置文件与 6 个日志，指定输入样本命中数和跳过数均为零。此检查只覆盖指定的合成样本。

## 旋转、触摸与直出

在手动工作流中选择 `panel_lab` 才会编入这些改动。默认关闭，未更改掌机会话。

- [方向回写](../tools/odin3-clarion/panel-orientation.patch)将外部协议提交的有效方向减去面板自带方向，保留配置文件的相对方向语义。覆盖活动输出的四种安装方向和八种外部变换，并用 1080 × 1920、270° 的合成面板反复读写，逻辑尺寸应始终为 1920 × 1080。
- [旋转触控](../tools/odin3-clarion/panel-edges.patch)修正零坐标旋转后正好落在右边或下边界的情况。精确端点向内移动 1/256 个逻辑单位，保留屏内点及原本越界的运动。测试覆盖正负原点、八种变换与角点。尚待触摸硬件验证。
- [直出诊断](../tools/odin3-clarion/scanout-audit.patch)默认静默。即使启用也只能观察合成器的分配计划，无法单独认定显示控制器已经扫描了游戏缓冲区。
- [翻页回执](../tools/odin3-clarion/present-audit.patch)只在原生 TTY 且显式开启审计时关联 Smithay 提交与真实翻页反馈。时间次序、代次和序列须通过校验。嵌套运行没有 KMS，无法提供硬件直出证据。即使关联成功，仍须独立确认缓冲区归属和实际平面，几何尺寸一致不能替代这些信息。

[初始化代码](https://github.com/123llyrr/clarion/blob/a75893039c983f555b82240ce90ca14abe3e606f/src/compositor.rs#L805-L816)会在后端声明支持时启用颜色管理。[实体输出策略](https://github.com/123llyrr/clarion/blob/a75893039c983f555b82240ce90ca14abe3e606f/src/backend/tty.rs#L1384-L1400)会在颜色管理启用、存在 HDR 目标或 HDR 已激活时排除主平面和覆盖平面直出。这个条件也可能影响 SDR 游戏。仅凭 8 位像素格式无法确认输入输出色彩完全一致，所有实验均保留该保护。

## 进入实体对照的条件

后续实机复测需分别确认 Turnip 的 Vulkan 后端、横屏原向游戏缓冲、预旋转缓冲、光标与菜单叠加、关闭后恢复、自动 HDR、游戏键盘与独占焦点。记录 KMS 活动模式和翻页，并以同一游戏的缓冲归属交叉核验。按[同机比较规则](archive/odin3-comparison.zh-CN.md)分别汇报功能、帧时间、输入延迟和能耗。

[离线帧预算核查](../tools/odin3_compare/clarion.py)可读取匿名的帧记录。单次采样只代表本代输出的累计计数和各自最近的样本窗口，不足以重建整个游戏过程。该工具对有时间顺序且进程一致的原始轮询数据计算区间差异，拒绝计数倒退、输出代次改变和不相容的刷新条件。
