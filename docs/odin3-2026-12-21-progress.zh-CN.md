# Odin 3 / Aurora：2026-12-21 进展

截至 **2026-12-21 17:42（北京时间）**。本页记录 12 月 21 日的离线 gap 场景 mock、桥接 P0/P1/P2、CI/部署与掌机 QA 累积。

**本页不改 1:1 验收计数。** 当天没有新的「官方参考图 × 奥丁 3 实拍」overlay 对，27 项正式仍为 已完成 0 / 待测 20 / 未完成 1 / 疑似 6；自动生成的[小功能台账](odin3-features.zh-CN.md)（611/842）与[场景清单](odin3-game-mode.zh-CN.md)（56/118）也未变。数字以本地证据目录 `target/odin-dev/r5-logs/takeover-20261220/`（下称 **T**，gitignored，本地证据不入库）为准；本页只写 T 内文件名，不链接 T 内文件。

## 一览

| 方向 | 截至 17:42 的状态 | 关键证据（T 内） |
| --- | --- | --- |
| 537 gap 场景 mock（W170 冻结 broad non-art，2% 线） | **535/537**；余 gap16-20、gap16-21 | `w170-artblock-final.md`、`w181-artblock-gap16-17.md`、`w182-verify-gap16-17.md`、`w183-artblock-gap16-22.md`、`w184-verify-gap16-22.md`、`w185-artblock-gap16-*.md`、`w186-artblock-gap16-21.md` |
| 桥接 P0（W177 四补丁） | 已合 main `bf373a54`；CI success；已部署 QA 候选 | `w181-bridge-merge-review.md`；CI run 50765212475 |
| 桥接 P1（六补丁） | 合并候选已出；**独立审计不建议发布**；未合 main | `w183-p1-merge-review.md`、`w183-p1-review.md` |
| 桥接 P2（四补丁） | 仅候选；未合 main | `w183-p2-controller.md`、`w183-p2-r5.md`、`w183-p2-guide-calib.md`、`w183-p2-misc.md` |
| 掌机 QA W1–W5 | 244 有效 / 31 NA / 3 invalid / 259 未拍；**0 个 Aurora UI 的 gap 过 2%** | `w163-qa-w1-pilot.md`、`w164-qa-w2a.md`、`w165-qa-w2b.md`、`w175-qa-w3b.md`、`w181-qa-w4.md`、`w182-qa-w5.md`、`qa-bc-bridge-ledger.md` |

## 1. 537 gap 场景 mock：535/537

### 口径（今天沿用的冻结规则）

- **对象**：537 项离线 gap 场景 mock（1920×1080）对同帧官方参考图逐像素比较；**W170 冻结 broad non-art 口径**：不计纯美术/素材内部与隐私区域（头像、电池、时钟），只计剩余 UI 板块；保留区域、几何、分母与 **2% 通过线**全部冻结，容差为 RGB 任一通道绝对差 >16，原位不位移。
- **gap16 四个分母**：gap16-17 = 599,278；gap16-20 = 876,042；gap16-21 = 818,642；gap16-22 = 636,744（2% 上限分别为 11,985 / 17,520 / 16,372 / 12,734 像素）。其余 533 项未在今日重算新分母，沿用 W170/W171 结果。
- **边界**：537 = 535 张官方全帧 + 1 张派生裁片（`g-lib-cover-date-crop`）+ 1 张 Aurora 对照（`a-aurora-library-a0`）；这是一份混合复刻清单，不是 537 张官方 Steam 实机逐张验收。分数是同一参考帧上的离线 in-sample 校准（Windows 出图），不是留出验证、实时 Aurora 或掌机实体结果；W182/W184 的独立复核只复现冻结分数，不是盲测。

### 总数变化

- W170（13:44）：**532/537** = 529 项继承 + gap8 39–41 新过；仍余 5 项（gap16-17/20/21/22 与 a-aurora-library-a0）。
- W171（13:50）：a-aurora-library-a0 broad 16,206/814,281 = **1.9902%** PASS → **533/537**。
- W181（16:55）：gap16-17 PASS → 534；W183（16:55）：gap16-22 PASS → **535/537**。截至 17:42 仍差 2 张。

### gap16 分数表（px / 分母；2% 线）

