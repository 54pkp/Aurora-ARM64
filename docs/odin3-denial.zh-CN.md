# Denial 在 Odin 3 上的适用性

2026-12-15，核对 [v0.7.1 发布说明](https://github.com/denialwm/denial/releases/tag/v0.7.1)、[源码提交 b71fe87](https://github.com/denialwm/denial/tree/b71fe87a53f8fdc8cec63164e7ea28a9a3faf182)、Fedora 44 AArch64 仓库元数据及本机显示能力。没有安装或执行 Denial。

**结论**　Denial 有适合本机的预编译包，能作为原生 Wayland 合成器的候选。现阶段使用 [KWin 独立会话](odin3-wayland.zh-CN.md)作基线，与 Sway 等候选进行[同机对照](archive/odin3-compositors.zh-CN.md)。Denial 值得做游戏直出、补帧和功耗对照，尚无证据表明它在 Odin 3 上更快，或能直接把 Aurora 设为唯一外壳。

## 已核对的条件

| 项目 | 证据 | 对本项目的影响 |
| --- | --- | --- |
| 架构和软件源 | [安装脚本](https://github.com/denialwm/denial/blob/v0.7.1/install.sh)列出 Fedora 44 AArch64。[仓库索引](https://packages.denialwm.org/rpm/fedora/44/aarch64/repodata/repomd.xml)指向的 primary 元数据经 SHA-256 核对后读取，列有 0.7.1-1 的主包和 Flutter 引擎 | 两个 RPM 压缩体积约 41.3 和 8.2 MiB，安装体积合计约 134 MiB，另有可选插件管理器。旧构建说明与软件源不一致。尚未核对 RPM 签名或运行 ABI |
| 系统依赖 | 本机 aarch64、glibc 2.43，已有 Xwayland、libinput、libseat、GBM、Vulkan 和 Wayland 基础库。抽查所列依赖缺 denial-flutter-engine 和 xdg-desktop-portal-wlr | 系统为 OSTree。直接运行发行版安装脚本会引入软件源和系统变更。评估阶段不写入系统 |
| 外壳 | [deniald 构建目标](https://github.com/denialwm/denial/blob/v0.7.1/compositor/Cargo.toml#L149-L154)要求 flutter 特性。[自定义外壳说明](https://github.com/denialwm/denial/blob/v0.7.1/docs/CUSTOM_SHELLS.md)以 Flutter 和 Dart 的 ShellApplication 为入口 | 底层为 Rust 和 Smithay。Aurora 可以作为普通 Wayland 应用进行测试。若要独占主界面，仍需验证如何托管底层窗口、焦点、快捷菜单、锁屏及退出；不能直接替换 Flutter 根组件 |
| 输出与同步 | 有 [DRM 初始化](https://github.com/denialwm/denial/blob/v0.7.1/compositor/src/bin/deniald/startup.rs#L200-L245)、[热插拔和恢复](https://github.com/denialwm/denial/blob/v0.7.1/compositor/src/bin/deniald/kms_pipeline.rs#L220-L285)、[刷新和 VRR](https://github.com/denialwm/denial/blob/v0.7.1/compositor/src/bin/deniald/kms_pipeline.rs#L679-L710)、[HDR](https://github.com/denialwm/denial/blob/v0.7.1/compositor/kms/src/kms_state.rs#L2602-L2630)和[显式同步能力检查](https://github.com/denialwm/denial/blob/v0.7.1/compositor/src/bin/deniald/wayland_frontend/startup.rs#L81-L94) | 取决于驱动和连接器，不能从功能表推断内屏可用。自动刷新率切换还取决于内容帧率和内核验证。需单独验证游戏、休眠和热插拔 |
| 直出与覆盖层 | v0.7.1 发布说明和[实际平面测试逻辑](https://github.com/denialwm/denial/blob/v0.7.1/compositor/src/bin/deniald/output_scheduler/plane_probe.rs#L284-L365)显示已实现带条件的直出。有一份[早期设计说明](https://github.com/denialwm/denial/blob/v0.7.1/docs/direct_scanout.md)仍称未实现 | 需要检查窗口是否不透明并铺满屏幕、光标和菜单是否需要合成、格式和旋转是否通过驱动测试。捕获画面可能改变呈现路径。单看帧率无法确认直出 |
| 横屏旋转 | 本机 DSI 物理方向为竖屏。只读 DRM 查询发现主平面公布 0、90、180、270 度旋转，两个活动平面的旋转值为 8，对应 rotate-270。[上游横屏案例](https://github.com/denialwm/denial/blob/v0.7.1/docs/direct_scanout_plan.md#L170-L184)涉及 RedMagic 和应用预旋转 | 仍需核对 Vulkan 的缓冲尺寸、格式、modifier 和变换能否与目标平面一起提交。旧 Xwayland 游戏、原生 Wayland 游戏和 Proton 各自验证 |
| 帧生成与手柄 | [插件迁移审计](archive/odin3-decky-research.zh-CN.md)已记录 LSFG 的专有输出表面和节奏分支。Denial 内置键盘、触控外壳和帧调度不能证明对这些接口兼容 | 必须验证输出尺寸、补帧、HDR、输入焦点和按键穿透。Denial 的前台性能策略还可能与现有功耗插件叠加 |

## 能否关闭 Flutter 直接运行 Aurora

v0.7.1 的[启动参数检查](https://github.com/denialwm/denial/blob/v0.7.1/compositor/src/bin/deniald/options.rs#L426-L453)在开启 Wayland 时强制要求提供 Flutter 应用包。缺少该包时，[默认模式](https://github.com/denialwm/denial/blob/v0.7.1/compositor/src/bin/deniald/options.rs#L349-L375)只检查原子提交，不切换为正常显示会话。因此现成的 deniald 不能直接用 Aurora 可执行文件替代 Flutter 外壳。另行开发极简 Flutter 外壳或将合成器与外壳解耦才有可能改变这一点。两条路径都需要额外维护和测试。

此外，[完整会话启动逻辑](https://github.com/denialwm/denial/blob/v0.7.1/compositor/src/bin/deniald/startup.rs#L141-L152)会处理前一图形会话的收尾。不能在用户正在使用的会话中直接启动另一套 DRM 会话测试。

核对 Fedora 44 AArch64 仓库的 filelists 元数据，SHA-256 为 25cd663bfce166d1a11a1e819e76abb01740c934faa1f6b6979d0c5ceaead61f。该版包没有提供源码中的 [denial-nested](https://github.com/denialwm/denial/blob/b71fe87a53f8fdc8cec63164e7ea28a9a3faf182/compositor/src/main.rs#L94) 可执行文件。现有 deniald 需要 KMS，不能放进当前仅有渲染节点的测试组。

进一步核对了[构建特性](https://github.com/denialwm/denial/blob/b71fe87a53f8fdc8cec63164e7ea28a9a3faf182/compositor/Cargo.toml#L63-L71)和[两个二进制目标](https://github.com/denialwm/denial/blob/b71fe87a53f8fdc8cec63164e7ea28a9a3faf182/compositor/Cargo.toml#L145-L152)。可以单独编译 denial-nested，无需为它引入 Flutter。[事件循环](https://github.com/denialwm/denial/blob/b71fe87a53f8fdc8cec63164e7ea28a9a3faf182/compositor/src/main.rs#L94-L157)使用 Winit 创建一个窗口，切换预设拓扑，随后[绘制拓扑图](https://github.com/denialwm/denial/blob/b71fe87a53f8fdc8cec63164e7ea28a9a3faf182/compositor/src/main.rs#L176-L221)。它没有建立可承载 Aurora 客户端的 Wayland 服务。即使跑通该样例也无法对照全屏游戏、菜单合成和直出。后续考察实际 deniald，保留独立的实体测试条件。

## 对照测试的判据

1. 独立验证包来源、签名及所需动态库。先用隔离测试数据，确认真正运行的后端。嵌套窗口不能替代 DRM/KMS 实测。
2. 对照相同的横屏 1080p、60/120 Hz、电源模式、热状态和游戏场景，分别测待机、原生游戏、Proton、开启菜单及关闭后的恢复。
3. 检查主平面和叠加平面、直出是否回退、真实帧与生成帧、帧间隔 P95/P99、漏帧、CPU 占用、功耗和内存。分别记录开启与关闭显示特效的代价。触控到呈现延迟须单测。
4. 只有保持 Aurora 作为日常唯一入口，菜单、键盘、手柄、休眠和插件准确工作，并能稳定复现收益，才有依据调整主方案。系统安装、登录会话切换和默认启动变更须先确认。
