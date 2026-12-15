# Odin 3 的 Proton 前缀初始化

2026-12-15。针对[启动检查](odin3-launch-check.zh-CN.md)的补充。此前观察到一组残留的 Wine 初始化任务。原父进程已经退出，现有证据不能断定它来自哪个调用点。

## 范围和边界

[启动代码](../crates/client/src/launch.rs)的 `run_quietly` 只用于新前缀中的短命初始化命令。[会话](../crates/client/src/session.rs)会区分正在初始化和已完成的游戏。同一游戏在初始化期间再次按「开始游戏」不会绕过初始化。失败后停止本次启动，保留现有文件，允许再按一次重试。不同游戏使用独立标记。

[Linux ARM64 实现](../crates/client/src/launch/odin_helper.rs)按以下步骤处理超时。

1. 在子进程执行程序之前用 [setsid(2)](https://man7.org/linux/man-pages/man2/setsid.2.html) 建立独立会话和进程组。若建组失败，命令不会运行。[Rust 的 pre_exec 约束](https://doc.rust-lang.org/std/os/unix/process/trait.CommandExt.html#tymethod.pre_exec)要求此阶段只做可安全使用的操作，[Linux 手册列出了 setsid](https://man7.org/linux/man-pages/man7/signal-safety.7.html)。
2. 正常结束按实际退出状态返回。若 180 秒仍未退出，先核对会话号、进程组号和当前持有的子进程。组号必须大于 1，且与 Aurora 所在进程组不同。
3. 仅向该[独立进程组](https://man7.org/linux/man-pages/man2/kill.2.html)发送 TERM。等待 500 毫秒，再次核对归属，再用 KILL 处理该组内尚未退出的工作进程。这个区间保持直接子进程未被[回收](https://man7.org/linux/man-pages/man2/waitpid.2.html)，避免在它先退出后复用数字编号。
4. 最后等待并回收直接子进程。无法核实进程组时只尝试停止手中直接启动的子进程，并提示清理结果未确定。错误日志保留具体失败原因。

整个过程不依赖程序名、游戏目录或前缀路径搜索进程，不向既有服务和游戏所在的其他进程组发信号，不调用全局 Wine 清理命令。已脱离该组的进程、启动器正常结束后仍运行的服务以及其他启动脚本需要独立调查。这项改动不能保证清除所有来源的 Wine 残留。

## 可复现实验

在 Linux 运行 `cargo test -p client --lib launch_host_policy_setup_ -- --test-threads=1`。测试使用临时目录、系统 shell 和有明确自然结束时间的 sleep，无需启动 Wine、Steam 或任何游戏。

- 初始化期间禁止第二次进入。取消或丢弃任务后重新允许手动尝试。另一游戏的状态不受影响。
- 分别验证正常退出、非零退出和不存在的程序。
- 模拟同目录中两组任务。一组为初始化程序，组长收到 TERM 后退出，一个子进程忽略 TERM。另一组独立运行。预期只有初始化组被清理，组长被回收，同目录的无关任务仍在运行。最后由测试本身回收它创建的对照任务。
