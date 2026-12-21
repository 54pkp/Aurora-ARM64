# Odin 3 / Aurora：2026-12-21 进展

截至 **2026-12-21 18:04（北京时间）**。本页记录 12 月 21 日的离线 gap 场景 mock、桥接 P0/P1/P2、CI/部署与掌机 QA。

**本页不改 1:1 验收计数。** 当天没有新的「官方参考图 × 奥丁 3 实拍」overlay 对，27 项正式仍为 已完成 0 / 待测 20 / 未完成 1 / 疑似 6；自动生成的[小功能台账](odin3-features.zh-CN.md)（611/842）与[场景清单](odin3-game-mode.zh-CN.md)（56/118）也未变。数字以本地证据目录 `target/odin-dev/r5-logs/takeover-20261220/`（下称 **T**，gitignored，本地证据不入库）为准；本页只写 T 内文件名，不链接 T 内文件。

> README 已精简为「最新进展」报告：完整 1:1 台账在 [odin3-steam-1to1-acceptance.zh-CN.md](odin3-steam-1to1-acceptance.zh-CN.md)，此前逐日记录在 [odin3-progress-history.zh-CN.md](odin3-progress-history.zh-CN.md)。

## 一览

| 方向 | 截至 18:04 的状态 | 关键证据（T 内） |
| --- | --- | --- |
| 537 gap 场景 mock（W170 冻结 broad non-art，2% 线） | **535/537**；余 gap16-20、gap16-21 | `w170-artblock-final.md`、`w181-artblock-gap16-17.md`、`w182-verify-gap16-17.md`、`w183-artblock-gap16-22.md`、`w184-verify-gap16-22.md`、`w185-artblock-gap16-*.md`、`w186-artblock-gap16-*.md`、`w188-artblock-gap16-*.md`、`w188-mock-*.md` |
| 桥接 P0（W177 四补丁） | 已合 main `bf373a54`；CI success；已部署；**W6/W7 实机生效并记录问题** | `w181-bridge-merge-review.md`、`w184-qa-w6.md`、`w185-qa-w7.md`、`w185-qa-w7-bridge-bugs.md`；CI run 50765212475 |
| 桥接 P1（六包 + 三修复） | **已合 main `274fec34`（17:54）**；首轮 CI 失败（18:00，i18n 缺法语字符串）；修复 `5bff2921` 已 push，CI 50775851569 运行中；独立审计：可接受、不建议回滚；未部署 | `w186-p1-merged-v2.patch`、`w186-p1-merge-v2-review.md`、`w186-p1-fix-review.md`、`w188-p1-v2-audit.md` |
| 桥接 P2（四补丁） | 合并候选 `w186-p2-merged.patch`；17:59 另有 v2 补丁待报告；未合 main | `w186-p2-merged.patch`、`w186-p2-merge-review.md`、`w186-p2-review.md`、`w188-p2-merged-v2.patch` |
| 掌机 QA W1–W7 | **256 有效 / 31 NA / 3 invalid / 247 未拍**；7 张 gap 过 2%（均 VVVVVV 标题/in-game 帧）；**0 个 Aurora UI gap 过 2%** | `w163-qa-w1-pilot.md` … `w182-qa-w5.md`、`w184-qa-w6.md`、`w185-qa-w7.md`、`qa-bc-bridge-ledger.md` |

## 1. 537 gap 场景 mock：535/537

### 口径（今天沿用的冻结规则）

- **对象**：537 项离线 gap 场景 mock（1920×1080）对同帧官方参考图逐像素比较；**W170 冻结 broad non-art 口径**：不计纯美术/素材内部与隐私区域（头像、电池、时钟），只计剩余 UI 板块；保留区域、几何、分母与 **2% 通过线**全部冻结，容差为 RGB 任一通道绝对差 >16，原位不位移。
- **gap16 四个分母**：gap16-17 = 599,278；gap16-20 = 876,042；gap16-21 = 818,642；gap16-22 = 636,744（2% 上限分别为 11,985 / 17,520 / 16,372 / 12,734 像素）。其余 533 项未在今日重算新分母，沿用 W170/W171 结果。
- **边界**：537 = 535 张官方全帧 + 1 张派生裁片（`g-lib-cover-date-crop`）+ 1 张 Aurora 对照（`a-aurora-library-a0`）；这是一份混合复刻清单，不是 537 张官方 Steam 实机逐张验收。分数是同一参考帧上的离线 in-sample 校准（Windows 出图），不是留出验证、实时 Aurora 或掌机实体结果；W182/W184 的独立复核只复现冻结分数，不是盲测。

