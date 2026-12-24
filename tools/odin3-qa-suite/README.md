# Odin 3 纯手柄巡检与红线取证

交付的是**主人在专用 QA 设备上运行的工具**，不是一份真机合格报告。默认不联网、不发送输入、不写报告。Python ≥3.9；离线计划及单测只需标准库。没有固件写入、提权、Steam 修改或 NPU 控制接口。请勿使用个人账号、私有内容或正在游戏中的会话。结果不自动上传。

## 先看路线，不碰真机

从本目录运行；PowerShell、Linux、SSH 登录后的终端均可运行离线计划：

```sh
python -B capture_tour.py --dry-run --batch-size 6 --jpeg-over-kb 400
python -m py_compile qa_common.py vision.py inhibit_guard.py redline_audit.py capture_tour.py test_suite_static.py
python -B -m unittest -v test_suite_static
```

`--dry-run` 输出可读 JSON（目标、顺序、每一组、所需视觉标记和手柄动作），不运行 grim、busctl、journalctl 或锁；以控制器事件驱动，**无 F9、键盘、鼠标、触摸或自动登录后备**。标准 35 个目标：主页 → 主抽屉 → 设置 14 个 → 库 5 个 → 专用游戏详情 → 属性 5 个 → QAM 六个原生栏 + 条件性 Decky → 电源弹窗。6 张为一组，满覆盖为 6/6/6/6/6/5。仅打开电源弹窗，唯一允许的弹窗内输入为返回。不会启动游戏、安装、修改属性、切换电源或调节控制器。

| 范围 | 目标 |
|---|---|
| 设置 | General、System、Security、Internet、Notifications、Display、Power、Audio、Bluetooth、Controller、Keyboard、Customization、Accessibility、Downloads |
| 库 | Great on Deck、All Games、Installed、Collections、Non-Steam；可见性随账号和内容而变 |
| 属性 | General、Compatibility、Updates、Betas、Controller；肩键切页，跳过其他能力限定项 |
| QAM | Notifications、Friends、Settings、Performance、Media、Help、Decky（如有）；用肩键避免操作性能控件 |

## 真实面板、专用夹具与标记

1. 由设备主人到场，在测试账号内选择一张**可安全打开详情**的游戏卡；不扫描其他账号。仅支持已运行的 Odin 3 Steam 皮肤、正序 1920×1080 `DSI-1` 实际输出。选择错误的输出、分辨率不符、权限/依赖不足均停止；不会退回桌面镜像或嵌套显示。Wayland 原生截屏不是外部相机或 KMS/HDCP 扫描证明。
2. 使用同一普通用户、同一活动 Wayland 会话，已有 `grim`（支持 PPM）、`busctl`、`systemd-inhibit`、`kde-inhibit`、`journalctl` 及允许只读查看当前启动内核日志的权限。设备主可执行 `ssh -T qa-odin 'cd ~/Aurora-ARM64/tools/odin3-qa-suite && python3 -B capture_tour.py --dry-run'`。`qa-odin` 是主人配置的 SSH 别名；SSH 会话若不继承正确显示/会话总线环境，请改在本机终端运行，勿猜用户或提权。套件不自行开 SSH、部署或设置永久参数。
3. 首次使用需由主人为**该构建、分辨率、语言、皮肤**校准标记。`--dry-run` 的 `landmarks.required` 是完整清单，`optional` 是可选/动态目标。主人用真实手柄停到对应状态，运行 `--learn`，仅采样一帧，不发送输入。`--roi X,Y,W,H` 是物理像素矩形，应框区别明显的标题/焦点区域；不存整张采样图，只存 8×8 RGB 指纹。例中的坐标仅说明格式，**不是此设备已经测过的位置**：

