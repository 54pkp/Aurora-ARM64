# Odin 3 的游戏窗口焦点

2026-12-15，复测[启动研究](archive/odin3-launch-research.zh-CN.md)中 Windows 控制台抢焦点的问题。

## 为什么会分屏

在同一台 Odin 3 的 Sway Vulkan 虚拟屏上，GE-Proton 的 X11 路径为控制台版 D3D11 样例创建了两个普通窗口。两者的 X11 class 和 instance 都是 `steam_proton`。Sway 分屏后，游戏和控制台各占 960×1080，焦点在 `conhost.exe`。IPC 的 `geometry` 仍显示游戏请求了 1920×1080，控制台请求了 657×400。

Sway 1.12 的 `sway/tree/view.c` 在判定浮动和全屏前就会发出 `new`。新窗口出现时立刻读布局容易读到过渡状态。即使第一帧游戏全屏，之后仍可能分屏。原生 Wayland 组的样例窗口会先浮动，随后自行全屏。

## 策略与回退

[IPC 监听器](../apps/desktop/src/odin_sway/ipc.rs)核验两个私有连接的对端 PID 和 UID。[焦点判断](../apps/desktop/src/odin_sway/focus.rs)只处理新建、全屏变化和关闭事件。新建或关闭窗口会取消待执行的旧操作。候选成立后等 85 毫秒合并初始布局事件，再核对两次窗口树和进程身份。空闲时阻塞等待 IPC，没有定时扫描。

- **同一次启动**。窗口 PID 必须属于本用户，完整 cgroup 路径相同，末段必须匹配[启动器创建的单元](../crates/client/src/launch.rs) `app-aurora-game<非零 AppID>-<本次 Aurora PID>.scope`。用进程启动时间检查 PID 复用。最多记录 64 个窗口。未分组、不同游戏或无法确认归属时保留 Sway 原行为。
- **明确的主窗口**。同一个 1920×1080 工作区里只有本次 Aurora 原生窗口、一个客户区原始尺寸为 1920×1080 的游戏窗口和另一个 PID 的小控制台。仅匹配 `comm` 为 `conhost.exe` 或 `wineconsole.exe` 的控制台。仅接受内屏 `DSI-1` 或测试屏 `HEADLESS-1`。当前焦点必须在游戏或控制台上。原生 Wayland 和 Xwayland 均使用相同的布局判断。
- **给对话框让路**。浮动窗口、X11 瞬态窗口、指定窗口角色、非普通窗口、紧急请求、第三方窗口或其他工作区有窗口时跳过。没有基于窗口标题的判断，也不读取进程命令行和环境。多窗口游戏、启动器、非 1080p 游戏和外接显示器继续使用 Sway 默认策略。
- **限制干预**。仅在新窗口出现后两秒内考虑纠正。较晚出现的控制台必须实际打断已全屏的游戏。每个控制台最多触发一次纠正。命令只用数字 `con_id`、`pid` 及 `tiling` 选择器设置全屏，Sway 同步转交焦点。无需额外窗口、画面复制或覆盖层，焦点变化和标题变化不会触发重试。
- **关闭后归还**。同组附属窗口关闭时，只有它出现前已全屏且此时重新获焦的唯一游戏才可能恢复全屏。游戏全部关闭后，沿用原有的单独原生 Aurora 窗口恢复逻辑。IPC 异常只停止监听，游戏继续运行。

启动会话前设置 `AURORA_GAME_FOCUS=0` 即可禁用游戏纠正和附属窗口关闭后的游戏恢复。退出游戏后恢复 Aurora 的原有功能仍保留。无需更改游戏、前缀或系统配置。

## 隔离实测

使用 [D3D11 样例](../tools/odin3-translation-sample.c)的 Win64 console 子系统版本、[原生 Wayland 占位窗口](../tools/odin3-present.c)和[独立的 Rust 测试程序](../tools/odin3-focus-probe.rs)。两组使用相同的虚拟屏、启动器和监听器。对照组仅停用游戏纠正。隔离空间没有用户 systemd，测试程序只接受同一隔离组中指定的样例与控制台进程。正式程序没有这条例外。

| 运行工具 | 显示路径 | 游戏纠正 | 通过 | 每轮纠正次数 | 结束前连续符合条件的采样数 / 总采样数 |
|---|---|---|---:|---|---|
| GE-Proton11-7-aarch64 | X11 | 关闭 | 0/3 | 0、0、0 | 0/19、0/19、0/19 |
| GE-Proton11-7-aarch64 | X11 | 开启 | 3/3 | 1、1、1 | 17/19、18/19、18/19 |
| Proton 11.0 ARM64 | X11 | 开启 | 3/3 | 1、1、1 | 19/19、18/19、19/19 |
| GE-Proton11-7-aarch64 | Wayland | 开启 | 3/3 | 0、0、0 | 18/18、17/18、18/18 |

