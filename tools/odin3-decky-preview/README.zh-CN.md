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

Node.js 20+。输入只认 qa-dsh41 `SHA256SUMS.txt` 登记的原字节，拒绝替换件；不复制插件源码进仓。只在无外部能力的 VM 执行已审的现场 `dist/index.js:6845–6849` 原装 `PanelCalibration` 及 `:7117` 原装设置 `return` 中的子回调。JS 使用产品 `requests.js`；Rust 只按源码核对成功回包包络，未编译执行。原档无完整模块、`ConfigSection` 内部或异步设置状态，VM 把 `loaded`、传给子回调的对象独立指定，只验证原装行 onClick 的纯内存分派及归档 cancel 回调，不模拟真正的 React、焦点、可见帧或设备状态。

本分支 `loader/standard.rs` 的 Loader 通用结果拆包及 `host/runtime.rs` 的通用回包不删改顶层 `panelCalibrationSupported`；Armada 特殊投影只针对 `get_initial_config`。合成 true 会让原装子回调构建 `display.label`，false（包括本仓预览假设备值）、缺失、嵌套 true、0 都不构建；错误和超时无成功设备对象。原装用 JS 真值判断，错误类型字符串 `"false"` 反而会构建，不能当布尔证据。显式 `loaded=false` 和非对象分支不调用子回调，不能从成功 RPC 推导页面已加载。

qa-dsh41 只归档了行不可见、独立命令的 `supported=true` 和插件源码读取；`get_device_config` 的同次结果缺失。插件 `get_device_config` 通过 `build_device_config`，捕获的 `panel_calibration` 失败路径可退回 false，独立读数不能排除这条路径。宿主降级提示也不能替代设备回包证据。**P02b.05 仍 BLOCKED，缺行的现场原因未归因。** 下次授权 QA 固定同一构建/插件、后端进程和同一视图代际：自然触发无参读取，记录匿名 ID/顺序、Loader 与渲染器分类（仅 true/false/缺失/错型/失败/超时）、回包后的 `device` 存在及 `hasDeviceConfig` 与行结果。Loader false 再查该次 helper 退出/支持类别；两侧 true 则查原装状态交接及实际行。不要记录原回包、直调 RPC、强造条目或点保存。

本分支新增窄回包适配：仅经原生文档桥和已验证 Loader 会话的 Armada Control 0.1.0/API 1，原装自身无参 get_device_config（位置参数或旧式空对象）成功结果的顶层错型支持位被忽略。布尔真/假、缺失、嵌套对象和其余字段照传，失败、跨视图、权限及设置行为不变。默认关闭的 QA trace 仍记录适配前的接收分类；重放分别检查原始及适配后 JSX，不生成设备支持。它阻止错型假阳性，不能把同次回包缺失/false 修成 true。

### 授权实机 QA：原装行 → 弹窗 → 两档分别取消与恢复

此流程未执行，不把离线 `modalRouted`、模拟 restore 或 QA 高亮当作验收。归档 replay 在同次布尔 true + loaded + device 对象时调用原装行的 onClick，只记录路由到 Modal 占位符；另在纯内存复用归档 cancel 回调验证等待未完成动作、重复取消、无改动零写与 60/120 单项恢复；恢复失败即使弹窗关闭也不算还原。均无实际 React、Loader 或设备。

