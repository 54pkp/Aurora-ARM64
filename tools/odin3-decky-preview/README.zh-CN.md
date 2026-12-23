# Decky 原装 ESM 离线预览

[预览脚本](../odin3-decky-preview.py)只读显式指定的本地输入，逐个运行已打包的隔离 `start-host`。不用真实 Loader、账号、图形会话或设备。三个 JSON 只供测试，不进入产品。只使用自己核对过的前端、清单和宿主。SHA-256 只能证明输入与清单一致，不能证明来源可信。

## 准备清单

自行在仓库外的私密目录准备 UTF-8 JSON 数组。以下仅为格式示例，需替换文件名、版本和摘要。路径相对于显式指定的根目录。脚本不会搜索 HOME、枚举插件或读取 source map。

```json
[
  {
    "file": "sample.mjs",
    "name": "Wine Cellar",
    "version": "test",
    "sha256": "<64 位十六进制 SHA-256>",
    "steps": ["accept", "down", "back"]
  }
]
```

也接受早期五列数组 `[目录名, 摘要, 名称, 版本, 文件清单]`，只读取目录下的 `dist/index.js`。文件名不得为绝对路径、跨目录或经过符号链接。最多 64 项，每项最多 32 步。插件名对应 fixtures 与 arguments 的同名表，`services` 为保留名称。

## 运行

Python 3.9+ 标准库。先跑独立单测和预检。命令中的变量均由调用者显式指定。预检读取并核对文件，不启动任何宿主。

```sh
python3 -B tools/test_odin3_decky_preview.py -v
python3 -B tools/odin3-decky-preview.py --check --root "$ESM_ROOT" --manifest "$INVENTORY"
```

实际预览仅供普通用户在 Linux 上运行。指定可信发布包内的 `start-host` 可执行文件，旁边必须有配套的 host.js 和 bridge.py。宿主依赖 bubblewrap、GTK4 Broadway 与 WebKit 等运行组件。启动失败不会改用桌面浏览器或放宽隔离。

```sh
python3 -B tools/odin3-decky-preview.py --root "$ESM_ROOT" --manifest "$INVENTORY" --host "$START_HOST"
```

- 默认不保存截图。可加 `--screenshots "$NEW_PRIVATE_DIR"`，须是尚不存在的目录。目录权限 0700，文件权限 0600。文件按零起始清单序号与步骤编号命名，00 步为首屏。只保存该步最后一张新帧。截图含界面内容，勿上传或提交。
- `--timeout 8` 限制单个面板交互总秒数，`--settle 0.45` 控制首次挂载并收到帧后和每个动作后的等待。步骤可用方向键、accept、back、a、x、y、lb、rb、lt、rt、start、select，或 `{"x":40,"y":80}` 点击 590×694 视图，或 `["visible",false]` 更改可见性。可选 `--keyboard` 只给空白、明确非敏感的文本或搜索框输入固定测试词。其余请求取消。
- 默认使用本目录的三个文件。可用 `--data "$SYNTHETIC_DIR"` 指定另一套**纯合成**数据。fixtures 按表和方法给出解析值，null 是合法结果。arguments 给出可接受的参数变体列表，插件调用为数组，服务为对象。类型、字段和值必须一致，布尔与数字不互换。context 只含合成游戏、语言、设置及只读标记。演示 ID 为 11，改动时同步修改服务详情与参数。Odin3 NPU Power 始终只读。所有回复均为内存匹配，未知请求拒绝。
- 标准输出只有一份摘要 JSON，用 id 定位清单序号。call、service、warnings、errors、rejected 为次数。mount_ms 与 first_frame_ms 从创建进程前计时，exit_ms 包含排空和退出，total_ms 包含整个渲染过程。只报告计数、耗时及固定状态，不回显参数、名称、路径、源码、异常正文或宿主标准错误。返回码 0 为预检成功或全部预览通过，1 为某项失败，2 为配置无效或运行环境不可用。
- 预览通过要求挂载、至少一个结构与尺寸正确的 PNG、无报错和被拒请求、完成动作并正常退出。警告单独计数。Wine Cellar 私有 WebSocket 仍受隔离，进入 Preparing 也可能通过首帧检查。该结果不能证明页面内容、真实后端行为、硬件或手柄操作已通过。

## P02b.05：刷新率行的同次回包取证

离线：在仓库根运行 `node --test packaging/odin3/decky/requests.test.mjs packaging/odin3/decky/requests-lifecycle.test.mjs`。P02b.05 合成回包使用真实渲染器请求队列和内存发送器，区分支持位 true、false、缺失、类型不符、显式失败与没有同 ID 回包。不启动 Loader 或 Armada，也不验证原装页面渲染。