| 帧 | W180 基线（今日午后） | 今日最佳（截至 17:42） | 2% 上限 | 状态 / 复核 |
| --- | ---: | ---: | ---: | --- |
| gap16-17 | 14,893/599,278 = 2.4852% | **10,888/599,278 = 1.8169%**（W181 A2） | 11,985 | **PASS**；W182 独立复核 PASS（余量 1,097 px；全帧诊断 144,936/2,073,600） |
| gap16-22 | 16,772/636,744 = 2.6340% | **12,362/636,744 = 1.9414%**（W183 A3）→ W184 11,538 = 1.8120% → W185 10,811 = **1.6979%** | 12,734 | **PASS**；W184 独立复核 PASS（余量 372 px；全帧诊断 87,554/2,073,600）；W185 仅自复算 |
| gap16-20 | 40,677/876,042 = 4.6433% | **26,880/876,042 = 3.0683%**（W186 A3） | 17,520 | 未过（超 9,360 px） |
| gap16-21 | 29,727/818,642 = 3.6313% | **24,324/818,642 = 2.9713%**（W185 A2）→ W186 23,516 = **2.8726%** | 16,372 | 未过（超 7,144 px） |

补充：

- **gap16-22**：W185 A5 单路离线迭代链为 11,241（1.7654%）→ 11,107 → 10,973 → 10,863（1.7060%）→ 10,811（1.6979%；1.7% 上限 10,824，余 13 px）。W184 A5 为 11,538 = 1.8120%。W185 结果未经独立复核。
- **gap16-20**：W183 A5 29,011 = 3.3116% → W184 A3 28,803 = 3.2879% → W185 A1 28,506 = 3.2540% → W185 A3 28,384 = 3.2400% → W186 A3 28,123 = 3.2102% → 26,880 = 3.0683%（超 9,360 px；W186 A3 自复算）。
- **gap16-21**：W184 A4 25,592 = 3.1262% → W185 A2 24,324 = 2.9713% → W186 A2 23,516 = 2.8726%（超 7,144 px）；同日 W185 A4 24,949 = 3.0476%、A6 25,432 = 3.1066%、W186 A4 23,816 = 2.9092% 均未超过它。
- **残差归因（W186，只读，以 W185 候选为底）**：`w186-gap16-20-attrib.md` 显示 gap16-20 的 28,384 个差异中价格/折扣控件 10,059（35.44%）、右/左促销面板 4,397 + 3,408 为主；`w186-gap16-21-attrib.md` 显示 gap16-21 的 24,324 个差异中四个标题/按钮区合计 9,104（37.43%）为主，导航与页脚 6,311。均属同帧校准，不构成新候选或验收。
- 两个未过帧都在 Home 新闻 / Steam 商店页方向（B/C 主导）；gap16-17、gap16-22 是通过离线 mock 重绘达到 2%，并分别在 W182、W184 独立复现。

## 2. 桥接 P0（W177）：已合 main、CI success、已部署 QA 候选

