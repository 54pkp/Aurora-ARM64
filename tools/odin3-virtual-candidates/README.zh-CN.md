# Odin 3 虚拟显示候选测试

在隔离的 ARM64 测量环境中检查全屏 Wayland 客户端、虚拟帧间隔和嵌套会话日志。复用[测量矩阵](../odin3-wayland-matrix.py)的启动配置与[探针](../odin3-wayland-probe.py)的 Bubblewrap 隔离、进程检查和帧回调判定。这里只接受虚拟输出。结果不能证明实屏直出、HDR、游戏性能、实际输入延迟或功耗。

## 离线验证

从仓库根目录执行。Python 3.9 及以上版本，仅依赖标准库。测试使用临时目录、合成帧序列、模拟的输出和进程，不启动合成器或访问设备。临时目录须可写，仓库可只读。

```sh
python3 -I -B -X utf8 -m unittest discover -s tools/odin3-virtual-candidates -v
python3 -I -B tools/odin3-virtual-candidates/odin3-virtual-candidates.py --help
```

Windows 可将 `python3` 换为 `python`。测试会检查仓库目录与平铺目录绑定到相同的六个沙箱路径。缺失、混用或链接到其他位置的共用脚本会在加载前被拒绝。没有创建符号链接权限时，仅相关测试会跳过。

## 两种脚本布局

**在仓库中运行**时，从仓库根目录设置入口。四个新增脚本同级，两个共用脚本位于上一级 `tools/`。

```sh
V=tools/odin3-virtual-candidates
python3 -I -B "$V/odin3-virtual-candidates.py" --help
```

**在临时目录运行**时，可在可信的 Linux 仓库副本中用以下命令平铺六个文件。也可以将这六个文件作为同一批已核验脚本放入预先准备的私有临时目录，并将 `V` 设为该目录。运行不依赖当前工作目录、开发机路径、测试文件或报告程序。

```sh
V=$(mktemp -d) || exit 1
C=tools/odin3-virtual-candidates
cp "$C/odin3-virtual-candidates.py" "$C/virtual_analysis.py" "$C/timing.py" "$C/stages.py" \
   tools/odin3-wayland-matrix.py tools/odin3-wayland-probe.py "$V/" || exit 1
python3 -I -B "$V/odin3-virtual-candidates.py" --help
```

同级有完整共用脚本时优先使用同级。仅当两个共用脚本均不存在且当前脚本所在目录名恰为 `odin3-virtual-candidates` 时才读取上一级。文件类型检查不能验证来源，必须事先校验脚本、二进制、库和资源。尤其要注意，外层会在创建沙箱前加载受信的 `odin3-wayland-probe.py`。

## ARM64 隔离实验准备

仅在获准的独立实验环境执行以下测量。将 `M` 设为已核验的专用测量包目录，不能指向真实用户数据、已有应用安装目录或未知软件包。无需将测量包装入系统。

| 用途 | 依赖与目录 |
| --- | --- |
| 宿主 | 与现有 Odin 3 探针一致的 Fedora ARM64 环境，允许 Bubblewrap 非特权隔离，具备 Python 3、dbus-run-session、dbus-uuidgen、Wayland 工具及 Mesa 渲染驱动 |
| 合成器 | 已验签的 Fedora 44 AArch64 包及匹配依赖解至 `$M/fedora/usr`，所选合成器为 `bin/` 下对应的普通可执行文件 |
| Wayfire | 空插件配置、libdefault-config-backend.so 和元数据。按原测量配置使用 wlroots 0.19 与 GLES2 |
| labwc | 可选试验。先核对 labwc 0.9.6 适用的 wlroots 0.19、主题资源和 `-C` 参数。使用空配置、单个无头输出和 GLES2。建议提供 wlr-randr 设置 1920×1080 |
| Weston | 配套 libweston-15、headless、GL 与 kiosk-shell 模块。同时作为嵌套宿主 |
| Niri、COSMIC | 需要 Weston、niri 或 cosmic-comp 及相应库、en_US.UTF-8。仅允许嵌套启动 |
| ui、nested | `$M/Aurora-Linux-aarch64/` 下的 `aurora`、`launch-aurora`、`libexec/odin3-shell-graphics`。启动器必须支持无账号的 `probe` 演示模式 |
| present | `$M/odin3-present`，与当前[呈现探针源码](../odin3-present.c)的逐帧 JSON 格式匹配。这一路径不挂载 Aurora |

隔离使用全新 HOME、运行目录、私有 D-Bus 和独立网络命名空间。唯一直接映射的宿主图形设备为已有的 `/dev/dri/renderD128`。保留原探针所需的只读显示控制器元数据。不给予 KMS 卡、真实桌面套接字、输入设备、真实插件或账号访问。原始日志保存在沙箱匿名临时文件中。出现隔离失败、设备不符或模式不符时停止该轮，禁止为排障放开设备或直接运行合成器。