12 轮均有 180 次 D3D11 Present 成功，退出后全部返回原生占位窗口，关闭占位窗口后无残留窗口。约每 120 毫秒观察一次样例。最后至少连续三次采到预期显示路径、1920×1080、全屏且获焦，稳定后不能再失去焦点或全屏。只在测试中用样例自定义标题区分样例和附属窗口。采样和 Present 次数不能用于推算实际帧率、面板直出、输入延迟或功耗。

收紧主动窗口化保护后，重新构建 ARM64 监听器并单独复测。上表四组依次为 0/19、19/19、18/19、23/23 个连续符合条件的采样，纠正次数依次为 0、1、1、0。四组均正常返回。两版合计，开启策略后 12/12 通过，关闭时 GE X11 0/4 通过。未对其他两种组合做关闭策略的配对对照。

Windows 上 7 项判断测试通过。掌机 ARM64 的 10 项普通测试全部通过，包括 IPC 拆包和迟到对话框。仅隔离脚本调用的 `private_focus` 专项默认跳过。仍需验证真实游戏的 systemd 分组、实际启动器和对话框、手柄菜单切换以及物理屏直出。

| 本地证据 | SHA-256 |
|---|---|
| 前三轮 `console-triple.jsonl` | `0fa04cabafb87de9b033cfe850f12e87d337220738faa93a10f7063a14833b6f` |
| 收紧保护后 `console-v2.jsonl` | `21003847d7c98a59513621da247d45dac23ee714cdd803810ef6af00e5eac977` |
| 收紧保护后 `odin3-focus-probe` | `fc16f7b0b104bfc27d18ae99b71d5345ba3452ef8a257c88fbebfff46ec19773` |

## 复测

在 Linux ARM64 编译环境的仓库根目录执行。准备独立的 `$testdir`，其中已有测试包的 `Aurora/libexec/sway`。下列测试程序只供隔离脚本加载，不随 Aurora 发布。普通单元测试不启动显示服务。

```sh
mkdir -p target
build=$(mktemp -d target/odin-focus.XXXXXXXX)
cp Cargo.lock "$build/Cargo.lock"
cat > "$build/Cargo.toml" <<'EOF'
[workspace]
[package]
name = "odin-focus-check"
version = "0.1.0"
edition = "2024"
publish = false
[dependencies]
serde_json = "1"
libc = "0.2"
tokio = { version = "1", features = ["rt", "macros", "signal", "time", "net", "process", "io-util", "sync"] }
[[test]]
name = "probe"
path = "../../tools/odin3-focus-probe.rs"
EOF
cargo test --manifest-path "$build/Cargo.toml" --test probe --no-run --target-dir "$build/out" --message-format=json > "$build/build.jsonl"
python3 - "$testdir" "$build/build.jsonl" <<'PY'
import json, pathlib, shutil, sys
with open(sys.argv[2], encoding="utf8") as records:
    exe = next(p["executable"] for p in map(json.loads, records)
               if p.get("executable") and p["target"]["name"] == "probe")
shutil.copy2(exe, pathlib.Path(sys.argv[1]) / "odin3-focus-probe")
PY
"$testdir/odin3-focus-probe" --test-threads=1
sh tools/build-odin3-present.sh "$testdir/odin3-present"
zig cc -O2 -s -Wall -Wextra -Werror -target x86_64-windows-gnu tools/odin3-translation-sample.c '-Wl,--subsystem,console' -ld3d11 -luser32 -o "$testdir/odin3-sample.exe"
```

在掌机的仓库根目录运行，复用上面的隔离测试目录。将 `$arm64_ge` 和 `$arm64_proton` 指向具体的工具目录。对照组出现分屏时返回码为 1。单独使用 `--focus-audit` 可以不启动测试监听器，只记录样例窗口的匿名状态变化。

```sh
python3 tools/odin3-compat-test.py "$testdir" proton x11 --tool "$arm64_ge" --vulkan --focus-probe --no-correction
python3 tools/odin3-compat-test.py "$testdir" proton x11 --tool "$arm64_ge" --vulkan --focus-probe
python3 tools/odin3-compat-test.py "$testdir" proton x11 --tool "$arm64_proton" --vulkan --focus-probe
python3 tools/odin3-compat-test.py "$testdir" proton wayland --tool "$arm64_ge" --vulkan --focus-probe
```

## 2026-12-17 内屏补测（c009c82）

**W11、G06**　离线副本被强制结束后原 Aurora 自动全屏获焦，游戏休眠恢复后关闭窗口也返回详情。这两种成功路径都未覆盖请求注意标记阻止恢复、Xwayland 手动切焦后半屏的失败条件。两项仍在待复测队列。 详见[测试记录与待复测清单](odin3-game-mode.zh-CN.md#待测清单与执行顺序)。