```sh
python3 -B capture_tour.py --learn home --roi 120,70,240,48 --profile panel-profile.json
python3 -B capture_tour.py --learn focus.menu-settings --roi 58,330,30,32 --roi 110,326,182,45 --profile panel-profile.json
```

   - `area.*` 要能区分真实状态：`settings-rail` 必须是**焦点在左栏**而非调节控件，`area.qam` 是开放的 QAM；各 `settings.*` / `properties.*` 等要标识**当前内容页**而非可见但未选中的页签。`--variant NAME` 可补充光标位置不同的完整替代样本；每种样本内所有 ROI 均须匹配。`--tol 6` 默认平均每通道容差 6（允许 0..15），不采纯色空白块。请用容易混淆的反例人工校验；视觉匹配不是语义身份验证。
   - 会发送 A 的 `focus.*` 至少要有两个独立矩形，分别确认**当前焦点**和**动作/夹具身份**，并且不能同时匹配其他已知动作。游戏卡的标记应明确不同于 Play；齿轮菜单只确认 Properties。不要使用泛用颜色/相同图标当身份。界面或字体更新后重新校准。
   - 为自动识别启动账号选择器，校准 `startup.picker`。默认不在选择器发送任何按键；`--picker-wait 90` 能等待主人手动到达主页。只有已另行授权、预先保存并**已聚焦**的专用夹具账号，才可校准 `focus.qa-account` 并显式加 `--allow-qa-account`。识别不到、需要密码/Guard、有歧义或属于他人，一律不选、不遍历。切换身份可能引起 Steam 自身写入；首选预登录的专用 QA 会话，若 VDF 红线改变则报告失败。
   - 确认动作前再次取同一帧比对所属区域与焦点，切换后验证目标页；静态截图与确认它的 RGB 帧相同。短暂切换后仍不能识别则停止。动态库页/Decky 未校准或未观察到时记 `not_verified`，绝不假装抓到了。不是全功能像素比较器，也不能替代人工检查内容。

## 保活与巡视

```sh
cd ~/Aurora-ARM64/tools/odin3-qa-suite
python3 -B inhibit_guard.py acquire --ttl 1800
trap 'python3 -B inhibit_guard.py release' EXIT
python3 -B inhibit_guard.py status
python3 -B capture_tour.py --live --profile panel-profile.json --out session01/tour --batch-size 6 --jpeg-over-kb 400
```

`acquire`/`reacquire` 幂等；两个独立子进程，`systemd-inhibit --what=idle:sleep --mode=block` 和 `kde-inhibit --power --screenSaver`，均包裹有时限的 `sleep`。状态固定在 `/tmp/agy-qa-inhibit.pids`（0600、进程锁、当前启动及进程创建时间）；`status` 同时检查属主、主管、两包装器及其 sleep 子进程，不冒充 KDE D-Bus 注册表审计。`hold` 以前台方式持锁；正常退出、信号或单侧启动失败会清理自己的包装器，异常杀死主管时还有 TTL 兜底。不会替主人释放其他应用的锁。

真正的挂起/唤醒单独由主人决定：先运行 `inhibit_guard.py release`，核验 `status` 显示本套锁已释放，然后在设备上手动测试；唤醒后 `inhibit_guard.py reacquire --ttl 1800`、`status`，再采新启动/新窗口基线。本工具从不触发 suspend。程序不修改 systemd/KDE 永久配置。

结果仅写 `~/agy-qa-output/` 下的相对路径，不接受绝对输出路径、`..` 或符号链接。`--out` 指定的新巡检目录必须不存在。每张图片原始 PNG 保留；PNG > `--jpeg-over-kb`（默认 400 KiB）时，若本机已有 Pillow，使用同一帧的原始尺寸、JPEG quality=90、4:4:4 生成副本作为回传首选；不能编码则保留 PNG 并说明原因，**不缩图、不拿近似 qscale 冒充 Q90**。阈值不是 JPEG 尺寸上限。`manifest.json` 记录每张状态、文件、尺寸、输入来源；`batch-01.json` 等每组至多指定张数。可选项缺失或中途停止均留下部分清单，但返回 2。离开终端如未使用 trap，应手动 release。隐私提醒：主页/QAM 可能包含通知等，先检查截图再自行分享。

## 红线：先启只读观察，再采样

下例由主人在同一个终端运行，保持双锁到结束采样后。`VDF_SCOPE` 必须指向**专用 QA 账户**实际要比较的 VDF 文件/物理目录；可重复 `--vdf-root`，起止要用完全相同的顺序。下例只是命令模板：不硬编码用户账号、游戏或设备地址，不读取其他人的目录。