1. 首轮获准后只读。固定 Aurora/host/原装插件及后端代次，准备串行、可恢复的本地 QA 会话；记录 DSI-1 的当前/枚举模式和测量 attr/Hz，`panel_refresh.json`、`panel.conf`、panel defaults 的存在性/字节哈希，以及两档 live/saved/default 原值。live 与 saved 必须分别记，旧档 live 120、saved baseline 60；恢复方案若不能分别核对两者，停止有写阶段。
2. Home → QAM → Decky → Armada Control → 设置，以实际焦点/新帧读到原装「刷新率」行。记录同代次同 ID 的自然 `get_device_config` 无参请求、Loader 与 renderer 分类、`device`/`hasDeviceConfig` 及结算后画面。缺失、错误、过期/错型或任一侧不为 boolean true，不点击、不造行；generic banner 独立记录。只在同次两侧 true、状态已加载且行实际出现时继续。
3. 从该行按确认，取 Modal 标题、稳定测量帧及其当前 `frame_len_60` 或 `frame_len_120`/Hz，按原装「取消」退出；不点 OK、自动校准、重置或保存。退出后检查本次无 set/save、两档 live 值与快照一致、持久化存在性/哈希不变；关闭本身不是恢复证据。以同样路径单独复跑一个已获准游戏的 QAM，不能混用不同 view 的 id/帧。
4. Modal 读取的是当前档，并非 60/120 选择器。要覆盖两档，另获准后在独占可回滚会话用现有受支持显示 UI 切换（不要用 RPC、sysfs、猜模式或把原生行代替 Decky 行）。第二档必须有 DSI-1 live 复读和匹配 `frame_len_*`/Hz，不认只改 saved 值。每档各自完成上一步，退回原始 live/持久值；90Hz 未枚举则 N/A。游戏占有模式或 live readback 不符即停，不发补偿切换。
5. 若需证明可逆临时微调，须独立批准、保存原值且已预检恢复方案后，只在一档单独运行原装 Modal 的已审预览动作；待其结束、独立读到变化，再走 Cancel，观察仅必要还原动作、无 save。回读两档 live、原模式、持久文件字节及服务会话；任何告警、失焦/断线、快照缺失或不相等均 BLOCKED，不反复点、不宣称恢复。

下一步修复按证据分流：两边都 false 时查同次插件 helper 的真实退出/分类；只有边界间首次出现不一致才修桥；均 true 且状态门开启但无行才修原装布局/焦点。归档已证原装 JS 真值门接受错型 truthy；若正式插件源码可用，可窄改为仅 `device.panelCalibrationSupported === true`（内层同样），并验证后端真实布尔来源，这不能修复本次尚未归因的缺行。不改通用 host/default 权限或生产 SSoT；当前仍 BLOCKED。


### 离线验证弹窗取当前档与取消读回边界

上面的归档命令同时运行 6 个弹窗场景：布尔门控保留原装行，不在宿主造行。重放原装 mount 中的 status/rate 并发读取、等待双回包、活动值/Hz 投影以及 Cancel 回调；60 与 120 是独立合成的当前模式，不是该 Modal 发出切换。无 rate、rate 失败或 status 失败不启用调节。所有调用记录均是 VM 内存替身，不触发真实 RPC、Sway 或 DSI-1。

归档原装 Cancel 有一个与缺行不同的风险：取消阶段 status 失败时，回调把未知 live 当成不同，即使没有调节也会试图写回打开时的两档值，然后关闭。离线反例明确报告两次模拟写，不算零写或还原。实机 QA 若任何取消读回失败，不得凭关窗继续其他档；应先由原装插件维护方修复未知状态与非本次改动的区分，再回归无改动零写和授权临时变化后的可验证恢复。仅在实际同次门为真且获得有效双读回后，使用独立获准的显示 UI 切档并重新进原装行核验，不能从独立 status=true、模拟测量或弹窗关闭推断 PASS。

原装 Cancel 的归档反例仍会提出两档恢复；Aurora 的原生文档桥补了一道仅收紧的拦截，仅限既有 Armada Control 0.1.0/API 1 窄门内的 set_panel。最近一次串行、同队列无参 get_panel_calibration 必须成功返回 supported=true 和两档有效 live 整数，恢复目标必须是已知且变化的档位，每档最多派发一次。不完整、拒绝、超时、并发或过期的旧回包不准写；原装回调会收到拒绝，关窗并不代表成功恢复。本改动不新增硬件读写、不合成刷新率行，不更改其他插件或宿主权限。现有 Node 队列回归与归档离线见证均非实机 PASS。

### P02b.05 默认关闭的生产取证候选