- **内容**：W177 四补丁——PICS 中文本地化、库计数/排序/默认最近、BP 启动链接 LaunchPopup、时长/presence/云冲突。W181 A1 重新合并（未沿用过期 merged patch）：17 文件 +651/−217，`w181-bridge-merged.patch` 92,251 B，SHA-256 `debaa10c…9c0813`；Windows `cargo check` 退出 0。
- **合入**：commit [`bf373a54`](https://github.com/54pkp/Aurora-ARM64/commit/bf373a5445a4332a04d6c9d4943e2de6220be501)（2026-12-21 16:59:19 +08）已进 `codex/linux-arm64` 并 push；提交信息为 "Land W177 bridge P0: PICS localization, library counts/sort, BP launch popup, playtime/presence"。
- **CI**：[run 50765212475](https://github.com/54pkp/Aurora-ARM64/actions/runs/50765212475)（Linux ARM64）**success**；创建 16:59:32、完成 **17:15:32（北京时间）**。
- **部署**：artifact 解到掌机 QA 候选 `/var/home/armada/Applications/.aurora-qa-bf373a54-1720/Aurora-Linux-aarch64/`；`aurora` SHA-256 `d0190f7f1985258ad4e49be60402ff45425ae9b113ea56a84723fb3f9b58c39c`。A 回退仍为 `69c01a0d`。
- **QA**：W6 起切 `bf373a54` 候选（重点：库页/排序菜单、BP Play 启动弹窗、详情时长/presence、设置·显示等 P0 影响面 + W5 后剩余设置页）。截至 17:42 尚无 W6 报告。
- **边界**：CI 通过和部署不等于 PICS 本地化、真实时长/presence、启动弹窗或 1:1 已验收；待 W6 实机同态对比。

## 3. 桥接 P1（六补丁）：合并候选被审计拦下，未合 main

- **六包来源（W181）**：display 分辨率三行、settings 云/主页/库/商店/家庭、resolution_override、F3/F4/F9 + QAM 媒体、语言/电源/齿轮、合集/非 Steam。
- **合并候选（W183 B1）**：`w183-p1-merged.patch`，118,579 B，SHA-256 `0437b8399a95b26506dc61d7d4c478792b291a4f1b89e865e3b55ead460abf1c`，基于 `bf373a54`，26 个跟踪文件 +1126/−97；Windows `cargo check` 退出 0（1m24s），`cargo check --tests` 退出 0（38.14s）。合并处理了 9 处冲突；仅候选，**未合 main、未部署**。
- **独立只读审计（`w183-p1-review.md`）：不建议把整包标为可发布。**
  - **高**：B6 静态合集写回不是成员级合并——修改内存集合后以完整 Entry 发送；远端静态成员被其他设备并发增删时可能被本地全集覆盖，远端已删行也可能被旧本地内容恢复。上线真实账号写路径前需基于最新远端做增量合并/冲突检测，并补状态转换测试。
  - **中**：合集齿轮按 ID、库卡片按名称，同名静态/动态或只读来源可能混淆。另有迟到截图回执：写盘成功回执晚于退出事件时，保存仍成功，但自动打开截图管理页的决策已错过。
  - **集成**：六件单独 `git apply --check` 除 B6 外可过，叠加有 6 个共同文件；B6 与 `bf373a54` 需重新合并。审计另注：全局分辨率仅存偏好、物理息屏未开放、QAM 媒体不是后台播放器、云/商店偏好不完整等。
- **修复（W185B，三路候选，均未合 main、未复审）**：三路都是相对 `bf373a54` 的独立完整候选（非增量），最终需再合并。
  - **B1 合集写回（停写）**：`w185-p1-fix-collections.patch`（120,270 B，SHA-256 `bf353107…ff6ff1`）与 `w185-p1-fix-collections.md`。在远端不能证实支持原子、按成员、带版本条件的更新之前，候选把 **Steam 自建静态合集改为只读**（不实现成员级合并）：`collections.rs` 的写/删门禁拒绝自建与未知键，只保留既有 favorite/hidden 系统行更新；库与齿轮不再生成 Steam 增删动作，本机 Aurora 书架仍可本地写，动态集合仍只读。6 个 w185 测试通过；Windows 4 目标、ARM64 7 目标类型检查通过（非完整 Cargo/E2E/实机）。代价：这些集合不能从 Aurora 写回；favorite/hidden 的并发语义未改。
  - **B2 合集身份键**：`w185-p1-fix-collection-keys.patch`（137,164 B，SHA-256 `e22a909b…fe4871`，27 文件）与 `w185-p1-fix-collection-keys.md`。稳定键改为（来源、当前 Steam 账号、合集 ID），Steam 静态、本机 Shelf、账号动态、设备动态分命名空间；同名不再合并焦点/拼贴/明细；只读与写权限由云 ID/属主判定。2 个新增测试 passed；Windows 生产与测试入口 metadata 通过；**ARM64 交叉检查因旧缓存未通过（11 个缺 API 错误）**，不声称 ARM 构建/实机。
  - **B3 迟到截图回执**：`w185-p1-fix-late-shot.patch`（126,134 B，SHA-256 `e7a7a748…a51615`）与 `w185-p1-fix-late-shot.md`。先收成功回执再退出，或先退出再收已排队的成功回执，均只产生一次自动打开请求；仅已登录非演示账号、已启用偏好、无运行/启动中游戏时，15 秒窗口内才消费待匹配标识；新启动/切号/过期即失效。新 4 项 + 原 W181 1 项测试 **5 passed / 0 failed**；Windows `rustc --emit=metadata` 退出 0；未完整 Cargo/GUI/E2E。报告注明其他 W183 已知问题不由此补丁修复。

## 4. 桥接 P2（W183B，四包）：仅候选

| 包 | 补丁 / 报告 | 内容（据报告） | 验证与边界 |
| --- | --- | --- | --- |
| 控制器设置页 | `w183-p2-controller.patch`（17,070 B，`89a68a21…`）/ `w183-p2-controller.md` | 设置→控制器→控制器设置；SteamOS/Xbox 视图切换（仅浏览）；7 种内置布局模板及来源/模式/click action 预览（全局页不写入）；任天堂面板布局切换；陀螺仪/振动/死区/默认虚拟手柄等快速设置沿用现有后端 | 4 个具名测试 passed；Windows/Linux 类型检查（ARM 旧缓存不完整，未声称整基线 ARM 构建）；无真机/按键/振动/InputPlumber 验证；非官方像素复刻 |
| R5 逐游戏绑定 | `w183-p2-r5.patch`（45,087 B，`ccee88bf…`）/ `w183-p2-r5.md` | 逐游戏 控制器布局→背键→R5；主指令/按压/子指令/多重绑定时序双轨（50 ms 步进）；仅写本地 `game_controller_config.json`，旧格式兼容/恢复；Linux/Windows SDL R5(PADDLE3) 运行时 | 独立测试 22 passed / 0 failed（含 7 个本批具名 + 1 验证专用）；Windows/Linux metadata 通过；未链 ARM64 测试二进制、未上机、未验物理键/焦点/截图；不是官方 Steam Input 编辑器 |
| 输入指南 + 校准 | `w183-p2-guide-calib.patch`（38,898 B，`39333fed…`）/ `w183-p2-guide-calib.md` | 设置→控制器新增 Steam 输入指南（5 页，中英）与 4 步校准（左右摇杆死区、只读实时输入测试、陀螺仪零偏、触感）；上一页/下一页/完成/返回走设置真实路径 | 真实桌面 Cargo 入口 6/6 passed（另 5/5 回归）；未上机、未震动、未写真实设备零偏；指南是对可证实语义的本地编排，不是官方五图复刻；无陀螺仪平滑开关 |
| 杂项：隐藏管理/产品码/云同步/隐私/录制 | `w183-p2-misc.patch`（15,557 B，`1c54f36d…`）/ `w183-p2-misc.md` | 已隐藏游戏管理（取消隐藏用集合删除）；库内产品码入口；手柄布局云同步仅只读（无上传/恢复 RPC，未新增假按钮）；账号级隐私入口（ProfileEdit Privacy）；私密仅 Aurora 本地语义；录制本机片段与账号隐私区分 | 隔离 Windows 测试 6/6 passed；Windows/ARM 测试元数据通过；未运行 ARM 完整构建、未登录 Steam/激活产品/写账号云数据、无真机 UI |

四包均基于 `bf373a54`，**未合 main，未部署**，无实机验证。

## 5. 掌机 QA W1–W5

- 台账：`qa-bc-bridge-ledger.md`（17:22 更新）。
- **累计**：**244 有效 / 31 NA / 3 invalid / 259 未拍**（合计 537）。W4 后 185 有效，W5 +59；NA 31（W5 +12：远程畅玩 8、商店 4）；invalid 3（g19-06/07/08）。
- **2% 过线：仅 g17-07 = 0 px**，且是《VVVVVV》自身标题画面、不含 Aurora UI → **Aurora UI 的 gap 项 0 个过 2%**（台账的 1/244 是含游戏自身标题画的 1 张）。
- **8 个同态全帧项（0.3% 线）**：有效 7（o67 19.30%、o76 21.77%、o52 31.30%、o53 29.51%、o25 32.62%、o40 22.89%、o47 12.96%），o81 结构 NA；**0 过 0.3%**。
- **分窗要点**：
  - W1（`w163-qa-w1-pilot.md`）：试点 53 张 / 295 s；4/8 同态有效；65 gap 39 有效；首次出现亮度副作用（W2a 已恢复）。
  - W2a（`w164-qa-w2a.md`）：51 PNG；取得 g17-07 0 px；VVVVVV 详情/齿轮/属性/启动链 19 有效；纠正 W1 两处误标（g12-15/16 实为红伞伞 4231860；搜索为 3 卡）。
  - W2b（`w165-qa-w2b.md`）：68 PNG；首次拍到红伞伞全游戏 4231860；gap 47 有效；库 8 tab、排序/筛选、底栏、左菜单等 10–89%。
  - W3 首试（`w174-qa-w3-attempt1.md`）0 有效；W3b（`w175-qa-w3b.md`）：79 PNG；57 有效；库已安装 121、原声 302、收藏夹 44、AllGames、Home 新闻 1 卡、左菜单、安全性 5 张；最低 g19-03 19.37%。
  - W4（`w181-qa-w4.md`）：74 PNG；25 有效；gap13 属性 21 张，最低带 g13-09 7.21%、g13-08 7.65%、g13-07 9.26%、g13-10 10.00%、g13-05 11.01%、g13-03 11.60%、g13-02 11.80%；gap20 3/3；g5-15 22.66%；g5-06..14 未拍（未安装红伞伞属性无 Proton 选择器）。
  - W5（`w182-qa-w5.md`）：两窗 78 PNG；59 有效 / 12 NA / 0 invalid；设置尾页 13 个可聚焦 rail 页全部走通；最低 g-scroll-settings-cloud-s01 12.27%、compat-s03 15.43%、g7-11 16.67%、g7-02 17.99%、g7-01 18.46%；远程畅玩（rail 可见不可聚焦）/商店（无 rail）判 NA 12。
- **副作用（均已恢复/记账）**：W1 亮度 47→52%（W2a 恢复 47%）；W3b 误触 `lock_on_login` 并新建 `family_pin.json`（备份后删除恢复，VDF 9/9 未变）；W5 录制上限 8→4 GB（备份后改回 8，17:19:28）。
- **W6**：切 `bf373a54` 候选；截至 17:42 未出报告。

## 6. 未决项 / 下一步

- gap16-20（3.0683%）与 gap16-21（2.8726%）仍差 2%；继续离线收线，若缺口属 B/C（Home 新闻 / Steam 商店）则转 bridge 工作覆盖。
- P1：W185B 三路候选（B1 停写自建静态合集 / B2 身份键 / B3 迟到回执）需合并、复审并重跑审计；B1 是停写缓解而非成员级合并，是否接受该取舍待拍板。P2 四包待合并评审与实机验证。
- P1/P2 均未合 main、未部署；W6 起在 P0 `bf373a54` 上做 QA 同态对比（库/排序、启动弹窗、时长/presence、设置·显示等），待出报告。
- 27 项 1:1 正式仍 0/20/1/6；无新 overlay 对；未签实体 1:1。
- QA 仍有 259 未拍 / 31 NA / 3 invalid；8 同态项 0 过 0.3%；Aurora UI 的 gap 0 过 2%。

## 7. 证据索引（T 内文件，均未入库）

- **Gap**：`w125-gap-2pct-plan.md`（计划与时间线）、`w170-artblock-final.md`、`w170-artblock-gap8.md`、`w170-artblock-gap16.md`、`w181-artblock-gap16-17.md`、`w182-verify-gap16-17.md`、`w183-artblock-gap16-22.md`、`w184-verify-gap16-22.md`、`w184-artblock-gap16-22.md`、`w185-artblock-gap16-22.md`、`w183-artblock-gap16-20*.md`、`w184-artblock-gap16-20*.md`、`w185-artblock-gap16-20*.md`、`w186-artblock-gap16-20*.md`、`w183-artblock-gap16-21*.md`、`w184-artblock-gap16-21*.md`、`w185-artblock-gap16-21*.md`、`w186-artblock-gap16-21*.md`、`w186-gap16-20-attrib.md`、`w186-gap16-21-attrib.md`。
- **桥接**：`w177-bridge-*.md`、`w181-bridge-*.md`、`w181-bridge-merge-review.md`、`w183-p1-merge-review.md`、`w183-p1-review.md`、`w183-p2-*.md`、`w185-p1-fix-collections.md`、`w185-p1-fix-collections.patch`、`w185-p1-fix-collection-keys.md`、`w185-p1-fix-collection-keys.patch`、`w185-p1-fix-late-shot.md`、`w185-p1-fix-late-shot.patch`。
- **QA**：`w163-qa-w1-pilot.md`、`w164-qa-w2a.md`、`w165-qa-w2b.md`、`w174-qa-w3-attempt1.md`、`w175-qa-w3b.md`、`w181-qa-w4.md`、`w182-qa-w5.md`、`qa-bc-bridge-ledger.md`。
- **相关文档**：[README](../README.md) · [README.zh-CN](../README.zh-CN.md) · [2026-12-19 交接](odin3-2026-12-19-handoff.zh-CN.md) · [游戏模式清单](odin3-game-mode.zh-CN.md) · [小功能明细](odin3-features.zh-CN.md)。