## 运行顺序

以下命令适用于两种布局，`V` 和 `M` 的含义见上文。每条命令创建一次新沙箱。先检查 UI，再比较同一刷新率的非旋转呈现。labwc 仅在依赖核验且 UI 测试通过后进入计时批次。

```sh
python3 -I -B "$V/odin3-virtual-candidates.py" "$M" wayfire ui
python3 -I -B "$V/odin3-virtual-candidates.py" "$M" weston ui
python3 -I -B "$V/odin3-virtual-candidates.py" "$M" wayfire present --hz 60
python3 -I -B "$V/odin3-virtual-candidates.py" "$M" weston present --hz 60
python3 -I -B "$V/odin3-virtual-candidates.py" "$M" wayfire present --hz 120
python3 -I -B "$V/odin3-virtual-candidates.py" "$M" weston present --hz 120
python3 -I -B "$V/odin3-virtual-candidates.py" "$M" niri nested
python3 -I -B "$V/odin3-virtual-candidates.py" "$M" cosmic nested
python3 -I -B "$V/odin3-virtual-candidates.py" "$M" labwc ui
python3 -I -B "$V/odin3-virtual-candidates.py" "$M" labwc present --hz 60
python3 -I -B "$V/odin3-virtual-candidates.py" "$M" labwc present --hz 120
```

ui 和 nested 固定 60 Hz 宿主，present 可选 60 或 120 Hz。每次呈现试验先等待 450 ms，再预热半秒、正式提交三秒，分别为 30+180 或 60+360 帧。每个刷新率单独轮换顺序，建议三候选按 ABC、BCA、CAB 各测一次，两候选交替 AB、BA 并平衡次数。保持构建、色深、供电和温度条件一致。嵌套结果只作功能诊断。

## 读取结果

每轮标准输出一份 JSON，保存退出码与原件。参数错误由 argparse 输出用法。测量返回 `scope=virtual`，无实体测量证据。

| 退出码 | 状态 | 处理 |
| --- | --- | --- |
| 0 | ok | 路径完成且未出现已识别的错误。仍需检查丢弃数、长间隔、漏时隙及反馈周期 |
| 1 | failed | 查看 errors、failed_at、probe_error、exits、模式与进程。外层限时 42 秒。PSS 无权限时单独保留 null |
| 2 | review | 功能路径完成，但日志有错误线索，按进程和阶段核对。参数错误也会返回 2，但不输出测量 JSON |

### Wayfire 长间隔

先核对 `initial`、`randr`、`server_mode`、`final_mode`。只接受选中的单个水平 1920×1080 模式，不能依据可选模式列表推断已切换。反馈周期 0 表示未指定，偏离目标超过 1% 的非零周期判失败。

`cadence.columns` 描述 `cadence.rows`，行按提交顺序保留，时间相对正式首帧。长间隔严格大于 1.5 个目标周期。区间连接相邻两次呈现，可能跨过已丢弃的提交。每个 `events` 条目记录起止行、提交间隔、呈现延迟变化、交换耗时和漏时隙。验证“呈现间隔 = 提交间隔 + 提交到呈现耗时的变化”。即使 P50 为正，单帧负延迟也会单独计入 `negative_delay` 并使该轮失败。

[历史样本](../../docs/odin3-compositor-samples.json)中 Wayfire 60 Hz 三轮各有 7/179 个长间隔。若实际常见间隔 T 略短于目标周期 P，则每 T/(P−T) 个间隔可能多跨一次虚拟周期。把 `short_tick_model_intervals` 与 `periodicity.start_gaps` 对照，复查提交、丢弃、成簇和首尾分布，再与 Weston 及 120 Hz 比较。模型只提供待验证假设，历史分位数无法恢复事件顺序。

### Niri 和 COSMIC

分别检查 `stages.host`、`stages.inner`、`stages.aurora`。区间按宿主启动、内层启动、客户端映射、稳态、客户端退出、内层退出、宿主退出分开。映射终点需要原生句柄、全尺寸 DMA-BUF 和至少两次关联帧回调。随后嵌套观察 1.65 秒，独立 UI 观察 650 ms，客户端回收后另留 200 ms 观察撤窗。

每进程最多分析前 2,000,000 字节。跨界行归入读到换行的阶段，写入缓冲可能导致偏移。`errors.egl_bad_surface` 按命中行计数，`legacy_bad_surface_hits` 沿用旧子串计数。历史 4 次命中没有分段依据。稳态出现错误时暂停性能对照。

[离线比较工具](../odin3-compositor-compare.py)可接收通过的 Wayfire 和 Weston 独立 UI 或 present 记录。仅在同一批次、条件统一时组成 JSON 数组。labwc 结果单独保留，现有报告未收录该名称。勿将 nested、review 或 failed 混入性能分组。
