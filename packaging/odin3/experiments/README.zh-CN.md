# Odin 3 私有会话实验说明

本目录的补丁与开关只服务 `--odin-sway` 私有会话。所有开关默认关闭；未获主控批准不得在
普通使用或发布入口中默认启用。这里的说明与 3d44e56 之后的分屏停放、1×1 占位窗修订对应。

## 1. 1×1 占位窗延迟全屏（D04）

涉及文件：

- `sway-1.12-placeholder.patch`：应用到上游 Sway 1.12（`88869399f421d9180dd8b6ed0b5a1f4a3585d252`），
  涉及 `include/sway/tree/view.h`、`sway/tree/view.c`、`sway/tree/container.c`、
  `sway/desktop/xdg_shell.c`。
- `odin-placeholder.h`：仅包含无副作用的纯函数；安装到 Sway 源码的 `include/sway/`。
- 构建入口：`.github/workflows/odin3-sway.yml`。它把 `odin-placeholder.h` 复制进源码，
  用 `patch --batch --fuzz=0 -p1` 应用补丁，运行 `tools/test-odin3-placeholder.c`，
  再把两个文件的 SHA-256 写入产物 `build-info`。

### 生效条件

只有同时满足以下条件，自动规则才会被延迟，而不是立刻全屏：

1. 由私有监督进程启动：存在 `AURORA_SWAY_HANDSHAKE` 与 `AURORA_SWAY_EXECUTABLE`。
2. `AURORA_SWAY_DEFER_PLACEHOLDER=1`（精确等于 `1`；其他值或未设置均关闭）。
3. `for_window` 规则原文与命令都精确匹配 `[tiling]` → `fullscreen enable`；
   应用主动请求全屏、显式 IPC 命令、其他 `for_window` 规则都不在此列。
4. 视图是 XDG shell toplevel，映射时 `natural_width == 1 && natural_height == 1`。
5. 该视图是工作区顶层的平铺窗口（不是浮动、瞬态、全局全屏的子窗口），且同一工作区
   已有一个工作区全屏前景容器（`ws->fullscreen`）。

满足时只跳过这一次自动规则并记下前景容器的节点 ID；如果窗口本身是应用主动全屏
（`xdg_toplevel->requested.fullscreen` 或 `request_fullscreen`），或后续提交了大于 1×1 的
几何尺寸且同一前景仍全屏，则按原规则全屏。前景消失、换到别的全屏容器或窗口变浮动时
放弃延迟，不会把延迟规则重放到新的前景窗口上。

### 本修订

`odin_foreground()` 不再要求键盘焦点必须落在全屏前景视图中。此前只要焦点在
对话框、layer surface（菜单/覆盖层）上，`seat_get_focus(seat) != prev` 会让
`odin_foreground()` 返回 0，1×1 占位窗仍会被自动全屏并遮住启动器。现在只要求
“同一工作区存在一个有效的工作区全屏前景容器”；焦点归属不影响是否延迟。

自动规则、显式全屏请求、工具栏/真实窗口（初始尺寸大于 1×1 或提交后大于 1×1）的
处理路径没有放宽。`odin_placeholder_ready()` 仍要求“同一前景容器 + 几何尺寸大于 1×1”，
最多重放一次。任何显式全屏状态变化（客户端 `request_fullscreen`、IPC
`fullscreen` 命令、foreign toplevel 请求）都会在 `container_set_fullscreen()` 入口
清除延迟标记，即使请求模式与当前相同，因此不会在之后覆盖用户或应用的选择。

### 启用与核对

```sh
# 使用打包内的标准 Sway（不是 rotation-lab），D04 才包含该补丁。
# 开关在启动监督进程前导出，会传给 Sway；默认不设置即关闭。
AURORA_SWAY_DEFER_PLACEHOLDER=1 ./start-aurora-sway --drm --stock
```

核对产物：`libexec/sway` 必须来自 `odin3-sway.yml` 的构建；检查 `build-info` 中的
`odin-placeholder.h` 与 `sway-1.12-placeholder.patch` 两个哈希，以及
`libexec/sway --version` 含 `1.12`。当前仅能离线验证规则函数与补丁应用；1×1 占位窗
在真实 `--drm --stock` 会话中的表现仍需实机复测。

### 离线验证

