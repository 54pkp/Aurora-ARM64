# 在 Aurora 中运行 Decky 原装插件界面

从快捷菜单选择 Decky，刷新本机插件列表，打开一个已启用的插件。列表对照已安装的清单和 Loader 的当前回报。只有名称、版本、API 和启用状态一致的项目才会启动前端。页面沿用安装目录里的原版代码和资源。布局、标签页和操作流程由插件提供，共用控件、导航焦点和文字输入由 Aurora 适配。

## 运行边界

1. [Rust 清单](../apps/desktop/src/bigpicture/quick_access/decky/inventory.rs)与[源文件读取](../apps/desktop/src/bigpicture/quick_access/decky/bundle.rs)检查类型、路径、大小、唯一性和同次读取的一致性。首次读取摘要无法证明安装来源。只应安装自己信任的插件。
2. [原装入口](../packaging/odin3/decky/host.jsx)以浏览器 ES 模块方式载入 `dist/index.js`，使用 React、DFL 和 Decky API 连接约定。插件可以注册内容、事件、提示和内部路由。兼容范围见[界面审计](odin3-decky-compat.zh-CN.md)与[系统接口](../packaging/odin3/decky/services/README.md)。此版本只处理自包含的模块入口，独立静态资源、分包导入和任意页面注入仍有限制。
3. [渲染器](../apps/desktop/src/bigpicture/quick_access/decky/renderer.rs)与[虚拟屏](../packaging/odin3/decky/start-host)为当前打开的页面建立独立子进程。依赖系统的 Bubblewrap、GTK 4 Broadway、WebKitGTK 6.0、Python 3 GI 和 D-Bus 工具。进程内无真实桌面总线、手柄、显卡、网络、用户目录或登录密钥。插件自身的已安装 Python 后端仍由外部 Decky Loader 管理。此隔离范围仅覆盖新开的前端。
4. [Rust 宿主](../apps/desktop/src/bigpicture/quick_access/decky/host.rs)接收因内容变化产生的 PNG 帧，在 Aurora 界面内绘制。WebKit 不参与游戏画面合成。关闭或换页时撤销该页面的请求，释放订阅和子进程。每次重新打开页面都使用新的临时存储。持久化 localStorage 和常驻插件钩子未实现。
5. [后端连接](../apps/desktop/src/bigpicture/quick_access/decky/loader/standard.rs)由 Rust 管理。协议参考 [Decky Loader 3.3.1 前端](https://github.com/SteamDeckHomebrew/decky-loader/blob/v3.3.1/frontend/src/plugin-loader.tsx)及[消息路由](https://github.com/SteamDeckHomebrew/decky-loader/blob/v3.3.1/backend/decky_loader/wsrouter.py)。仅允许当前插件自己的方法和位置参数，凭据、原生确认和隔离测试开关均不由插件指定。经核实的读取才可自动发出。可能改变状态的请求需要核对具体方法和参数，取消、过期或断线不会重试。Odin3 NPU Power 0.1.1 只允许无参数的 `get_npu_status`，写入继续禁用。
6. [游戏上下文](../apps/desktop/src/bigpicture/quick_access/decky/context.rs)仅共享可见的库项目与可信导入记录。登录身份、游戏路径和非空启动命令不进入页面。输入框与[手柄拼音](archive/odin3-web-input.zh-CN.md)之间用按页面递增的请求号绑定。密码等受保护字段不接入此通道。

## 2026-12-15 掌机隔离测试

Odin 3 在原有前台会话保持运行的情况下使用临时虚拟屏。每个插件都读取其本机原始入口并对照摘要。每个入口启动一个新进程，使用演示游戏和完全隔离的合成回复，严格匹配方法、参数及类型。未向真实后端下发请求。

| 验证范围 | 观察值 |
| --- | --- |
| 9 个原装入口 | 挂载 9/9，全部收到可见帧，均正常退出 |
| 590 × 694 画面的首帧 | 384 至 456 毫秒，中位数 402 毫秒。每个插件一次，包含进程启动和虚拟屏准备。不能用于推断游戏帧时间 |
| 请求与按键 | 32 次插件调用、4 次系统接口请求均匹配隔离样本，共 49 帧 |
| 原版 LSFG 与 Armada Control | 可切换补帧、超分和帧数优化等原有标签，原版搜索字段收到中文回执。Turnip 依赖跨插件操作，尚未开放 |
| Wine Cellar | Manage 与 About 可打开，工具列表依赖独立的本地连接。连接被隔离时通知不可用，不能安装或移除工具 |
| Vela | 提供演示分辨率和演示参数后离开加载页。实际会话的逐游戏分辨率、启动参数和图形状态需分别验证 |
| Rust 与 WebKit | 文件/清单 13 项，渲染进程 9 项，另以合成模块跑一次完整 WebKit 进程链。检查了满队列退出、异常帧、取消回收与正常返回 |

这轮验证覆盖原版前端和虚拟输入。宿主正式包、真实 Loader 连通性、真实设置读回、跨插件依赖、快捷菜单打开和关闭时的游戏焦点、页面持续功耗均须另行验收。原版文字与翻译由各插件保留，Aurora 提供的中文界面不自动翻译第三方内容。详见[整体验收表](odin3-game-mode.zh-CN.md)。

## 整包与合成器联调

2026-12-15 使用 [`c7f3bb3` ARM64 产物](https://github.com/54pkp/Aurora-ARM64/actions/runs/49445902296)和掌机临时运行库，在 Odin 3 的 120 Hz 虚拟屏上重复验证。通过 [`odin3-scanout-test.py`](../tools/odin3-scanout-test.py) 的 `--rehearse --decky --hz 120` 打开快捷菜单和一个新的 ESM 测试插件，确认按键改变插件画面，然后返回、关闭。测试插件未写入 Aurora 的插件名单，使用真实 WebKit 渲染进程和合成游戏数据。每套配置五轮，共 20 轮通过。

| 配置 | 系统菜单 | Decky 页 | 插件打开 | 插件操作 | 返回 | 关闭 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| KWin Wayland | 34.65 | 16.41 | 391.38 | 46.23 | 15.97 | 219.44 |
| Sway Vulkan，旋转实验版 | 29.43 | 2.36 | 399.05 | 53.80 | 22.53 | 219.64 |
| Sway GLES，发行版 | 29.46 | 2.26 | 412.70 | 55.63 | 22.84 | 221.56 |
| Jay，虚拟输出实验版 | 92.36 | 29.39 | 470.34 | 84.30 | 56.81 | 222.14 |

单位为毫秒，各步骤取中位数。包含测试进程、轮询和界面动画开销。插件首次打开包含新建 WebKit 实例。结果只用来检查交互链和定位等待时间，不能由此推断实体屏输入延迟、游戏帧率或待机功耗。

另用 [Vulkan 测试工具](../tools/odin3-layer-test.py)在 60 Hz 虚拟输出上分别运行发行版 Sway Vulkan 和全屏 KWin，各用 480 帧 `vkcube`，同时配置 LSFG 和 SGSR。两次均能呼出原生菜单、操作测试插件并把焦点归还测试窗口。受测进程在菜单前后均为 36 个文件描述符、0 个子进程。两轮仅覆盖短时资源归还和交互，未核实生成帧比例、自动 HDR 与同帧直出。

以上测试不读取真实账号，不向任何已安装插件写入设置。原装插件入口、测试插件与游戏后端按不同场景验收。需要继续检查真实 Loader 的订阅、跨插件依赖、真实游戏的手柄交接和长时间资源占用。

## 请求超时与页面关闭

在[独立回归工程](../tools/odin3-decky-host-check/README.zh-CN.md)中，真实的 Rust 会话、WebKit 页面和 Python 桥接只连接进程内模拟 Loader。2026-12-15 在 Odin 3 上跑 6 轮，每轮 5 个场景，30/30 通过。首次装配使用的独立测试包 SHA-256 为 `429d0b23e0032f59d0b63848df4a87241dc4c740e2c7107df4af62f30c66bd84`。

| 场景 | 每轮观察 |
| --- | --- |
| 关页后再同意 | 页面回收，后端业务调用 0 次 |
| 重开后拒绝一次、批准一次，再回放相同的决定 | 仅 1 次业务调用，6 个汉字可分辨，返回事件可达 |
| 用相同编号改变方法参数或改为系统服务请求 | 两个场景分别中止，业务调用均为 0 |
| 提前触发真实 JS 超时回调后补发同意 | 原生界面收到撤销，业务调用 0 次，仍能返回 |

同一页最多同时排队 16 次确认。第一条可等待 17 秒，每多排一条给后续请求留出 5 秒，单条从进入队列起最多 92 秒。Loader 操作另限 10 秒。单次同意只对应当前页面、方法和完整参数。确认超时或关页会撤销尚未提交的请求。已经送达真实后端的操作无法保证撤销，需先核对结果，宿主不会重试。这里提前调用了计时回调，未以自然等待时间做误差测量。真实插件设置、手柄授权操作和跨游戏事件仍需另测。

## P09b.07：插件自更新桥保持关闭

Loader 3.3.1 的安装提示广播只有名称、版本、请求 ID、哈希和操作类型；不含原始 begin RPC 的 ID、可信请求方或包来源。同一认证连接与五项相符都不能证明归属。因此插件侧通用桥不创建安装请求，也不转发确认、取消或关闭时的清理；接到广播直接丢弃。严格和默认模式均拒绝，原生管理页的独立阶段操作不变。没有建立安装审批计时器，也没有安装或取消成功收据。P09b.07 仍是 FAIL/NO-GO。

重开前须有 Loader 端的归属/归因证据和明确包来源。只使用从接收请求起算、至多现行 JS 服务 30 秒的同一端到端截止点，不为原生对话另起窗口；发包前在同一撤销边界检查并原子消耗当前视图、账号、会话代次与单次批准。失焦、关页、换账号、过期或重复均不提交。匹配的 null 回包只表明 RPC 应答，不能证明安装成功；确认必须另验包身份与实际运行版本/健康，取消必须用已证归属的请求及其匹配结果，结果未知时不重试、不报成功。

前端 allowlist 源码变更需按已锁依赖重建 `dist/host.js` 和 `dist/NOTICE`。旧前端仍受原生禁发门限制。需要生产 ARM64 构建、真实 WebKit 隔离负例和已审批 QA，不以静态检查替代。

### P09b.07 隔离取证（无安装）

- 被动真实提示：只在已审批 QA 的 Vela 0.25.1 API 1、已加载版本一致、已登录原生会话，且现有 QA state 与 AURORA_QA_P09B07_PROMPT_TRACE=1 同时提供时开启。只观察该实际 Session 收到的广播；不得为取证触发任何安装请求。日志 target aurora::qa::p09b07 的 passive_prompt 采用 armed / prompt_discarded / retired、同一进程原 view/generation 和连续 seq；每 Session 一次 arm，退役原子消费且不可重开，最多累计 32 条；five_field_shape 仅类型形状，during_rpc 仅当时存在任意 RPC，均非 begin/owner 证明。无原始 ID/名称/哈希/包路径/账号；未开 trace、没看到广播、达到上限或退页时未读到日志均不得推断无提示。上下文切换或锁屏撤销，须新开同版本会话重采。gate_open、ownership_proven 始终 false。
- B 回执工装：测试构建选中 p09b07_fixture_one_native_b_has_one_matching_cancel_receipt（精确测试名，预建受信测试二进制先 --list 核对）。测试仅在内存创建假 prompt/peer，调用真实 Panel::input_with_collection_surface 的 Press::B 分支，记录一次原始假 ID Cancel 消息 + 同 RPC ID null 回执，拒绝无模态 B、teardown、错 view/代次/ID、重复；没有安装/确认接口与真实 Loader 连接。它不是实机手柄或 WebKit 全链测试。
- 在独立无外网、无设备/账号的测试环境运行受信预建二进制的上述精确测试 --exact --nocapture；保存 stdout 与 exit=0。将 stdout 导入只读 checker: python -B tools/odin3_p09b07_fixture_receipt.py < fixture-stdout.txt 。checker 只验记录一致性且 source_verified=false，不能独立验证其来源；不产产品 PASS。本地不具备编译许可时仅可运行 python -B tools/test_odin3_p09b07_fixture_receipt.py（纯合成 checker 测试）。
- 另运行现有 unowned_install_prompt_has_no_decision_or_completion_in_either_consent_mode 和 install_prompt_observer_is_opt_in_capped_and_retires_with_its_ring 测试，分别验同 wire 观察、前置拒绝、cap/retire。只有真实可信 begin/owner、同会话原始请求回执及独立产品证据经审核才可能重新设计接线；任何情况下本工装都不解封生产 gate，不把 B 退页或 fixture null 当成实装取消。

- AG 封板：native observer 退役时只记录最后已采样计数及 tail_unassigned（未归属的尾部数量）；换上下文/锁屏/错误/退出不把新旧代次混合。断开或丢日志令 tail_known=false 或无 terminal，不代表零提示。只在另行授权的真实 QA 中保留独立收集的、同一原生进程无 ANSI 原始文件日志（核对来源、进程/构建 SHA 与完整原始日志摘要留存，勿用 renderer stdout、手工补行或多进程拼接）。只读判定命令：python -B tools/odin3_p09b07_passive_trace.py --view <原生view> --generation <原生generation> < native-log.txt 。工具只承认严格 target/字段/连续生命周期的结构一致性，缺失、重复、回放、跨代次、异常计数均拒绝；即使 rc0 仍 source_verified=false、ownership_proven=false、product=NO-GO，不能从可复制的日志文本证明来源、归属或无安装。不得为复现提示创建真实 begin，也不运行真实取消。
- 封板条件：Loader 3.3.1 的广播没有可信 begin/owner 或独占生产者协议，现有主机代码不能创造这些证据。以后无独立 Loader 协议/执行者归属证明与已审核包来源时，不再派本路线生产接线，不把合成/被动结构记录升级为产品 PASS。

## 通用管理页

独立游戏模式下，在快捷菜单的 Decky 页选择“管理插件”。插件本身继续使用各自的原装界面。Aurora 从当前 Loader 获取版本、列表、隐藏和禁用项、字母排序与用户顺序。主列表仅显示可见项，管理页保留隐藏项。若暂时无法访问 Loader，仅有本地文件的条目不代表已加载。

- 支持上下移动、字母排序、显示、隐藏、启用、禁用和重载。确认针对本次操作和当前目标，默认焦点在取消。离开、失焦或超过 30 秒后需要重新选择。插件网页不能发起管理操作。
- 写入前重新核对版本与状态，敏感操作检查原始插件信息。已验证适配的写入协议限 Loader 3.3.1。NPU Power 不开放启停和重载，列表顺序与显隐只修改 Loader 的显示偏好。
- 启停后以 Loader 确认和回读为准。重载入队不等于插件初始化成功。结果不确定时需要手动刷新，宿主不会重发。管理过程与原装前端共用一个独占连接名额。
- 当前为开发功能，部分验证仅使用模拟通信与临时清单。真实管理操作尚未上机验收；D04.11 隔离阶段链工装见下条，不改变 FAIL/NO-GO。
- Wave 54 的 D04.11 隔离阶段链工装只到 ZIP→阶段预览→确认→提交→收集与磁盘补偿；不覆盖真实管理页的选中/取消/确认路由，也不证明真实 Loader 后端恢复；D04.11 仍 FAIL/NO-GO，详见 [Wave 54 记录](odin3-game-mode.zh-CN.md)。

## 授权失效与焦点

`950ada7` 的 ARM64 测试覆盖单个请求恰好到期、排队请求按自己的期限处理、取消后不可复用。首条默认 17 秒，后续请求依排队情况递增，每项不超过 92 秒。界面确认与 Loader 回复是两次独立判断。

`3ae5a93` 补上了窗口失焦但没有重绘时仍保留确认页的问题。账号、目标或焦点发生变化后，丢弃未提交的确认和旧输入，返回列表时不让同一批按键触发下一项。已经交给 Loader 的操作若中断，结果仍需回读，不会自动重放。普通手柄导航无需额外的键盘 Enter 事件。离线用例通过，正式手柄与真实 Loader 尚待实测。

## 2026-12-17 内屏补测（c009c82）

**D03、D04、P08、P09a**　Loader 3.3.1 原装面板从首页和游戏详情得到不同上下文。Vela 详情正确请求 70300，单次许可后可见模型，刷新又显示 Not approved。Tech Collections 0.1.3 显示与隐藏可还原，预览因账号上下文为空受阻。下移、重载、禁用均默认取消，取消后设置摘要未变。后续将轮询续权、撤销和账户隔离分开复测。 详见[测试记录与待复测清单](odin3-game-mode.zh-CN.md#待测清单与执行顺序)。
