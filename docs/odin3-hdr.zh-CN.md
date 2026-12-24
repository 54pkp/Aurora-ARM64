# Odin 3 上的 Sway 直出与自动 HDR 验证

对应[游戏模式清单](odin3-game-mode.zh-CN.md)的 W06、W21，也可复核 W08、W15 和 S03。**当前只能确认无特效下的内屏直出。自动 HDR、补帧、直出三者同帧生效仍待实测。**

2026-12-15 的[内屏记录](archive/odin3-compositors.zh-CN.md#内屏色彩能力与原生直出)显示 DSI-1 缺少标准连接器属性 `HDR_OUTPUT_METADATA`，但 3 个主平面和 5 个叠加平面具备匹配的色彩管线。两条路径要分别保留。不能为得到 HDR 标记强制切换输出、覆盖色彩配置、修改屏幕亮度或关闭已有自动 HDR。

## 如何读结果

| 证据 | 能说明什么 | 还缺什么 |
| --- | --- | --- |
| EGL 的 RGB 每通道 10 位，或 KMS 的 XR30、AR30 | 缓冲存储精度。客户端与主平面分开计数 | 传递函数、输出信令、屏幕实测位深 |
| 探针全局 `pq`、`bt2020`、`parametric` | 合成器公布的输入参数能力 | 具体输出当前的编码、游戏提交的描述 |
| 输出 `encoding=pq-bt2020` | 该输出的 Wayland 图像描述为 PQ 和 BT.2020 | 已生效的连接器元数据及实际画面 |
| Sway `features.hdr` 与 `hdr` | 分别表示 Sway 的输出能力判断与已应用图像描述。缺项为 null | 两项都不代表游戏开启自动 HDR |
| `hdr10_metadata=pq-static` | 与翻页对齐的活动连接器 blob 报告静态类型 0、EOTF 2、描述符 0 | 只确认 PQ 静态信令，仍要核对色域、内容和亮度 |
| `auto_hdr=plane-lut-consistent` | SDR 基层与本项目特定逆色调映射表的绑定证据匹配 | 实测色彩、画面归属和菜单隔离 |
| `scanout=primary-aligned` | 呈现反馈、合成器决策、完成翻页和单个主平面样本吻合 | 单靠 FB 编号无法反推所有者，零拷贝也无法证明发生过色彩变换 |

**已有数据可复算。** 在仓库根目录执行下面的离线命令，Python 只用标准库。

~~~sh
python3 -B tools/test_odin3_hdr_report.py
python3 -B tools/odin3-hdr-report.py --panel docs/odin3-internal-panel.json
python3 -B tools/odin3-hdr-report.py --observations packaging/odin3/experiments/hdr/plane-fixture.json
~~~

[匿名实测](odin3-internal-panel.json)有 11 组完成，另有 1 组采集失败。10 组使用 10 位客户端，其中 5 组有 10 位主平面直出。全屏与菜单关闭后均符合直出判据的共 6 组，其中 4 组还有逐帧翻页对齐证据。菜单阶段零拷贝合计 0。记录未采集逐帧色彩绑定，不能把这些计数与其他时刻的色彩快照拼为共存结果。

[三帧样本](../packaging/odin3/experiments/hdr/plane-fixture.json)是人工构造的 AR24、120 Hz、硬件旋转对照。输出保留 `scope=fixture`，预期为 `table=neutral`、`coexistence=indicators-aligned`、`hdr10_metadata=unknown`。它只验证判定逻辑。所有报告的 `visual_effect` 和 `frame_generation` 保持 `unverified`。

## 构建与无屏测试

[构建脚本](../tools/build-odin3-hdr-probe.sh)需要 C11 编译器、pkg-config、wayland-client ≥ 1.20、wayland-scanner 和含 staging/color-management/color-management-v1.xml 的 wayland-protocols。可使用 Fedora 的 gcc、pkgconf-pkg-config、wayland-devel、wayland-protocols-devel。脚本仅编译程序，不下载依赖或安装文件。输出路径由调用方指定。

~~~sh
lab=$(mktemp -d) || exit 1
sh tools/build-odin3-hdr-probe.sh "$lab/odin3-hdr-probe" || exit 1
python3 -B packaging/odin3/experiments/hdr/test_probe.py "$lab/odin3-hdr-probe"
~~~

[模拟服务](../packaging/odin3/experiments/hdr/test_probe.py)在 Linux 普通用户下新建私有临时 Unix 套接字，只允许发现全局、查询输出、同步和销毁。它仅向子进程传递临时运行目录及显示名，既不连接现有桌面，也不需要 GPU 或输入设备。覆盖无协议、v1、旧版匿名输出、双屏 SDR/PQ、描述失败、描述变化、热拔出、数据缺项和缺少结束事件。最后一项预期约 5 秒超时。没有本机协议 v2 头时允许协商到 v1。

## 在已获准的隔离会话中取样

先确认环境里的显示名属于本次测试会话。以下两条命令独立执行，分别查询 [Wayland 描述](../tools/odin3-hdr-probe.c)和 Sway 的输出状态。原始 GET_OUTPUTS 可能含序列号或工作区名称，应直接经管道送给[离线报告器](../tools/odin3-hdr-report.py)，只保存筛选后的结果。

~~~bash
set -o pipefail
"$lab/odin3-hdr-probe" | python3 -B tools/odin3-hdr-report.py --probe -
swaymsg -s "$SWAYSOCK" -t get_outputs -r | python3 -B tools/odin3-hdr-report.py --sway -
~~~

探针拒绝空的 WAYLAND_DISPLAY 及继承的 WAYLAND_SOCKET。它仅绑定 wl_output 和 wp_color_manager_v1，按本地头与服务版本最多协商 v2。它不创建窗口、不提交缓冲、不读取 ICC 内容、不打开 DRM 节点。查询为一次性阻塞等待，最多 32 个输出，每类 64 个枚举。成功返回 0，连接或快照失败返回 1，参数或显示环境不符返回 2，超时返回 124。设备变化时丢弃本次结果，待状态稳定再按需查询。无协议时版本为 0，相关输出为 unavailable。单个描述失败标为 failed，原始 JSON 仅保留数值原因。未知值保持 null。输出名不可用时不按列表位置跨快照匹配。

探针的原始枚举和单位遵循 [Wayland 色彩管理协议](https://wayland.app/protocols/color-management-v1)。坐标按 R、G、B、白点排列，每对 xy 放大一百万倍。最低亮度与幂指数放大一万倍，其他亮度用 cd/m²。探针读的是输出图像描述，无法旁观其他客户端的 surface。输出描述、默认参考白和配置中的 650 尼特均不能代替光度测量。

报告器每个参数可接一个文件，默认格式为 JSON，至多一个用 - 读标准输入。`--caps` 接收已有的 [odin3-planes --color-caps](../tools/odin3-planes.c) 完整快照，只检查属性清单。具体管线的次序和尺寸沿用 `aurora --odin-color-check`。常规输入上限 256 KiB，逐帧观察为 2 MiB。无效输入返回 2。返回 0 表示解析完成，未验证的项目仍应保持未测。

### 离线解码已有的 DRM 元数据

`python3 -B tools/odin3-hdr-report.py --hdr-blob saved-metadata.bin` 可独立核验一份已保存的二进制样本，按 [Linux hdr_output_metadata](https://github.com/torvalds/linux/blob/v6.18/include/uapi/drm/drm_mode.h#L822-L904) 的小端 ARM64 布局读取 32 字节，忽略尾部两个填充字节。xy 坐标放大 50,000 倍，最低母版亮度放大 10,000 倍，最高母版亮度、MaxCLL 和 MaxFALL 单位为 cd/m²。该输入始终输出 `binding=unknown`。即使同时传入历史直出记录，也不会把独立文件关联到任何一次提交。二进制字段与 Wayland 参数的坐标比例不同。

## 为什么两条路径需要独立验证

依据[私有实验工作流](../.github/workflows/odin3-rotation.yml)锁定的 Sway 1.12（88869399）与 wlroots 0.20.2。该工作流的两个上游归档已按 SHA-256 复核，系统安装的其他版本要重新核对。

1. [Sway 注册协议](https://github.com/swaywm/sway/blob/88869399f421d9180dd8b6ed0b5a1f4a3585d252/sway/server.c#L625-L655)取决于渲染器能否做输入色彩变换。[Vulkan](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/render/vulkan/renderer.c#L2531-2533)开启输入和输出变换。[GLES2](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/render/gles2/renderer.c#L519-535)没有相同能力。Vulkan 可以声明支持 PQ 输入，而 [wlroots 输出描述](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/types/wlr_color_management_v1.c#L254-274)在未设置颜色时仍返回 Gamma 2.2 和 sRGB 原色。其[亮度信息](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/types/wlr_color_management_v1.c#L144-173)来自传递函数的默认值。
2. [Sway 输出检查](https://github.com/swaywm/sway/blob/88869399f421d9180dd8b6ed0b5a1f4a3585d252/sway/config/output.c#L351-L388)同时需要 BT.2020、PQ 和渲染器输出变换。请求 HDR 会影响[默认渲染位深](https://github.com/swaywm/sway/blob/88869399f421d9180dd8b6ed0b5a1f4a3585d252/sway/config/output.c#L464-L473)，但[已有色彩配置可能阻止 HDR](https://github.com/swaywm/sway/blob/88869399f421d9180dd8b6ed0b5a1f4a3585d252/sway/config/output.c#L557-L564)。[IPC 分开公布两项](https://github.com/swaywm/sway/blob/88869399f421d9180dd8b6ed0b5a1f4a3585d252/sway/ipc-json.c#L322-L414)。
3. [DRM 能力来源](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/backend/drm/util.c#L97-106)要求 Colorspace 属性与显示信息里的 BT.2020 支持，以及 HDR_OUTPUT_METADATA 属性与静态类型 1、PQ 声明。[原子提交路径](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/backend/drm/atomic.c#L207-247)构建标准信令。按此前 DSI-1 的属性清单，这版后端缺少声明 PQ 输出的前提。外屏独立验证，不能继承内屏结论。
4. [默认 surface](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/types/scene/surface.c#L290-298)按 Gamma 2.2 与 sRGB 原色处理。[直出颜色检查](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/types/scene/wlr_scene.c#L2027-2046)要求有输出描述时传递函数和原色匹配，无描述时只放行默认或均未声明的缓冲。还要求[单一候选、没有额外输出变换且不用渲染 gamma 表](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/types/scene/wlr_scene.c#L2437-2450)。项目的[旋转实验](../packaging/odin3/experiments/wlroots-0.20.2-rotation.patch)保留颜色检查，不能靠旋转绕过颜色不匹配。
5. Armada 的[逆色调映射](https://github.com/armada-os/armada/blob/55f73167ee8a856f6cb5e05561151ee3fb2d82b9/packages/gamescope/patches/0037-color-add-auto-hdr-inverse-tone-mapping.patch)和[实际呈现接入](https://github.com/armada-os/armada/blob/55f73167ee8a856f6cb5e05561151ee3fb2d82b9/packages/gamescope/patches/0038-drm-add-direct-auto-hdr.patch#L538-L634)分开实现。后者检查用户开关、当前输出、可用的未租借平面、色彩状态与冲突。仅为 SDR 游戏基层选择专用表，菜单沿用原表。必须合成时，着色器在混入菜单之前对基层使用同一变换。wlroots 0.20.2 的 DRM 后端及当前旋转实验均未接入这套逐平面 LUT。即使硬件提供管线，也不能据此宣称 Sway 已实现该功能。

## 虚拟输出对照

2026-12-15 在 Odin 3 上用 ARM64 探针跑完 9 个模拟协议用例，再用[隔离脚本](../packaging/odin3/experiments/hdr/virtual.py)启动 5 种临时虚拟输出，每种分别选 60 和 120 Hz。10 份查询均正常结束，两个目标刷新率下的色彩能力结果一致。运行目录沿用[虚拟屏测试](../tools/odin3-scanout-test.py)的依赖和沙箱，另放入已编译的 `odin3-hdr-probe`。例如运行 `python3 packaging/odin3/experiments/hdr/virtual.py "$lab" sway-vk --hz 120 --lab on`。单独的模拟协议用例目录不含合成器依赖。

| 虚拟输出 | 公布版本 / 探针绑定版本 | 公布的输入传递函数 | 当前输出描述 |
| --- | --- | --- | --- |
| Sway GLES 发行版 | 未公布 | 无法查询 | 未知 |
| Sway Vulkan 发行版与旋转实验版 | 2 / 2 | 支持 PQ，未列 HLG | Gamma 2.2，最大与参考亮度均为 80 cd/m² |
| KWin Wayland | 3 / 2 | 支持 PQ 和 HLG | Gamma 2.2，最大与参考亮度均为 80 cd/m² |
| Jay 1.15.0 虚拟输出实验版 | 未公布 | 无法查询 | 未知 |

存在描述的输出均为 `tf_named=2`、`primaries_named=1`。这里只检查虚拟输出所公布的描述。输入端接受 PQ 不能证明面板输出 HDR，虚拟环境缺少协议也不能据此否定实体输出的全部色彩能力。没有改动面板模式和用户的自动 HDR 偏好。

## 逐帧证据约定

`--observations` 仅接收与上面三帧样本同结构的单个稳定区间，限 DSI-1、固定 60 或 120 Hz。现有探针和匿名摘要无法生成整份逐帧观察。真实 `scope=panel` 需要额外的同次提交取证，尤其是生效的 COLOR_PIPELINE、两个操作的 BYPASS、DATA 对应表摘要及连接器信令。不能从属性能力、期望值、CPU 生成表或单独的 TEST_ONLY 填入这些字段。报告器检查输入间的一致性，无法为采样来源背书。

- `source` 允许 sdr-gamma22-native、hdr10 或 unknown，`path` 允许 plane、compositor、off 或 unknown。只有输入色域已经按面板原生色域解释、Gamma 2.2 且符合[本地模型](archive/odin3-compositors.zh-CN.md#自动-hdr-离线模型)参数的 SDR 游戏才选第一种。默认 sRGB surface 不能据此推断已做原生色域映射。
- `feedback` 依次为 wp_presentation 的序号、单调时钟纳秒、标记位。`flip` 依次为完成翻页序号、同一时钟纳秒、CRTC、主平面、FB、请求旋转掩码。两者的序号与时间须完全相等。`direct` 来自合成器对这段的实际决策，缺失用 null。直出还需要硬件时钟、硬件完成、零拷贝三位齐全。
- `planes` 为同一刷新期的稳定平面快照。沿用[原有检查](../tools/odin3-scanout-test.py)核对裁剪、覆盖范围、FB、方向、混合、多主平面和叠加。1920×1080 横屏缓冲由主平面做四分之一转，历史实测掩码 8。预旋转缓冲为 1080×1920，历史 Wayland transform 3，翻页请求旋转 0 对应 KMS 恒等掩码 1。区间至少有 3 次匹配和 2 个 FB，平面、格式与 modifier 均稳定，才给出主平面吻合。短样本无法替代完整稳态和恢复测试。
- `color.flip` 须独立来自同次生效提交，不能只抄目标帧的序号。校验非零管线、两个操作都未旁路、同一管线和同一已知表。`lut_sha256` 是 257 点一维表接 17³ 三维表共 82,720 字节的小端 drm_color_lut32 摘要。本工具仅识别 Aurora 的 uniform 和 neutral 两份参考表。其他增益、亮度、白点和第三方表保留未验证。HDR10 内容若命中此 SDR 表则提示 `possible-double-mapping`。
- `color.metadata` 缺失或 null 表示未知，`{"blob_id":0}` 表示可用属性未绑定。非零时可带 64 个十六进制字符的 `raw_hex` 或解码后的 type、eotf、descriptor，分别对应外层 metadata_type、内层 eotf 与内层 metadata_type。两种数据并存时必须一致。只有三者为 0、2、0 才标记 pq-static。未知与未绑定均不阻断独立的内屏 SDR 逆映射检查。若有矛盾信令、错帧、未知表、旁路或合成，不能报告两项同帧吻合。

有证据缺失或矛盾时，报告可附带 `issues` 原因列表。先检查 `feedback-mismatch` 或 `refresh-mismatch`，再查 `plane-mismatch`、`color-flip-mismatch`、`unconfirmed-lut` 与 `conflicting-signal`。缺少直出决策或反馈标记时保留未验证状态，不能用相邻翻页补齐。

## 上机验收与回退边界

以下项目尚未在本轮执行。沿用原有掌机控制和用户设置，先取得所需的实体会话许可。工具不启动游戏、Steam、插件或合成器，不设置环境偏好，不切换任何模式。

| 场景 | 核对重点 |
| --- | --- |
| SDR 原始与自动 HDR，横屏与预旋转 | 同场景记录全屏、菜单、恢复，分别核对输入描述、实际表、亮度阶梯、肤色和高光。菜单阶段允许合成，检查菜单未套用游戏表，关闭后恢复且无旧表残留 |
| 原生 HDR10 或外屏 | 按输出独立检查输入、当前编码及活动信令，排除重复转换。拔出、休眠、恢复后重新取样，勿复用旧输出身份 |
| 自动 HDR 加补帧 | 需要独立的补帧开关与生成帧身份，关联同一游戏、时间与最终翻页。补帧器的最终缓冲直出只证明最后一段，帧率翻倍不能单独证明补帧。另测手柄、触摸坐标、延迟、整机功耗 |
| 协议缺失、分配或提交失败、菜单覆盖 | 保留可用的 SDR、原生 HDR 或已有自动 HDR 路径。优先保持呈现，允许合成并说明未直出。缺少可验证的替代变换时说明缺口，保留用户偏好，不写入关闭状态，不循环重试 |

退出后分别复核亮度、刷新率、方向、色彩、手柄归属与原控制方式。截图和源缓冲往往早于扫描输出变换，画质验收还需面板侧观测。W06 的其他功能以及 W21 的实际补帧与功耗仍需独立记录。

## DSI-1 实验 PQ：仅离线核对

在候选实验分支上，可用以下入口检查同一次已保存的 120 Hz 直出序列。
LUT 文件来自已独立核对的候选编译产物，SHA-256 来自独立审阅的构建清单；
不要从观测 JSON 取参考哈希，也不要把 native-gamma 表或合成夹具当作候选。

    python -B tools/odin3-hdr-report.py --dsi650-pq saved.json --candidate-lut candidate.lut --candidate-lut-sha256 REVIEWED_SHA256

odin3-hdr-dsi650-pq-observations-v1 复用同 flip 的 feedback、flip、direct、planes；
限定 source=sdr-gamma22-bt709、path=plane、DSI-1/120Hz，显式 Gamma 2.2/BT.709
且 AR24/XR24 framebuffer。每帧 color 带同 flip、与主平面相同 t_ns、活动 pipeline，
以及 signal（connector、crtc、source_explicit、source_tf=2、source_primaries=1、
output_tf=11、output_primaries=6、colorspace=BT2020_RGB）。
ops 按活动 1D→3D 链保存实际 id/type/size/next/interp/bypass、data_blob_id、data_bytes、
data_sha256；SHA-256 分别直接取自各自已绑定的 kernel DATA blob，不是预备文件。
同次 metadata 要有 connector 上实际非零 blob_id 和 raw_hex，不能借用另一次库存。
scope=fixture 对应合成；缺失、错误或混源均不能写成实验通过。

新 dsi650_pq.pq_binding 仅表示保存记录的指标一致，不鉴定采集来源、不证明亮度；
与旧 plane-lut-consistent 不等价，不能填进旧 Lab 校验。还须单独审查真正的
同 flip 采集器、候选编译产物和同一 compositor 下可逆的 baseline→trial→restored；
禁止用重启或替换缓存 LUT 凑证。目前物理 Lab 仍 NO-GO，本命令不采集、不改显示。

实验仅接受已生效的 DSI-1 1080×1920、120000 mHz；未知或其他刷新率均不启用。正在切换模式或输出描述的提交不能启用，检查本身也不切换模式。固定源构建、同次翻页取证及同一合成器进程的试验与还原未证实前，Lab 仍不放行。

The W52-CM isolated CI candidate, rebased onto product 9ecd9b0b, runs its compile/reverse audit only on a push to `exp/odin3-dsi-hdr-w52cm-9ecd9b0b-slot03`. The workflow does not start the compositor, publish an artifact, deploy, or authorize Lab. Source reversal in CI is not a same-process display rollback.