仅在另行授权的 QA 构建（Rust 与 Web host 同一版本）使用：沿用有效的 AURORA_QA_STATE_FILE，由 QA 进程启动环境设置 AURORA_QA_ARMADA_DEVICE_TRACE=1，保留本次进程的 aurora::qa::p02b05 INFO 日志。默认关；仅真实 Loader 会话中的 Armada Control 0.1.0/API 1 自身 get_device_config。通过原装设置页自然读取，不变更 strict、授权或版本，不调用 RPC、不点保存。结束后撤掉本次环境开关。未部署或运行实机。

只比较同一进程、view、gen、id 下严格递增的 seq：request 分类仅无参/其他及旧调用形态；loader 是宿主拿到的 Session 结果分类（失败/超时不证明后端实际回包）；renderer 是正常队列接受并结算该 ID 时的脱敏分类。两侧成功结果分别区分顶层布尔真/假、缺失、错型、非对象；不会存储原始参数、结果、错误文字或账号。每视图最多 16 个，视图/上下文变更、重复/不相关回执不能拼接。取证不参与授权、路由、超时或 UI 控件决策。

按同一视图、结算之后的新帧独立核查刷新率行；若原装插件内部 device 或 hasDeviceConfig 未观测，仍记未知，不能由结算分类推导。缺阶段、无调用、异常、复用进程 PID 或超出视图上限均不足以归因。双方 false 回查同次插件 helper；Loader 成功分类与 renderer 不同回查桥；双方 true 但无行，仍需同次 UI 状态。P02b.05 保持 BLOCKED。

当 native Loader 的已加载版本一致、状态 Loaded、既有窄门成立时，同一 QA 开关额外启用 host-owned UI 观察；开关关闭或身份不足时不包装 JSX。仅在同一 exact own 无参请求 Loader 与 renderer 均 true 后，记录审阅过的 ConfigSection loaded-true/false/other、PanelCalibration supported 类、ButtonRow 构造及 zh-CN「刷新率」/未翻译键的 DFL Field 布局存在正证。不调用组件、children 或 onClick，不更改 props、回复、门控和按钮，不抄出 DOM 文本、配置、账号。事件只含固定类、数字 view/generation/id/seq；切页、隐藏、竞争、超限和旧代拒绝借证。没有事件不能证明缺行；row-layout-observed 只是 WebView 布局正证，不是物理屏截图、模式切换或 PASS。

在仓库根可离线检查上述真实日志格式，不连接 Loader 或设备：

```powershell
node tools/odin3-decky-preview/p02b05-trace-log.mjs <单进程日志> <view> <gen> <id> [独立帧观测.json]
node --test tools/odin3-decky-preview/p02b05-trace-log.test.mjs packaging/odin3/decky/armada-panel-trace.test.mjs
```

使用单个进程的无色 aurora.log 文件，必须涵盖该视图从 seq=1 开始的完整前缀；不要拼接不同 PID 或重启前后的日志。当前 Rust 日志字段 generation=（旧归档 gen=），解析均兼容但同一 view 不得混用；查询 JSON 键仍为 gen。脚本只输出该请求的脱敏分类，拒绝缺序、重复、错代及未知结构。可选帧记录使用 {view,gen,id,afterSeq,device,hasDeviceConfig,row}；afterSeq 是独立采集帧之前同视图实际已观察到的最新日志序号，不能照抄目标回包序号补造。设备对象、配置加载门与界面刷新率行须独立观测，未知填 null；并发或更新的配置请求使帧归属不明。row-observed 仅是缺行排查的一项证据，不表明模式切换、Cancel 或 P02b.05 整体验收通过。

### W52AD 首个实证分叉（离线）

`finding` 保留原类别；`nextCheck` 只给出固定的下一检查类别，不识别实机根因、不自动执行。两端同次布尔 false 才建议 `verify-same-call-helper`，区分确实不支持与 helper 执行或返回形态异常；QA41 独立 helper 的 `supported=true` 不是同一回包。双缺失、错型或非对象先核对 getter 返回形态；两端确实观察到不同类别才报回复分歧。缺观察、失败和超时仍分别保留，先核自然请求和该阶段回执，不猜硬件或授权。