### 总数变化

- W170（13:44）：**532/537** = 529 项继承 + gap8 39–41 新过；余 5 项。W171（13:50）：a-aurora-library-a0 broad 16,206/814,281 = 1.9902% PASS → **533/537**。
- W181（16:55）：gap16-17 PASS → 534；W183（16:55）：gap16-22 PASS → **535/537**。
- W186 / W188 继续压低单项误差但未改变总数：gap16-20 与 gap16-21 仍未过；W188 把多张已过帧的余量拉大（见下）。截至 18:04 仍差 2 张。

### gap16 分数表（px / 分母；2% 线）

| 帧 | W180 基线（今日午后） | 今日最佳（截至 18:04） | 2% 上限 | 状态 / 复核 |
| --- | ---: | ---: | ---: | --- |
| gap16-17 | 14,893/599,278 = 2.4852% | **10,888/599,278 = 1.8169%**（W181 A2） | 11,985 | **PASS**；W182 独立复核 PASS（余量 1,097 px；全帧诊断 144,936/2,073,600） |
| gap16-22 | 16,772/636,744 = 2.6340% | **12,362/636,744 = 1.9414%**（W183 A3）→ W184 11,538 = 1.8120% → W185 10,811 = **1.6979%** | 12,734 | **PASS**；W184 独立复核 PASS（余量 372 px；全帧诊断 87,554/2,073,600）；W185 仅自复算 |
| gap16-20 | 40,677/876,042 = 4.6433% | **25,278/876,042 = 2.8855%**（W188 B3） | 17,520 | 未过（超 7,758 px） |
| gap16-21 | 29,727/818,642 = 3.6313% | **22,689/818,642 = 2.7715%**（W188 B4） | 16,372 | 未过（超 6,317 px） |

补充：

- **gap16-22**：W185 A5 单路离线迭代链为 11,241（1.7654%）→ 11,107 → 10,973 → 10,863（1.7060%）→ 10,811（1.6979%；1.7% 上限 10,824，余 13 px）。W184 A5 为 11,538 = 1.8120%。W185 结果未经独立复核。
- **gap16-20**：W183 A5 29,011 = 3.3116% → W184 A3 28,803 = 3.2879% → W185 A1 28,506 = 3.2540% → W185 A3 28,384 = 3.2400% → W186 A3 26,880 = 3.0683% → W186 B5 26,072 = 2.9761% → W188 B3 25,409 = 2.9004% → **25,278 = 2.8855%**（超 7,758 px；W188 B3 自复算）。
- **gap16-21**：W184 A4 25,592 = 3.1262% → W185 A2 24,324 = 2.9713% → W186 A2 23,516 = 2.8726% → W186 B6 23,039 = 2.8143% → **W188 B4 22,689 = 2.7715%**（超 6,317 px）；同日 W185 A4 24,949 = 3.0476%、A6 25,432 = 3.1066%、W186 A4 23,816 = 2.9092% 均未超过最佳。
- **W188 已过帧余量**（原位 tol16；a-aurora 用 W170 broad 口径 814,281，其余为公开含美术口径 2,055,432）：g8-34 41,025 → 39,469 = **1.9202%**；g8-35 41,001 → 40,837 = **1.9868%**；g14-14 40,977 → 33,838 = **1.6463%**；g7-02 40,995 → 36,162 = **1.7593%**；g-path-home-after-esc 40,996 → 32,699 = **1.5909%**；a-aurora 16,206/814,281 = 1.9902% → 14,712 = **1.8067%**（W188 各报告）。W189 仍在继续压低若干已过帧。
- **残差归因（W186，只读，以 W185 候选为底）**：`w186-gap16-20-attrib.md` 显示 gap16-20 的 28,384 个差异中价格/折扣控件 10,059（35.44%）、右/左促销面板 4,397 + 3,408 为主；`w186-gap16-21-attrib.md` 显示 gap16-21 的 24,324 个差异中四个标题/按钮区合计 9,104（37.43%）为主，导航与页脚 6,311。均属同帧校准，不构成新候选或验收。
- 两个未过帧都在 Home 新闻 / Steam 商店页方向（B/C 主导）；gap16-17、gap16-22 是通过离线 mock 重绘达到 2%，并分别在 W182、W184 独立复现。