下次已授权的实机 QA 只通过 Armada Control 设置页触发现有读取，不直接调用 RPC、改权限或保存。固定 Aurora 构建、插件版本、策略模式和同一个视图代际。对自然发起的 `get_device_config`，只记录请求 ID、实际调用形态（无参/其他）、后端结果类别，以及同 ID 的渲染器结果类别。成功时两侧只摘录 `panelCalibrationSupported` 的 true/false/缺失/类型不符；无调用、失败、超时和未观察到应分别标记。另记页面的 `hasDeviceConfig`（若可观测）、刷新率行是否出现、`PanelCalibrationModal` 是否打开并取消、设备写入是否为 0。不保存原始回包、错误正文、账户标识或令牌。

后端同次回包为 true 而渲染器结果改变，才追查转发；两侧同为 true 但行未出现，则查看原装页面状态与焦点。若只看到通用「部分插件功能暂时不可用」、收到另一请求的回执，或缺任一侧观测，不能推断支持位被丢弃。变更视图或出现未授权操作即停止，仍记 BLOCKED，不以 RGB 页替代。

### 同次关联回归夹具

在仓库根另跑 `node --test tools/odin3-decky-preview/p02b05-trace.test.mjs`。这是纯离线合成夹具；只有同 ID 重用测试接到真实 `requests.js` 的内存发送器，没有观测真实插件页面，也没有写入产品日志。

脱敏取证使用同一现场尝试内的四个观测：请求、Loader 回包、渲染器接收结果、该次回复结算后的页面帧。每条带同一 `view` 代际和 `id` 的匿名序号、方法以及严格递增的 `seq`；不可把不同视图的相同数字 ID、其他方法或回复前的帧拼在一起。请求只记录无参/其他；回包只记录成功、失败、超时及布尔真/假、字段缺失、类型不符、非对象，没看到就留空。帧只记录 `device` 是否存在、`hasDeviceConfig` 及刷新率行是否可见，不能从回包推算；任一观测缺失或视图变化都不补标。

两侧成功但支持位不同才查回包链；两侧均为 true 且本地状态门没开，先查原装页面状态，不怪转发；本地门也开启但仍无行，再查渲染/焦点。通用横幅、另一请求或旧视图都不是证据，行出现也不等于验收：仍需同视图打开并取消 `PanelCalibrationModal`，确认 0 写入。


### 重放 qa-dsh41 的原装刷新率门控（不加载插件）

```powershell
node tools/odin3-decky-preview/p02b05-native-gate.mjs D:\Aurora-Tools\qa-evidence\qa-dsh41\01b-plugin-ui-insights.txt
```

Node.js 20+。输入只认 qa-dsh41 `SHA256SUMS.txt` 登记的原字节，拒绝替换件；不复制插件源码进仓。只在无外部能力的 VM 执行已审的现场 `dist/index.js:6845–6849` 原装 `PanelCalibration` 及 `:7117` 原装设置 `return` 中的子回调。JS 使用产品 `requests.js`；Rust 只按源码核对成功回包包络，未编译执行。原档无完整模块、`ConfigSection` 内部或异步设置状态，VM 把 `loaded`、传给子回调的对象独立指定，不模拟点击、React、焦点、可见帧或设备状态。

本分支 `loader/standard.rs` 的 Loader 通用结果拆包及 `host/runtime.rs` 的通用回包不删改顶层 `panelCalibrationSupported`；Armada 特殊投影只针对 `get_initial_config`。合成 true 会让原装子回调构建 `display.label`，false（包括本仓预览假设备值）、缺失、嵌套 true、0 都不构建；错误和超时无成功设备对象。原装用 JS 真值判断，错误类型字符串 `"false"` 反而会构建，不能当布尔证据。显式 `loaded=false` 和非对象分支不调用子回调，不能从成功 RPC 推导页面已加载。

qa-dsh41 只归档了行不可见、独立命令的 `supported=true` 和插件源码读取；`get_device_config` 的同次结果缺失。插件 `get_device_config` 通过 `build_device_config`，捕获的 `panel_calibration` 失败路径可退回 false，独立读数不能排除这条路径。宿主降级提示也不能替代设备回包证据。**P02b.05 仍 BLOCKED，无产品补丁。** 下次授权 QA 固定同一构建/插件、后端进程和同一视图代际：自然触发无参读取，记录匿名 ID/顺序、Loader 与渲染器分类（仅 true/false/缺失/错型/失败/超时）、回包后的 `device` 存在及 `hasDeviceConfig` 与行结果。Loader false 再查该次 helper 退出/支持类别；两侧 true 则查原装状态交接及实际行。不要记录原回包、直调 RPC、强造条目或点保存。