```sh
VDF_SCOPE="$HOME/qa-fixture/steam-config"
python3 -B redline_audit.py watch --seconds 180 --ready-out session01/ready.json --out session01/npu.json &
watch_pid=$!
while [ ! -f "$HOME/agy-qa-output/session01/ready.json" ]; do kill -0 "$watch_pid" || exit 2; sleep 1; done
# 观察器先启动，随后才取基线；若窗口不覆盖起止，报告 UNKNOWN，不放行。
python3 -B redline_audit.py baseline --vdf-root "$VDF_SCOPE" --out session01/baseline.json
# 此处执行上面的 --live；时长应小于观察窗口。
python3 -B redline_audit.py end --baseline session01/baseline.json --vdf-root "$VDF_SCOPE" --out session01/end.json
wait "$watch_pid"
python3 -B redline_audit.py check --baseline session01/baseline.json --end session01/end.json --npu-report session01/npu.json --out session01/redlines.json
```

| 项目 | 证据与边界 |
|---|---|
| boot、DPU | 起止同 boot_id、单调时钟有序，当前启动内核日志 cursor 哈希链前缀相同；比较 DPU/DRM/DSI/panel 错误的**增量**。既有历史错误不算新增。缺权限、空日志、轮替/截断或重启 → UNKNOWN。规则会保守标出显示相关报错，不代表所有驱动故障都能被日志捕获。 |
| Steam VDF | 只读流式 SHA-256，检查读期间文件身份/大小/时间稳定，核对新增、删除和内容变化。不跟随目录符号链接；明确覆盖的每个物理目录/文件须主人列出。未读到任何 VDF → UNKNOWN；这里只证明起止内容一致，不排除中间改回。报告保留相对文件清单与哈希，无 VDF 正文。 |
| NPU | 对 `/run/vela-npu/power/` 只作目录和被动 inotify 只读观察，不向任何控制写值。只有观察器覆盖基线开始至终点结束、没有队列溢出/监视丢失且未观测到写/属性/增删改名事件才报告“覆盖窗口未观察到”。未启动、短窗口、嵌套/链接控制、丢事件 → UNKNOWN；观察到变动 → FAIL。不是对所有内核、硬件或其他写路径的零写证明，不自动归因。 |
| 双锁 | 分别在起止核对 systemd 和 KDE 持锁包装器及 sleep 子进程；不是对两次采样间每一时刻的外部锁状态证明。 |

`check`：JSON 在 stdout、中文表在 stderr；退出 0=全部 PASS、1=有 FAIL、2=证据不足/条件不满足。更换启动、观察窗口或 VDF 范围，应重新做完整一对采样；不可把以前的结果记为本次放行。

**证据上限**：这里的控制输入是 InputPlumber `SendButtonChord` 合成手柄事件，不走物理 Source → Profile 全链路；不是物理按键、真实面板观感、SteamOS 对照像素或真实挂起/唤醒闸门。本交付未连接、扫描或操作任何真机。

## S0-QA 常青外壳与离线沙盒 APK 构造器

- `qa_run_wrapper.py`（纯 stdlib，单测 `test_qa_run_wrapper.py`）：提供 ECMA-48 ANSI 转义剥离（`strip_ansi` / `strip-ansi`）、动态 SHA-256 测量（`check-helper` 默认不钉死历史 SHA，仅在显式传 `--expected-sha256` 时校验）、5 项红线清单与内核自动核对（704 VDF / 4085 userdata / 421 saves / 动态 Sway 连续性 / DPU·LUT·enc35 零增量，`audit-redlines` 输出 ≤15 行摘要），以及拒绝 `/tmp` 等易失目录的不可变 `O_CREAT|O_EXCL` 原始字节备份门禁。
- `sandbox_apk_builder.py`（纯 stdlib 零外网，单测 `test_sandbox_apk_builder.py`）：生成确定性、结构合法的最小离线测试 `.apk`（合法 ZIP、二进制 AXML `AndroidManifest.xml` 声明 `package="dev.agy.test.sandbox"`、Dalvik DEX 035 `classes.dex` 及 `META-INF/MANIFEST.MF` SHA-256 摘要），限定 `dev.agy.test.*` / `invalid.agytest.*` 包名与 `agy-test-*.apk` 排他创建，并配套 `SandboxApkContext` 保证 100% 清理（仅用于无签名离线/沙盒 `P04a.03` / `P04b` 验证）。

```sh
python -B -m unittest discover -s tools/odin3-qa-suite -p "test_*.py"
```
