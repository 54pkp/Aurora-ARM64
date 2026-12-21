# Odin 3 游戏模式键盘、中文输入与游戏语言

本页对应[游戏模式验收清单](../odin3-game-mode.zh-CN.md)的 C05–C11、G11。依据是 Valve 公开接口与本仓库的静态检查。本次未运行掌机、官方客户端或游戏，也未执行 Rust 测试。文中的“已有”仅指源码中存在相关实现。

**结论**　Aurora 自己的搜索、聊天等输入框已有离线拼音。游戏主动请求键盘时，现有兼容层只认识接口名称，尚未把请求送到键盘，也没有把结果交回游戏。游戏内命名、浮动输入和跨窗口快捷键需要分别验证。当前拼音入口跟随简中界面，游戏的资源语言另有选择逻辑。

## Valve 对外公开的行为

| 入口 | 谁打开，如何结束 | 哪一方持有文字 |
| --- | --- | --- |
| 玩家手动呼出 | [Steam Deck 操作指南](https://help.steampowered.com/en/faqs/view/69E3-14AF-9764-4C28)列出 Steam + X 快捷键。 | 指南没有承诺任意游戏都能接收中文，也没有说明该快捷键会生成游戏 API 回调。 |
| 游戏请求对话框 | [ShowGamepadTextInput](https://partner.steamgames.com/doc/api/ISteamUtils#ShowGamepadTextInput)接收普通或密码模式、单行或多行、说明、最大字符数和已有文本。返回值表示大屏幕叠加界面是否在运行。 | 键盘编辑副本。游戏在 `GamepadTextInputDismissed_t` 内判断 `m_bSubmitted`。只有已提交才调用[长度查询](https://partner.steamgames.com/doc/api/ISteamUtils#GetEnteredGamepadTextLength)和[读取 UTF-8](https://partner.steamgames.com/doc/api/ISteamUtils#GetEnteredGamepadTextInput)。取消不能用空串覆盖原文。 |
| 游戏请求浮动键盘 | [ShowFloatingGamepadTextInput](https://partner.steamgames.com/doc/api/ISteamUtils#ShowFloatingGamepadTextInput)接收模式和相对游戏窗口原点的输入框像素矩形。键盘避开该区域，返回值表示是否显示。 | 系统按键直接发往游戏。关闭触发 [FloatingGamepadTextInputDismissed_t](https://partner.steamgames.com/doc/api/ISteamUtils#FloatingGamepadTextInputDismissed_t)。游戏已收到的按键不应重发，也不能假定关闭会撤销已写入的内容。 |

[Valve 的开发建议](https://partner.steamgames.com/doc/steamhardware/recommendations)分别列出这两种 API。[兼容性审查的文字输入标准](https://partner.steamgames.com/doc/steamhardware/compat)还接受游戏自带、可完全用手柄操作并支持玩家语言的输入界面。命名时需要玩家自己呼出键盘，只能证明手动路径可用。游戏若未调用接口又没有自带键盘，单靠实现 Steamworks 接口无法识别其内部输入框。

- [浮动键盘模式](https://partner.steamgames.com/doc/api/ISteamUtils#EFloatingGamepadTextInputMode)包括单行、多行、邮件和数字。单行按回车关闭，多行需显式关闭。对话框的密码模式与浮动键盘的数字模式语义不同。
- [回调分发](https://partner.steamgames.com/doc/sdk/api)由游戏调用 `SteamAPI_RunCallbacks` 驱动。按下确认和游戏读到结果之间允许有延时。文档要求读取缓冲区的 `cchText` 与 `m_unSubmittedText` 相等，示例为尾零留出空间。输入字符上限、UTF-8 字节容量和终止零必须分开处理。具体版本对空串、尾零和组合字符的计数需用接口样例核对。
- Valve 的 [SteamOS 3.4 预览说明](https://store.steampowered.com/news/app/1675200/view/3383920059429575957)与 [2022 年 11 月 16 日预览修复记录](https://store.steampowered.com/news/posts/?enddate=1668641677&feed=steam_community_announcements)可证实当时已有中文拼音与注音。它们没有公开词库、候选排序、每页项数、学习策略或 Linux 中文上屏机制。以下离线实现属于 Aurora，不能由此推断 Valve 采用相同算法。

## 当前 Aurora 的输入路径

| 环节 | 可定位的源码 | 已有行为和未覆盖范围 |
| --- | --- | --- |
| 手柄和目标 | [input.rs](../../apps/desktop/src/bigpicture/input.rs) 的 `update_button`、[mod.rs](../../apps/desktop/src/bigpicture/mod.rs) 的 `toggle_osk`、`typing_target_id`、`split_osk_field` | Guide + X 发出 `ToggleOsk`，松开 Guide 时抑制重复菜单。能找到搜索、库搜索、聊天草稿与资料字段。此路径依赖 Aurora 收到手柄事件且存在本地编辑目标，游戏在前台时仍待验证。 |
| 布局和隐私 | [osk.rs](../../apps/desktop/src/bigpicture/osk.rs) 的 `allow_pinyin`、`switch_layout`、`sync_target`、`reset_focus`，以及 [login.rs](../../apps/desktop/src/bigpicture/login.rs) | 大屏幕在简中界面启用拼音，可切英语和俄语。切目标或布局清组合串。登录页禁用拼音，账号、密码及令牌不经过词库。此开关目前与界面语言有关。 |
| 输入和显示 | [osk.rs](../../apps/desktop/src/bigpicture/osk.rs) 的 `draw_overlay`、`compose`、`commit_candidate`、`edit_physical`，以及 [app.rs](../../apps/desktop/src/app.rs) 的 `ViewportCommand::IMEAllowed` | 拼音处理屏幕键盘动作，物理键盘另有事件处理。Aurora 会控制自己窗口的系统输入法许可。窗口内能打字和游戏能接收提交文本需分别验收。 |
| 字形 | [theme.rs](../../crates/ui/src/theme.rs) 的 `query_fc_match`、`valid_font_header`、`install_fonts_for_theme` | 查找简中、繁中等字体，检查 TTC 字体索引。只覆盖 Aurora 的 egui 显示。游戏自身字体、WebKit 页面、叠加层分别检查。 |

**离线选词**　[pinyin.rs](../../apps/desktop/src/bigpicture/pinyin.rs) 的 `lookup` 在编译时嵌入的有序词表中二分查找。`Pinyin::refresh` 优先较长拼音，再尝试较短前缀，完整输入缺少精确匹配时可查简拼索引。分隔符约束最少音节数。输入最多 64 个 ASCII 字母或分隔符，每页 5 个候选。`commit` 仅消费选中前缀，输入 `nihaoyouxi` 选“你好”后仍可选“游戏”。实现没有个人学习文件或网络调用。已经上屏的搜索词或用户主动发送的聊天属于相应业务，需单独核查。

只读统计 [lexicon.txt](../../apps/desktop/src/bigpicture/pinyin/lexicon.txt) 得 1,828,816 字节、85,320 条非注释索引。排除以 `~` 开头的简拼索引后按候选文本去重，共 8,230 个单字和 105,272 个多字词。来源、频率和人工校正见[生成工具](../../apps/desktop/src/bigpicture/pinyin/generate.py)、[补充词表](../../apps/desktop/src/bigpicture/pinyin/extra.txt)与[许可](../../apps/desktop/src/bigpicture/pinyin/NOTICE.txt)。这些数字无法证明长句切分、所有多音字或罕见人名都正确。

组合过程中，Y 或 RT 选当前页首词，1–5 选对应位置，LB/RB 翻页，X 退格，B 先清组合，再按才关闭。没有候选时首选操作能写入原拼音。标点会先提交剩余组合，再写标点。切字段、快捷键、误触和标点均需检查有无误发聊天或提前提交游戏表单。

## 游戏请求在哪里中断

1. [tables.rs](../../crates/steamclient/src/tables.rs)、[tables32.rs](../../crates/steamclient/src/tables32.rs) 和 [tables_old.rs](../../crates/steamclient/src/tables_old.rs) 按接口版本列出方法。当前表含两个 `Show`、两个读取方法和 `DismissFloatingGamepadTextInput`、`DismissGamepadTextInput`。旧版本子集不同。[ifaces.rs](../../crates/steamclient/src/ifaces.rs) 的 `imp` 未绑定这些方法。[vt.rs](../../crates/steamclient/src/vt.rs) 的 `get` 找不到实现时进入 `stub`，这类标量方法默认返回零。不能据方法名推定游戏已经调用成功。
2. [protocol.rs](../../crates/steamclient/src/protocol.rs) 的 `Request`、`Reply`、`GameEvent` 未表达键盘请求与结果。现有 `Request::Overlay` 经 [session.rs](../../crates/client/src/session.rs) 的 `ipc_call` 转给 [app.rs](../../apps/desktop/src/app.rs) 的 `handle_game_overlay`。它没有输入框模式、最大长度、目标矩形和提交结果的完整约定。
3. [客户端 IPC](../../crates/client/src/ipc.rs) 的 `Server::register` 为每次启动生成令牌，`push` 广播给同一 AppId 的所有实例，`push_to` 只投向一次启动。现有事件队列满 4,096 条时可丢弃新事件。同一启动下还可能有多个进程，发送文字前需要进一步验证请求进程和窗口。不能把输入结果按 AppId 广播。
4. [state.rs](../../crates/steamclient/src/state.rs) 的 `ensure_session` 成功后启动 [lobby.rs](../../crates/steamclient/src/lobby.rs) 的 `start_events`，以 `Request::Poll` 接收事件并交给 `apply`。`Global::post` 入队，[lib.rs](../../crates/steamclient/src/lib.rs) 的 `get_callback` 取出，`free_last_callback` 释放当前回调。可利用这个生命周期，但现有事件里没有键盘结果。
5. [Linux 叠加层输入](../../crates/vk_overlay/src/input.rs) 的 `input_loop`、`handle_xkey_event` 和 [Windows 叠加层输入](../../crates/steamclient/src/overlay/input.rs) 的 `raw_key` 处理输入采集。尚无证据表明这些入口可以把已选汉字可靠交给一个指定游戏。未经过 Aurora 兼容层的独立程序还需各自的宿主输入接口。

## 界面、输入法与游戏语言

Valve 将[客户端语言](https://partner.steamgames.com/doc/api/ISteamUtils#GetSteamUILanguage)、[当前游戏语言](https://partner.steamgames.com/doc/api/ISteamApps#GetCurrentGameLanguage)和[游戏支持列表](https://partner.steamgames.com/doc/api/ISteamApps#GetAvailableGameLanguages)分开。支持列表为逗号分隔的语言代码，当前值必须在其中。没有显式选择时，官方顺序是支持的客户端语言、相关地区变体、英语、第一种受支持语言。[语言代码表](https://partner.steamgames.com/doc/store/localization/languages)分别使用 `schinese` / `zh-CN` 与 `tchinese` / `zh-TW`。

| 位置 | 当前选择 | 需要验证或修补 |
| --- | --- | --- |
| [i18n](../../crates/i18n/src/lib.rs) 的 `Lang::from_code`、[app.rs](../../apps/desktop/src/app.rs) 的 `--lang` 和 `Action::SetLanguage` | Aurora 自己的简中词表和布局开关。 | 切换界面不得改游戏设置、已安装语言、游戏目录或 Steam 配置。 |
| [library.rs](../../apps/desktop/src/builtin/library.rs) 的 `queue_install_as`、`game_download_preferences` | 显式单游戏选择 → 已安装清单 → 有支持记录的 Steam 设置、相关地区变体、英语或首个支持项。 | [ipc.rs](../../crates/client/src/ipc.rs) 的 `manifest_info` 优先读 `UserConfig.language` 再读 `MountedConfig.language`。`steam_ui_language` 在 Linux 经 [launch.rs](../../crates/client/src/launch.rs) 的 `registry_value` 读 `registry.vdf`，不需启动 Steam。核对未手动选入的设置不会被当作已授权导入。 |
| [download.rs](../../crates/client/src/download.rs) 的 `pick_depots` | 更新考虑已有资源包。所选内容均无语言标记时尝试补英语资源，清单写入使用 `req.language`。 | 用模拟清单比对计划，确保已有日语等不会因简中 UI 被替换。语言资源包列表也不一定等于游戏支持列表。 |
| [session.rs](../../crates/client/src/session.rs) 的 `ipc_session` 和 [ifaces.rs](../../crates/steamclient/src/ifaces.rs) | 已安装游戏读取清单，`a_game_language` 返回当前值，`a_available_languages` 返回逗号分隔的列表。旧会话没有新字段时只提供当前值。 | 先验收 Rust 会话序列化及接口函数。正式游戏是否使用该路径及显示何种语言需要独立验证。 |
| [session.rs](../../crates/client/src/session.rs) 的 `client_language`、`Command::LoadAppReviews`、`Command::LoadStoreRecommendations` | 服务登录的语言字段固定为英语，评论、推荐等请求分别携带自身语言参数。 | 核对每个内容请求与缺失翻译时的实际结果。仅凭登录字段不能断定商店、游戏或 UI 语言。 |

### 游戏支持列表与默认值

[选择逻辑](../../crates/client/src/game_language.rs)优先读取 `common.supported_languages` 中标明支持的项目，其次才用 `common.languages`，二者均缺失时参考可安装的本体语言包。仅有字幕、DLC、共享安装和其他地区专用内容不能单独决定游戏语言。新旧语言表不取并集。[缓存解析](../../crates/client/src/pics.rs)更新到第 4 版，旧缓存仍可读取。已安装或显式语言缺少在线声明时保留选择，防止版本差异重置玩家偏好。

新装无记录时沿用本机 Steam 的语言偏好。西班牙语与拉美西语、葡萄牙语与巴西葡语、简体与繁体是 Aurora 目前尝试的变体配对。Valve 公开了回退顺序，没有公布完整配对表。切换 Aurora 界面不写入游戏语言。

抽查公开的 [VVVVVV](https://api.steamcmd.net/v1/info/70300) 和 [TUNIC](https://api.steamcmd.net/v1/info/553420) 元数据，旧表分别有 16 和 29 项，新表分别有 22 和 27 项，都含简繁中文，均没有按语言拆分的内容包。按 [Valve 标明的适用范围](https://partner.steamgames.com/doc/store/localization/languages)，31 个平台代码包含可为游戏单选的阿拉伯语。商店还允许登记更多语言。前者在上述两款游戏中分别为 18 和 27 项，《VVVVVV》其余 4 项在游戏内查看。旧安装的特殊内容标签可继续用于更新，但不能当作 API 语言发送。第三方快照只用来校验元数据结构，Aurora 运行时不依赖该站点，也不能据此认定实机已选择中文。临时清单和解析测试涵盖日语存量安装、仅有已挂载语言、非英语游戏和旧会话，不调用官方组件或修改真实游戏。

### 手柄设置入口

[游戏管理](../../apps/desktop/src/bigpicture/game_language.rs)读取单游戏偏好。方向键浏览，A 选择下次安装或更新的语言，B 返回。选择「保留游戏语言」撤销偏好，回到当前安装的语言。只读的游戏内语言说明也能用方向键滚动查看。选择偏好不排队下载，也不替换当前会话的游戏语言。

立即更新入口只在已登录、有匹配安装、已知当前分支与内容且无冲突任务时可用。第二页默认聚焦取消，列出版本、路径及可能包含游戏更新的提示。确认时重新校验安装、清单、目标版本、可用语言及任务状态。下载沿用安装库、当前分支和平台，不顺带应用尚未确认的 DLC 或分支选择。回退到已安装设置不会删除已下载的文件。

隔离演示可用 `odin3-scanout-test.py <bundle> sway --rehearse --language --hz 120`。仅使用固定的虚构游戏，测试进入属性、选择简中、滚动到底、返回再进入和恢复默认。测试不启动下载。手柄快捷键、游戏输入和真实授权会话仍需各自验收。

### 隔离验证进展

`26cb26b` 在 Odin 3 运行 Sway GLES2 60 Hz、KWin 及 Sway Vulkan 120 Hz。三种后端的 27 步演示均到达目标，Sway Vulkan 另跑一次截图。确认简中选择、退出再进入、回到保留原语言和游戏内选项提示。首轮 9 项可选内容接近一屏，后续增加到 18 项以覆盖滚动。用临时库测试当前分支、目标版本转变、清单变化、设备移除和安装忙碌。真实库未改变。

手柄桥将 Guide＋X 单独转成键盘事件，释放按键不再多开主菜单。B 优先取消拼音，键盘开关键一次收起并清除未提交部分。事件在 Aurora 的游戏中页面和游戏本身要分别验收。暂时没有游戏输入目标时交还手柄，不发送全局按键或粘贴。

`--rehearse --pinyin` 在离线演示的游戏库搜索框演练固定词组。测试只允许请求下一步，按真实焦点几何逐步移动方向键并选键，用页码和字段状态验收。报告中没有输入或候选词。仅显式测试截图会显示固定样例。

`e1be3b5` 在同一台 Odin 3 的隔离 Sway GLES2 60 Hz、Sway Vulkan 和 KWin 120 Hz 上完成 21 步拼音演练及 36 步长语言列表往返。拼音测试依次检查 52、61、77 个临时文件和程序标准错误，没有匹配固定样例的原文或 JSON 转义串。此检查限于临时用户目录和日志，不能推断实际游戏保存了什么。

### 游戏内手动入口

[游戏键盘](../../apps/desktop/src/bigpicture/odin/game_keyboard.rs) 通过 [Sway 窗口核对](../../apps/desktop/src/odin_sway/text_target.rs) 和 [Wayland 输入法](../../apps/desktop/src/odin_layer/text.rs) 处理 Guide＋X。仅在 Aurora 专用 Sway 会话支持原生全屏游戏，要求应用实现 text-input-v3、激活普通输入框，并位于当前游戏的启动分组。输入层不获取键盘焦点。先在本地草稿选词，再显式确认插入整个字符串。提交前确认同一焦点、窗口和输入法激活周期。没有输入框、已占用、密码或隐藏字段均不回退到全局粘贴。失焦时丢弃草稿。启动 Aurora 前设 `AURORA_GAME_KEYBOARD=0` 可单独停用，内置键盘仍保留。

[固定测试窗口](../../tools/odin3-present.c) 在虚拟 Sway 使用 `--rehearse --text submit|cancel|change|protected|absent` 核对实际收取次数、焦点和关闭。只在临时根目录和虚拟输出带固定演示参数时接受测试阶段。Steamworks 请求回调、XWayland、Wine 等需独立验证。

[c6a09e4 的 ARM64 验证](https://github.com/54pkp/Aurora-ARM64/actions/runs/49430744654)把切语言布局加入拼音演练。Sway GLES2 60 Hz、Sway Vulkan 和 KWin 120 Hz 三组各 25 步。组合中切至英文、俄文再回中文时保留已插入文字并清空未选的拼音。手柄按键会随组合状态切换标签。

[原版 Sway 1.12](https://github.com/swaywm/sway/blob/1.12/sway/input/text_input.c) 的输入法断开时会通知输入框 leave，即使窗口仍有键盘焦点。探针另用窗口树独立验证可见性、焦点和应用身份。实测窗口先聚焦、后创建首个 text-input-v3 时会等待下一次焦点变化。第一次测试出现等待提示，临时虚拟工作区移走再返回后可收到文字。在 [Sway 私有构建](https://github.com/54pkp/Aurora-ARM64/actions/runs/49432754318)中加了[针对首个输入对象的修正](../../packaging/odin3/experiments/sway-1.12-text-input.patch)。只允许已有键盘焦点的同一 Wayland 客户端，且没有其他已激活或等待激活的输入框。不会从其他窗口抢焦点。提交前的 [Wayland 同步](../../apps/desktop/src/odin_layer/text.rs)监听退出并以 320 ms 为限。合成器在 [wlroots 0.20.2](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.2/types/wlr_input_method_v2.c#L86-106) 中丢弃过期序号。

[286c376](https://github.com/54pkp/Aurora-ARM64/actions/runs/49432754326) 的 232 项测试通过，1 项忽略。Odin 3 的 11 组独立窗口验收使用[同一提交的接收程序](https://github.com/54pkp/Aurora-ARM64/actions/runs/49432754295)。标准 Sway GLES2 60 Hz 在窗口映射前声明输入框，私有 Sway Vulkan 120 Hz 使用 `--lab on` 并对有字段的项目加 `--late-field`。两组分别测确认、取消、切至第二个全屏输入窗口、受保护字段、无字段。私有 GLES2 60 Hz 用 `--lab off --late-field` 另测确认。3 次确认均仅收取一次完整 UTF-8，8 次其他操作均未收到文字。两次切窗均确认第二个窗口取得焦点，未收到上个窗口的草稿。每轮关闭后程序有 36 个文件描述符，检查了 51 或 61 个临时文件及程序日志。未触碰正式账号、真实手柄和游戏。独立 Wayland 输入框与游戏调用的专门对话框分开计分。

## 游戏键盘复现方案

1. **先做无存档的测试程序。** 针对本仓库支持的每个接口版本核对参数、返回值、回调编号、结构布局、对齐、尾零和两个关闭方法。用独立样例分别触发对话框、浮动和手动路径。公开页面未说明的行为保留为待测项。旧版缺少的方法不插入接口表。
2. **为每次请求建立独立会话。** 从已验证的启动连接关联应用、进程、目标窗口和请求编号。只在有可用界面及确定目标时受理。同步调用尽快返回受理状态，不能等用户打完字，不能持有游戏状态锁等待 UI。重复、断线、进程退出、切换用户、失焦或超时的请求要清理，迟到结果不得落入下一次会话。
3. **对话框复用离线选词。** 单独的编辑副本支持初值、限制、单行或多行，密码字段掩码并关闭候选、历史与复制。组合中的确认只选词。最终提交或取消只产生一次完成事件。按启动实例单播并校验请求编号，队列满时必须能报告失败，避免永久等待。让读取函数仅在已提交回调有效期内访问对应 UTF-8，释放回调后清除。禁止同时向游戏发送模拟按键。
4. **浮动和手动入口分别验证。** 把游戏窗口像素矩形按缩放、黑边、窗口位置转换到叠加层坐标，选上方或下方避让。只向仍有焦点的目标发送事件。普通按键和中文文本提交分开验证，不能把拼音字母逐键发给游戏。先以 Linux 原生、FEX、Wine/Proton 各自的测试窗口记录结果。中文提交能力不确定时明确报出限制，不默认读写全局剪贴板，不向后台窗口发送文字。手动呼出不伪造游戏回调。
5. **隐私与资源。** 词库离线工作，日志、错误、调试输出和统计均排除原文、预编辑串、候选、初值和授权令牌。[现有 IPC](../../crates/steamclient/src/ipc.rs) 的 `exchange` 会记录字节数，涉及敏感字段时还要防止从长度推测内容。利用事件通知唤醒，关闭键盘后恢复原焦点、手柄输入和菜单，不增加定时刷新。
6. **保持独立运行。** ARM 默认不启动官方 Steam、steamwebhelper、steamhost 或 Valve 客户端库。普通输入失败不构成官方组件例外。确有明确例外时，逐次说明原因并征得同意。重启、切会话也需先问。回退仅关闭新接入的游戏键盘路径，保留原 Aurora 内置输入及游戏配置。

## 建议验收顺序

下表均为待执行测试。记录代码版本、运行路径、输入模式、回调次数、通过与否及回退后状态。只用合成样本，报告不含玩家实际输入、账号或设备标识。

| 项目 | 操作 | 通过标准 |
| --- | --- | --- |
| K01 单元与离线词库 | 运行 `dictionary_is_searchable_sorted_and_complete`、`committing_a_prefix_preserves_the_remainder`、`paging_is_local_and_safe_at_both_ends` 及 [osk.rs](../../apps/desktop/src/bigpicture/osk.rs) 的两项拼音测试。断网试 `nihaoyouxi`、`xi'an`、`lv`、`chongqing`、无匹配和输入上限。 | 整词、分隔符、非首词、首尾页与余串正确，组合时不发搜索或聊天，无词库请求或历史。 |
| K02 本地手柄 | 在库搜索、聊天草稿、资料、模拟密码及验证码框测试 Guide + X、Y、RT、LB/RB、X、B，随后切换字段、布局和物理键盘。 | 不触发多余菜单、翻页不移光标、首次确认只选词、取消不误发。敏感字段没有候选或输入日志。 |
| K03 游戏对话框 | 样例分别提交与取消含初值的单行、多行、密码框。测试空串、中文、混合 emoji、长度边界、错误容量及回调外读取。 | 一个请求只完成一次，取消保留原值，成功的长度、终止零与复制结果符合所测版本。没有截断 UTF-8、重复按键、越界或过期结果。 |
| K04 浮动键盘 | 用窗口四角与下沿输入框测试不同缩放、黑边及四种模式。分别输入按键和汉字，再关闭。 | 输入框可见。单行回车关闭，多行可换行，邮件和数字布局正确。目标只收到一次上屏结果，只有浮动关闭回调，未承诺回滚已发按键。 |
| K05 归属与恢复 | 启动同 AppId 的两份样例，模拟并发请求、切焦点、断连、队列满、关闭窗口和重开。 | 文字不能串到其他实例，旧结果失效，异常有界结束。手柄、菜单与游戏焦点恢复，空闲 CPU 无持续升高。 |
| K06 语言隔离 | 用临时清单分别指定日语、只有已挂载语言、无选择及仅支持非英语。切换 UI、拼音和安装计划。 | 游戏已选语言及资源保持，支持列表完整，当前值属于列表。未改官方来源文件。记录默认值来源。 |
| K07 掌机验证 | 获准后按[游戏模式清单](../odin3-game-mode.zh-CN.md)分别测试 SD 卡 Linux 游戏和机身 Windows 游戏，只到标题。需进入游戏流程的命名、聊天改用测试程序或另行确认。 | 标题、焦点、手柄和返回单独记录。未触发真实游戏输入时 G11 保持未验证，不进入存档、不触发云冲突处理。 |

## 2026-12-17 内屏补测（c009c82）

**C01、G11**　独立登录表单可关闭记住登录，打开键盘，从 EN 切换到 RU 并退出。未输入账号信息或扫描二维码，临时目录无登录凭据。此场景没有覆盖游戏内命名框或 Guide+X 组合键。 详见[测试记录与待复测清单](../odin3-game-mode.zh-CN.md#待测清单与执行顺序)。