## 2. 桥接 P0（W177）：已合 main、CI success、已部署并在 W6/W7 实机生效

- **内容**：W177 四补丁——PICS 中文本地化、库计数/排序/默认最近、BP 启动链接 LaunchPopup、时长/presence/云冲突。W181 A1 重新合并：17 文件 +651/−217，`w181-bridge-merged.patch` 92,251 B，SHA-256 `debaa10c…9c0813`；Windows `cargo check` 退出 0。
- **合入**：commit [`bf373a54`](https://github.com/54pkp/Aurora-ARM64/commit/bf373a5445a4332a04d6c9d4943e2de6220be501)（2026-12-21 16:59:19 +08）已进 `codex/linux-arm64` 并 push。
- **CI / 部署**：[run 50765212475](https://github.com/54pkp/Aurora-ARM64/actions/runs/50765212475)（Linux ARM64）**success**，完成 17:15:32（北京时间）。artifact 解到 `/var/home/armada/Applications/.aurora-qa-bf373a54-1720/Aurora-Linux-aarch64/`；`aurora` SHA-256 `d0190f7f1985258ad4e49be60402ff45425ae9b113ea56a84723fb3f9b58c39c`。A 回退仍为 `69c01a0d`。
- **W6 实机（`w184-qa-w6.md`，17:25–17:44）**：两窗 73 PNG（W6a 55 + W6b 18），重拍 51 gap + 5 item。可见生效：已安装 119 / 非STEAM 17 / 最爱 190 对齐官方；默认排序=最近；F1 排序菜单 10 项（与官方同序）；LaunchPopup「正在准备启动」；本地 `playtime.json` 记录 50 s（offline:true, reported:false）；X 筛选器命中。W6a 43 gap 0 过；W6b 8 gap 中 g17-07、g17-08 过 2%（W6b 0.8536%），g17-06 99.13% 未过。同态 item 仍 0 过 0.3%。
- **W7 实机（`w185-qa-w7.md`，17:47–18:01）**：两窗 37 PNG（W7a 21 + W7b 16），**+12 新 captured**（W7a 6：g14-25 90.34%、g2-25 86.55%、g4-21 21.47%、g4-22 55.75%、g4-23 58.51%、g-lib-cover-date-focus2 79.20%；W7b 新 6：g17-08、g17-11..15）并重拍 g17-07 = 0.0%。
  - **W7b in-game 键位 7 gap 全过 2%**：g17-11/14/15/07/08 = 0.0%，g17-12/13 = 1.81%；Shift+Tab/F2/down/Esc 后仍为 VVVVVV 标题画面，无 overlay/QAM/菜单，与官方「无 overlay 仍标题界面」一致。g17-09/10/16/17 未拍（无 meta/homepage 键）。
  - **W7a 新发现**：详情活动逐次下滚不可达（down#1 后 d2..d8 同帧停住）→ g2-17..24 / g14-17..24 未拍；语言下拉 down 未移动焦点（g4-22/23 同帧）。
  - **时长修正**：W7b 杀进程后详情由 1.2h 变 **1.3h**（`playtime.json` 两笔 50s+42s，offline:true, reported:false）→ W6 的「未含新 50s」更正为「**延迟到下一次启动/会话结束才反映**」，不是丢失。
- **W6/W7 问题（`w185-qa-w7-bridge-bugs.md`）**：① 离线/CM 不可达时启动先弹「连接错误」对话框并吞首个输入（旧候选 c54eab32 无；疑 W177 回归）；② 「最适合掌机 59」（旧 2819）疑 library 口径过严；③ 默认排序改 Recent 使库页像素分普降（43 gap 22 升 21 降，均值 −2.21）；④ 详情活动滚动停住（W7a）。时长问题已按上条更正。
- **部署备注**：新候选目录缺 `libexec/sway*` 9 文件，QA 已从 c54eab32 候选目录补齐；发布 tarball 应补齐。W6/W7 的 S0/S1：VDF 9/9 未变，A 回窗 verify-A 0，除预期写入 `playtime.json` / `cloud-pending.json` 等外一致。
- **边界**：CI 通过、部署和可见生效都不等于 PICS 本地化、真实时长/presence、启动弹窗或 1:1 已验收；W6/W7 覆盖重拍/补拍的 gap 与 item。W8 建议：排序 A/B（字母序对照）、「最适合掌机 59」、设置页复核、gap2 余项等。

## 3. 桥接 P1（六补丁 + 三修复）：已合 main `274fec34`，i18n 修复后 CI 运行中

- **六包来源（W181）**：display 分辨率三行、settings 云/主页/库/商店/家庭、resolution_override、F3/F4/F9 + QAM 媒体、语言/电源/齿轮、合集/非 Steam。
- **W183 合并候选与审计**：`w183-p1-merged.patch`（118,579 B，`0437b839…`，26 文件 +1126/−97，cargo check 退出 0）仅候选；`w183-p1-review.md` 不建议发布：**高** B6 静态合集写回不是成员级合并；**中** 合集齿轮按 ID / 卡片按名称、迟到截图回执可能错过自动打开；集成上六件有 6 个共同文件。→ 未合 main，转 W185B 修复。
- **W185B 三修复与独立复核（`w186-p1-fix-review.md`）**：
  - B1 `w185-p1-fix-collections.patch`（120,270 B，`bf353107…`）：Steam 自建静态合集改为只读（停写），堵住跨设备成员覆盖；6 个测试通过；代价是这些集合不能从 Aurora 写回。
  - B2 `w185-p1-fix-collection-keys.patch`（137,164 B，`e22a909b…`，27 文件）：稳定键=（来源、账号、合集 ID），同名不再混；2 个测试通过；ARM64 交叉检查因旧缓存未过（11 个缺 API）。
  - B3 `w185-p1-fix-late-shot.patch`（126,134 B，`e7a7a748…`）：按账号/游戏/启动时刻匹配，15 秒窗口只弹一次；5 个测试通过。
  - 审计意见：三项可作候选但**不能整包覆盖叠加**；B2 仍把云静态标成可编辑，与 B1 冲突；B3 把回执记录与弹窗令牌绑定，可能漏记部分本地回执。
- **W186 P1 v2 合并候选**：`w186-p1-merged-v2.patch`，149,823 B，SHA-256 `f5298fed…80ff84`，27 文件 +1496/−219（`w186-p1-merge-v2-review.md`）。按 W183 为共同祖先对 F1/F2/F3 逐文件三方合并：静态合集只读，写/删门禁在规划与传输两处；只认当前账号已确认快照；B3 将账本接纳与弹窗消费分离，15 秒内另一条匹配成功回执仍登记。Windows `cargo check` 退出 0（1m22s）、`--tests` 退出 0（37.08s）；9 个隔离测试通过（6 截图 + 3 集合）。未跑完整 Cargo 测试/GUI/真实账号/远端并发/ARM64 运行。
- **已合 main**：commit [`274fec34`](https://github.com/54pkp/Aurora-ARM64/commit/274fec3435666c3d50d257e70b318498f35b5ebe)（2026-12-21 17:54:49 +08；27 文件 +1496/−219）。
- **首轮 CI 失败（18:00）**：[CI 50774735224](https://github.com/54pkp/Aurora-ARM64/actions/runs/50774735224) 完成 **failure**；失败项为 `i18n` 的 `every_language_covers_all_strings`：缺 6 条法语字符串——`Native display resolution`、`Maximum game resolution`、`Display preference could not be saved: {err}`、`Requires Gamescope at launch`、`Apply to internal display`、`Steam user collections are read-only to protect changes made on other devices.`（新增显示/合集文案未补齐 fr 等 locale）。
- **i18n 修复 `5bff2921`（18:01:29 +08）**：补齐 es / fr / ru 各 6 条、zh-CN 1 条字符串（4 文件 +19）；已 push；[CI 50775851569](https://github.com/54pkp/Aurora-ARM64/actions/runs/50775851569) 18:01 起 **in progress**。截至 18:04 未部署、未上机。
- **独立只读审计（`w188-p1-v2-audit.md`，18:00）：可接受，不建议回滚。** 原高风险的静态合集写回已在首个 RPC 前关闭；同名/不同来源/账号/ID 不再共用成员表；晚成功回执的入账与一次性弹窗已分开。余 1 个中等问题：同一启动退出后才返回的**失败**回执不入本地账本（界面「最近一笔」可能仍是旧成功）；低：离线/账号不匹配时静态卡可能暂时不可见。W177 P0 交叉检查未发现需回滚的覆盖。审计为只读，未重跑测试/实机。

## 4. 桥接 P2（W183B，四包）：合并候选已出，未合 main

| 包 | 补丁 / 报告 | 内容（据报告） | 验证与边界 |
| --- | --- | --- | --- |
| 控制器设置页 | `w183-p2-controller.patch`（17,070 B，`89a68a21…`）/ `w183-p2-controller.md` | 设置→控制器→控制器设置；SteamOS/Xbox 视图切换（仅浏览）；7 种内置布局模板预览；任天堂面板布局切换；陀螺仪/振动/死区/默认虚拟手柄等快速设置沿用现有后端 | 4 个具名测试 passed；Windows/Linux 类型检查；无真机/按键/振动/InputPlumber 验证；非官方像素复刻 |
| R5 逐游戏绑定 | `w183-p2-r5.patch`（45,087 B，`ccee88bf…`）/ `w183-p2-r5.md` | 逐游戏 背键→R5；主指令/按压/子指令/多重绑定时序双轨（50 ms 步进）；仅写本地 `game_controller_config.json`，旧格式兼容/恢复；SDL R5(PADDLE3) 运行时 | 独立测试 22 passed / 0 failed；Windows/Linux metadata 通过；未上机、未验物理键/焦点/截图；不是官方 Steam Input 编辑器 |
| 输入指南 + 校准 | `w183-p2-guide-calib.patch`（38,898 B，`39333fed…`）/ `w183-p2-guide-calib.md` | 设置→控制器新增 Steam 输入指南（5 页，中英）与 4 步校准（左右摇杆死区、只读实时输入测试、陀螺仪零偏、触感）；翻页/返回走设置真实路径 | 真实桌面 Cargo 入口 6/6 passed（另 5/5 回归）；未上机、未震动、未写真实设备零偏；指南是本地编排，不是官方五图复刻 |
| 杂项：隐藏管理/产品码/云同步/隐私/录制 | `w183-p2-misc.patch`（15,557 B，`1c54f36d…`）/ `w183-p2-misc.md` | 已隐藏游戏管理；库内产品码入口；手柄布局云同步仅只读（无上传/恢复 RPC）；账号级隐私入口；私密仅 Aurora 本地语义；录制本机片段与账号隐私区分 | 隔离 Windows 测试 6/6 passed；Windows/ARM 测试元数据通过；未运行 ARM 完整构建、未登录 Steam/激活产品/写账号云数据、无真机 UI |

- **合并候选（W186 B3）**：`w186-p2-merged.patch`，117,841 B，SHA-256 `07a8b16f…bb5229f`，13 文件（12 改 + 新增 `settings/controller_wizard.rs`）；`w186-p2-merge-review.md`：解决 5 处文本冲突并拆出独立 `HubBookmark`；Windows `cargo check` 退出 0（1m45s）、`--tests` 退出 0（55.62s）；wizard 4 passed、R5 4 passed。未跑完整套件、无 ARM64/实机。
- **独立审查（`w186-p2-review.md`）**：可作为「部分功能已接线」的集成候选，**不可宣布 P2 全验收**：手柄配置个人云同步、Steam 逐游戏隐私、官方录制策略/云录像未实现；R5 实际硬件/延迟、控制器/向导实机未验。
- 17:59 另有 `w188-p2-merged-v2.patch`（118,017 B）；截至 18:04 无报告。**未合 main**。

## 5. 掌机 QA W1–W7

- 台账：`qa-bc-bridge-ledger.md`（18:02 更新）。
- **累计（W7 后）**：**256 有效 / 31 NA / 3 invalid / 247 未拍**（合计 537）。W6 后 244/31/3/259；W7 +12 新 captured（W7a 6 + W7b 6）。
- **2% 过线：7 张 gap**——g17-07、g17-08、g17-11、g17-12、g17-13、g17-14、g17-15（0.0–1.81%，均 bf373a54 的 VVVVVV 标题 / in-game 帧，不含 Aurora UI）→ **Aurora UI 的 gap 仍 0 个过 2%**。
  - ⚠ `w185-qa-w7.md` §6 与 QA 台账写「8/256，含 g17-06 99.13%」；`w185/w187-scores.json` 中 g17-06 的 `pass_2pct` 为 False（99.13% 未过），过线的是上列 7 张。W6 报告同样把 g17-06 误列为过线（实际 W6b 过线为 g17-07、g17-08）。
- **8 个同态全帧项（0.3% 线）**：有效 7（o67 19.30%、o76 21.77%、o52 31.30%、o53 29.51%、o25 32.62%、o40 22.89%、o47 12.96%；W6 重拍 o25 32.15%、o40 16.70%、o52 21.88%、o76 21.77%），o81 结构 NA（W7b 97.86%）；**0 过 0.3%**。
- **分窗要点**：
  - W1（`w163-qa-w1-pilot.md`）：试点 53 张 / 295 s；4/8 同态有效；65 gap 39 有效。
  - W2a（`w164-qa-w2a.md`）：51 PNG；取得 g17-07 0 px；VVVVVV 详情/齿轮/属性/启动链 19 有效；纠正 W1 两处误标。
  - W2b（`w165-qa-w2b.md`）：68 PNG；首次拍到红伞伞全游戏 4231860；gap 47 有效。
  - W3 首试（`w174-qa-w3-attempt1.md`）0 有效；W3b（`w175-qa-w3b.md`）：79 PNG；57 有效；库已安装 121、原声 302、收藏夹 44、Home 新闻 1 卡、安全性 5 张；最低 g19-03 19.37%。
  - W4（`w181-qa-w4.md`）：74 PNG；25 有效；gap13 属性 21 张，最低带 g13-09 7.21%、g13-08 7.65%、g13-07 9.26%、g13-10 10.00%；gap20 3/3；g5-15 22.66%；g5-06..14 未拍。
  - W5（`w182-qa-w5.md`）：两窗 78 PNG；59 有效 / 12 NA / 0 invalid；设置尾页 13 个可聚焦 rail 页全部走通；最低 g-scroll-settings-cloud-s01 12.27%、compat-s03 15.43%、g7-11 16.67%；远程畅玩（不可聚焦）/商店（无 rail）判 NA 12。
  - W6（`w184-qa-w6.md`）：候选 `bf373a54`；51 gap + 5 item 重拍；2 张 gap 过 2%（g17-07、g17-08 均 0.8536%）；P0 可见生效；问题见 §2。
  - W7（`w185-qa-w7.md`）：W7a 21 PNG / 6 captured；W7b 16 PNG / 8 captured（7 gap 全过 2% + item o81）；+12 新 captured；详情活动下滚不可达；时长 1.2→1.3h（延迟生效）。
- **副作用（均已恢复/记账）**：W1 亮度 47→52%（W2a 恢复 47%）；W3b 误触 `lock_on_login` 并新建 `family_pin.json`（备份后删除恢复，VDF 9/9 未变）；W5 录制上限 8→4 GB（备份后改回 8）；W6/W7 VDF 9/9 未变，仅预期 playtime/cloud-pending 写入。

## 6. 未决项 / 下一步

- gap16-20（2.8855%）与 gap16-21（2.7715%）仍差 2%；继续离线收线（W189 在跑），若缺口属 B/C（Home 新闻 / Steam 商店）则转 bridge 工作覆盖。
- P1 v2：等 [CI 50775851569](https://github.com/54pkp/Aurora-ARM64/actions/runs/50775851569) 结果；绿后部署、QA 同态对比。独立审计可接受、不建议回滚；余 1 个中等问题（迟到失败回执不入本地账本）待后续处理。P2：`w186-p2-merged.patch` 与 17:59 的 v2 补丁待报告/拍板与实机验证。
- W6/W7 问题待修/拍板：离线连接错误弹窗吞输入（疑 P0 回归）、「最适合掌机 59」、默认排序改 Recent 的像素影响、详情活动滚动不可达；时长问题已更正为延迟生效。
- 27 项 1:1 正式仍 0/20/1/6；无新 overlay 对；未签实体 1:1。
- QA 仍有 247 未拍 / 31 NA / 3 invalid；8 同态项 0 过 0.3%；Aurora UI 的 gap 0 过 2%。W8 建议：排序 A/B、最适合掌机 59、设置页复核、gap2 余项等。

## 7. 证据索引（T 内文件，均未入库）

- **Gap**：`w125-gap-2pct-plan.md`、`w170-artblock-final.md`、`w181-artblock-gap16-17.md`、`w182-verify-gap16-17.md`、`w183-artblock-gap16-22.md`、`w184-verify-gap16-22.md`、`w184-artblock-gap16-22.md`、`w185-artblock-gap16-22.md`、`w183-artblock-gap16-20*.md`、`w184-artblock-gap16-20*.md`、`w185-artblock-gap16-20*.md`、`w186-artblock-gap16-20*.md`、`w188-artblock-gap16-20.md`、`w183-artblock-gap16-21*.md`、`w184-artblock-gap16-21*.md`、`w185-artblock-gap16-21*.md`、`w186-artblock-gap16-21*.md`、`w188-artblock-gap16-21.md`、`w186-gap16-20-attrib.md`、`w186-gap16-21-attrib.md`、`w187-pool-ranking.md`、`w188-mock-*.md`、`w189-mock-*.md`。
- **桥接**：`w177-bridge-*.md`、`w181-bridge-*.md`、`w183-p1-merge-review.md`、`w183-p1-review.md`、`w185-p1-fix-collections.md`、`w185-p1-fix-collection-keys.md`、`w185-p1-fix-late-shot.md`、`w186-p1-fix-review.md`、`w186-p1-merge-v2-review.md`、`w186-p1-merged-v2.patch`、`w188-p1-v2-audit.md`、`w183-p2-*.md`、`w186-p2-review.md`、`w186-p2-merge-review.md`、`w186-p2-merged.patch`、`w188-p2-merged-v2.patch`。
- **QA**：`w163-qa-w1-pilot.md`、`w164-qa-w2a.md`、`w165-qa-w2b.md`、`w174-qa-w3-attempt1.md`、`w175-qa-w3b.md`、`w181-qa-w4.md`、`w182-qa-w5.md`、`w184-qa-w6.md`、`w185-qa-w7.md`、`w185-qa-w7-bridge-bugs.md`、`qa-bc-bridge-ledger.md`。
- **相关文档**：[README](../README.md) · [README.zh-CN](../README.zh-CN.md) · [1:1 台账](odin3-steam-1to1-acceptance.zh-CN.md) · [进展记录](odin3-progress-history.zh-CN.md) · [2026-12-19 交接](odin3-2026-12-19-handoff.zh-CN.md) · [游戏模式清单](odin3-game-mode.zh-CN.md) · [小功能明细](odin3-features.zh-CN.md)。