```sh
# 在仓库根目录；编译器可用 cc/gcc 或 zig cc。
cc -std=c11 -Wall -Wextra -Werror -Ipackaging/odin3/experiments \
  tools/test-odin3-placeholder.c -o /tmp/test-odin-placeholder
/tmp/test-odin-placeholder

# 验证补丁在干净 Sway 1.12 源码上可无 fuzz 应用（与应用脚本一致）。
patch --batch --fuzz=0 -p1 -d "$sway_src" \
  < packaging/odin3/experiments/sway-1.12-placeholder.patch
```

### 回退

- 仅关闭实验：不导出 `AURORA_SWAY_DEFER_PLACEHOLDER`（或设为 `0`）。补丁仍在二进制中，
  但规则函数直接返回 false，行为与上游一致。
- 完全回退：回退 `sway-1.12-placeholder.patch`、`odin-placeholder.h` 与
  `odin3-sway.yml` 中对应构建步骤，并重新构建打包 Sway。

## 2. 分屏停放与退出恢复（E02/E03）

实现位于：

- `apps/desktop/src/odin_sway/focus/split.rs`
- `apps/desktop/src/odin_sway/focus.rs`
- `apps/desktop/src/odin_sway/ipc.rs`

### 3d44e56 候选的问题

- 停放后的任何非游戏焦点事件（临时切窗、对话框、layer）都会把 `parked` 清空，
  启动器留在 `9001`；之后即使游戏退出也没有恢复。
- 任何 workspace/output 事件也会清空 `parked`；恢复失败一次就 `take()` 掉租约，
  不会在用户返回、窗口关闭或输出恢复后重试。
- 恢复条件假定原工作区仍获焦且输出/工作区完全不变；用户在别处、输出改名或工作区
  被销毁时永远无法恢复。
- cgroup 路径按固定的 `user.slice` 前缀拼接，而不是使用已验证的
  `/proc/<pid>/cgroup` 完整路径；`cgroup.events` 通知注册失败时也不会停放。
- 等待进程组退出没有上限；通知丢失时恢复动作会永久挂起。
- `split_pair` 和挂起中的 Park 不接受同进程浮动对话框；对话框关闭产生的 Return
  还可能覆盖挂起的 Park。

### 生效条件与开关

- `AURORA_SWAY_PARK_SPLIT=1` 才能启用；未设置、`0` 或其他值均关闭。
- `AURORA_GAME_FOCUS=0` 会关闭游戏窗口归属识别，因此也会使停放/恢复不可用；验证
  E02/E03 时不要设置它。
- `AURORA_SWAY_PARK_SPLIT` 由 Aurora 进程读取；`AURORA_SWAY_DEFER_PLACEHOLDER`
  由 Sway 进程读取。两者都在启动 `start-aurora-sway` 前导出，会沿监督进程继承。
  若同时验证 D04，标准打包 Sway 需用 `--drm --stock`（自动选择的 rotation-lab
  不含该占位窗补丁）；仅验证 E02/E03 时两种私有 Sway 均可。
- 只处理内屏 `DSI-1`、1920×1080、缩放 1、旋转 90/270 的私有会话。
- 只处理原生 XDG shell 游戏、且启动器 PID 与游戏进程组匹配
  `app-aurora-game<AppID>-<Aurora PID>.scope`（从 `/proc/<pid>/cgroup` 读取并校验完整末段）。
- 触发：游戏映射后 2 秒内先观察到全屏，随后在同一映射上退出全屏；等待 85 ms 合并布局事件。
- 场景必须严格为：工作区 `1` 的 `splith` 恰好两个 960×1080 平铺子节点（未获焦的启动器
  与游戏，启动器 app_id 为 `SteamInRust`），游戏获焦，或游戏同 PID 的 XDG 浮动对话框获焦
  （最多 2 个）；其他浮动/平铺窗口、X11 控制台、未知视图一律保持 Sway 原行为。
- 停放：两次 `GET_TREE` 核验同一场景、cgroup 事件文件属于当前启动单元后，用
  `con_id`、`pid`、`app_id`、当前工作区与 `tiling` 选择器把启动器移到工作区 `9001`。
  不发送任何 focus 命令，焦点留在游戏或其对话框上。

### 退出恢复

1. 游戏窗口 `close` 后等待 150 ms，再等待启动单元 `populated` 变为 0；`cgroup.events`
   同时用 epoll 通知与 250 ms 复查，最长 2 秒。若注册通知失败（或无 epoll），退化为
   普通文件复查，不依赖通知机制。若超过等待上限但同启动范围仍有活动窗口（例如对话框），
   继续等待，不恢复。