双 true 时，仅有 WebView 行构造或布局提示仍需独立同视图帧。可归属帧明确无设备对象或未加载，才检查原装 ConfigSection 状态；已有对象、已加载但无行，才检查原装条件渲染、布局或焦点。旧帧、未知状态及相互矛盾的帧不做归因。上述均为下一次已授权只读 QA 的指导，不是验收 PASS；本脚本不直调 RPC、不执行 setter。

### W52AF 连续只读链离线回归

上面的 QA41 同一哈希归档重放现在额外输出 `linkedReadOnly`：合成无参 `get_device_config` 回执经同一个产品 `requests.js` 队列回执，原装 ConfigSection 子回调建行、原装 onClick 交给 Modal，再从归档 Modal 的首个 effect 和原装 getter wrapper 发出两个无参读取 `get_panel_calibration` / `get_panel_rate`；仅合成响应序列过桥，两个读取必须均结算后才观察 60/120 当前 attr/Hz 显示。60 与 120 是不同独立夹具，不执行模式切换；错 ID、旧队列、布尔门关闭、缺失/错型、未加载、失败/无 rate 均有负例。本节连续链回归不调用 Cancel/校准/步进/保存，不发送写请求。VM 无实机、React 布局、真实 Loader 回执；缺行根因及 P02b.05 仍 BLOCKED。同一进程的现场自然读取及 UI 证据仍须由获准的独立 QA 采集。

### W52AG 原生 Host 前置拒绝的取证区分

原生 opt-in 诊断现对已登记的同视图/同代次 `get_device_config`，在既有 Host 提前拒绝分支记录固定类别：`stage=host` 的 `queue-capacity`、`access-denied`、`prior-denial`、`review-unavailable`（以及原有 `error`）。这只是已经发生的本地结果，不代表 Loader 曾执行，不能推断设备不支持。未覆盖的失败或缺失回执保持未观察；旧代次、重复本地拒绝及错误后的成功提示不能组成正证。脚本的 `finding=host-error` 与 `nextCheck=verify-host-outcome` 兼容原版，`host` 字段提供实际类别；不记录原始错误字符串/参数。没有改变权限、review、RPC、setter 或产品行为，默认关闭。同次现场回执仍需另行采集，P02b.05 维持 BLOCKED。

### W52AH 16 次取证上限后的独立帧

原生 `ArmadaQaTrace::request` 同 view 最多登记 16 个 getter；第 17 个及以后会撤销 UI witness 却不增加日志序号。因此到第 16 次 request 后，哪怕独立帧的 view/generation/id/afterSeq 与最后已录回执一致，也无法证明其间没有未登记的新调用。离线解析返回 `ui-frame-not-linked` / `observe-fresh-view-before-trace-cap`；应由获准 QA 从新视图完整采集（不提高采样上限、不直调 RPC）。此前已录的同次 loader/renderer 分类仍是历史证据；上限前正确关联的独立帧和历史 WebView 正向提示口径不变。不能把已达到上限后的缺行/布局提示当现场根因。P02b.05 仍 BLOCKED。

### W52AI 诊断发送失败的隔离

原装 getter 的 renderer request 在发送抛错后仍按原行为拒绝，不重发，也不能断言 Loader 从未执行；现在对应 QA observer 同样结束该本地尝试。若固定分类 warning 向 native 发送抛错，本地 UI probe 也以错误结束该尝试，不能为未报告的回执生成正向提示，且不污染随后另一次自然 getter 的本地 probe。原错误、下一请求序号、原始成功回包、限额和权限不变；若 native 仍缺旧回执，它应继续保守拒绝重叠证据，需从新视图采集。仍必须有 native 同次成功回执才能接纳 UI 诊断，不从发送错误推断设备支持。部署前须依现有锁定构建流程重建同版本 host.js，本轮未构建完整 bundle。Node 隔离回归复现旧的 pending 残留及 warning 抛错，未发生真实设备/Loader 请求；实机 P02b.05 仍 BLOCKED。
