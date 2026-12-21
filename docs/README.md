# Aurora / Odin 3 文档索引

第一次来：从 [项目简介（中文）](../README.zh-CN.md) 或 [English overview](../README.md) 开始。要决定某项能否结单，先看有日期的实机账本，再查逐项证据；不要用调研记录、合入或 CI 替代设备验证。

## 当前核心真相入口

| 想找什么 | 入口 |
| --- | --- |
| 当前基线、实机通过、已修待复测和边界 | [2026-12-22 Wave 1A–6 QA 账本](odin3-2026-12-21-progress.zh-CN.md#wave-1-6) |
| 单项编号和汇总 | [小功能证据](odin3-features.zh-CN.md)；[完整游戏模式场景](odin3-game-mode.zh-CN.md)；[上游功能覆盖](odin3-core-coverage.zh-CN.md) |
| 什么算 Steam Game Mode 1:1 通过？ | [中文台账](odin3-steam-1to1-acceptance.zh-CN.md) / [English ledger](odin3-steam-1to1-acceptance.md)：混合验收和历史像素对照分开 |
| 谁拥有模块、该改哪里？ | [Module ownership](MODULE_OWNERSHIP.md)：Settings、Steam UI、Odin 输入与工程红线 |
| 逐日来龙去脉 | [进展记录](odin3-progress-history.zh-CN.md) / [Progress history](odin3-progress-history.md) |

## 专题技术参考

- **设计、发布与基准：**[主题编写](THEMING.md)、[上游功能对照](parity.md)、[游戏内 Steam 兼容](steam-compatibility.md)、[发布记录](release-notes.md)、[总体基准](benchmarks.md)、[Linux 基准](benchmarks-linux.md)。
- **显示、输入路由与会话：**[Wayland 会话](odin3-wayland.zh-CN.md)、[Sway 与 HDR](odin3-hdr.zh-CN.md)、[窗口焦点](odin3-window-focus.zh-CN.md)、[休眠与恢复](odin3-resume.zh-CN.md)、[Steam Deck 启动路由探针](deck-game-mode-probe.md)。
- **库与启动：**[大屏游戏库与检索](odin3-library.zh-CN.md)、[游戏启动检查](odin3-launch-check.zh-CN.md)、[Proton 前缀](odin3-prefix-helper.zh-CN.md)。
- **插件与兼容：**[Decky 宿主](odin3-decky-host.zh-CN.md)、[原装前端兼容](odin3-decky-compat.zh-CN.md)、[Clarion](odin3-clarion.zh-CN.md)、[Denial](odin3-denial.zh-CN.md)。

## 审计报告目录

`docs/audits/` 预留给各审计工位独立交付。报告以具体文件记录的提交和证据为准；本索引不预告尚未落盘的报告，也不把规划等同于通过。

## 历史归档

[按主题查看历史归档](archive/README.md)：既有调研、早期设备测量、原型与旧交接。两个被仓库外层脚本或源码引用的旧页仍提供兼容入口：[合成器](odin3-compositors.zh-CN.md)、[同机对照](odin3-comparison.zh-CN.md)。它们只导航，不另维护一份状态。