2. 每次从新的 `GET_TREE` 计算动作，不依赖“上次焦点在哪”的事件历史：
   - 启动器已在原工作区且为唯一视图、尚未全屏：再次全屏（恢复同一启动器窗口，详情页
     由 Aurora 进程内状态保留，无需重新加载）。
   - 启动器仍在 `9001`、用户正在看它（工作区切换/另一输出可见）：直接结束，不抢焦点。
   - 原工作区为空且已获焦：移回并全屏（正常 E03）。
   - 原工作区为空但用户在其他工作区（或另一输出）：仍移回原工作区并全屏；Sway 对非当前
     工作区的全屏只重建该工作区内部焦点，不切换全局焦点，也不发送 focus 命令。
   - 原工作区被其他窗口占用：保持停放，等该窗口关闭/焦点回到空工作区后再判断。
   - 用户正在停放工作区查看启动器（启动器可见/获焦）：直接结束，不移动、不抢焦。
   - 原工作区已被销毁（例如用户在别的会话时游戏退出）：仅在原输出 `DSI-1` 重新可用时
     用同名 `1` 重建；输出改名/工作区被抬到另一个输出但工作区仍在时按工作区 id/名称定位。
   - 启动器被用户移到别处或已不可管理：释放租约，不再干预。启动器的关闭事件会直接
     释放租约；若树中暂时找不到启动器（例如输出被禁用/移走），保持租约等待输出事件。
3. 决定与命令之间再次读取 `GET_TREE` 并要求动作一致；移动后重新规划（移动 → 全屏 →
   完成），不假设一次命令的返回就代表最终状态。
4. 临时焦点切换、对话框开关、工作区/输出事件不会丢弃租约或启动器位置；恢复等待期间
   窗口事件，以及工作区 `focus`/`init`/`empty`/`move`/`rename` 或输出事件都会触发重新判断。

### 测试

离线测试在 `focus/split.rs`（纯树/计划测试，任意平台可跑）与
`focus/tests.rs::parked_ipc`（Sway IPC 模拟，使用内存双向流，不依赖 Unix socket）。
模拟测试注入受控的“启动单元 populated”租约，其余事件、`GET_TREE`、`RUN_COMMAND`、
移动/全屏命令和恢复计划全部走生产代码路径；不接触掌机、systemd、合成器或真实 cgroup。

```sh
# Linux ARM64 开发机或 CI；过滤整个模块即可跑完全部相关测试。
cargo test --locked --offline -p aurora --bin aurora -- odin_sway::focus::

# 只跑 IPC 模拟（测试用内存双向流，不依赖真实合成器或 Unix socket）：
cargo test --locked --offline -p aurora --bin aurora -- odin_sway::focus::tests::parked_ipc::
```

`odin3-sway.yml` 构建 Sway 的补丁测试 `tools/test-odin3-placeholder.c` 不受本次
Rust 改动影响；本次没有修改该文件，也没有修改 `odin3-sway.yml`。IPC 模拟测试可经
只包含 `focus.rs`、`ipc.rs` 的宿主机测试壳运行；本次在 Windows 宿主机测试壳上
25 项全部通过（17 项 `focus`/`split`、2 项 `ipc`、6 项 `parked_ipc`），ARM64
交叉编译通过；ARM64 上仍需按上面的仓库测试入口复跑。Linux 上还会运行
`cgroup_events_path_parses_populated_and_rejects_a_replaced_unit`（真实文件的
`populated` 内容与 inode 校验）和原有的 UnixStream 读包/迟到对话框测试。

### 未验证与回退

- 3d44e56 之后的 Rust 改动已在本机做宿主机测试（含 IPC 模拟）与 AArch64 交叉编译；
  仓库入口的 ARM64 运行结果仍需在 Linux ARM64 环境确认。
- 实机仍需验证：真实 `systemd-run --user --scope` 路径、面板输出切换、对话框、
  用户主动切窗以及 `--drm --stock` 下 D04 的 1×1 占位窗表现。
- 回退：不设 `AURORA_SWAY_PARK_SPLIT`（或设 `0`）即完全回到旧的焦点纠正/关闭恢复路径；
  不设 `AURORA_SWAY_DEFER_PLACEHOLDER` 即关闭 D04 延迟。代码回退到 3d44e56/6d19219
  对应的 `odin_sway`、`focus/split.rs` 与补丁文件即可。
